//! Grudges: enemies that remember how the party fights (docs/design/coop-balance.md section 12, built 2026-10-30 after the user's patent
//! attorney cleared the design). The server decides when and who; the world host's game (the NPC authority) places; every other game
//! mirrors the spawns through the existing NetId replication.
//!
//! - **Tactics profile (slice 1).** Per player, per character, per campaign: weapon kinds, magic schools, sneak attacks, power attacks,
//!   bashes, ranged share, shouts, healing, armour class, and the typical range. Built from what the server already hears: relayed
//!   hits (`hits.rs`: kind, power, sneak and bash flags), and `tac` lines from the games for what a hit does not carry. Bounded (fixed
//!   fields, counts halved at a window, ledger compacted) and ledgered (`grudges.txt` in the campaign directory).
//! - **Part A, the survivor remembers.** A game that owns an ordinary hostile (a bandit, a Forsworn, a necromancer: a base in the
//!   vanilla catalog, never a unique, essential, protected or quest-alias actor) which lived through a fight with the party reports it
//!   (`surv`). The server keeps one record per such actor: its identity (a placed ref, or the levelled base it was), what the party did
//!   in THAT fight, whether it fled. It fades after 3 in-game days. Later the same actor comes back (`hunt`) with counters taken from
//!   its own fight (resist potion, ward, shield, Detect Life), and more cautious if it fled (never ranked up).
//! - **Part B, contracts.** Not here. The hired-thug quest is the game's own (WE hired thugs): nothing is adapted, nothing is read from
//!   a profile, nothing is sent. (`--grudges` neither adds nor changes them.)
//! - **Part C, the hunting party** (`--grudge-squads`). The returning survivor brings a squad picked UNMODIFIED from the vanilla levelled
//!   actor lists of its family (`server-rs/data/grudge-catalog.txt`, generated from the game's records by tools/train/grudge_catalog.py),
//!   filtered by what each already carries, against the party's profile. At most one counter per party tactic and at most half the
//!   squad are counters; the rest are ordinary members of the same lists. Size follows the party, level follows the level band
//!   (0.5 max + 0.5 mean of the party), cost follows a budget (the Director's seam: `Director`). At most one hunt per 2 in-game days
//!   and per real hour per campaign. Squads are made per hunt and dissolve with it: no ranks, no hierarchy, no promotions.
//!
//! Wire (ns `shieldkin.coop`, answered here, never relayed):
//!   game -> server   tac "<tag> [arg]"            school <fire|frost|shock|destr|conj|resto|alter|illus> | shout | heal | armor <heavy|light|none>
//!                                                  | range <units> | level <n> | day <game days passed> | char <name> | area <wild|town|interior|scene>
//!                    surv "<id> <base> <level> <flags> <x> <y> <z> <space> <fled>"   flags: 1 placed ref, 2 spawn (NetId), 4 exterior, 8 story (refused)
//!                    hunt_placed "<hunt> <netid:base,...>"          the host placed the survivor and its squad
//!                    hunt_denied "<hunt> <reason>"                  the host's engine said no (interior, town, in sight, scene...)
//!   server -> host   hunt "<hunt> <space> <x> <y> <z> <yaw> <band> S <base> <ref|0> <fled> <cautious> C <counters,..|-> M <base>:<c|o>:<tag> ..."
//!   server -> all    hunt_roster "<hunt> <netid:base:c|o,...>"        (and to a game that joins while it lasts)
//!                    hunt_end "<hunt>"

use crate::coop::{Out, To};
use crate::hits::Hit;
use std::collections::{BTreeMap, VecDeque};
use std::fs::OpenOptions;
use std::io::Write;
use std::path::PathBuf;

pub const NS: &str = crate::coop::NS;
pub const CATALOG: &str = include_str!("../data/grudge-catalog.txt");

/// A tactic count halves when a profile's total reaches this (so the profile follows how the player fights NOW and stays bounded).
pub const WINDOW: u32 = 2000;
/// A survivor not seen again within this many in-game days is forgotten.
pub const FADE_DAYS: f64 = 3.0;
/// The most hunts: one per this many in-game days and one per this many real seconds, per campaign.
pub const HUNT_EVERY_DAYS: f64 = 2.0;
pub const HUNT_EVERY_SECS: u64 = 3600;
/// A survivor must have been gone this long (real seconds / game days) before it returns: "later".
pub const MIN_AWAY_SECS: u64 = 300;
pub const MIN_AWAY_DAYS: f64 = 0.1;
/// How long a survivor stays away and how long the conditions must hold before a hunt starts. `fast` is for tests and the gym only
/// (`--grudge-fast`): the caps (2 game days, 1 real hour) are never scaled.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Timing {
    pub min_away_secs: u64,
    pub ripen_base: f64,
    pub ripen_span: usize,
}

impl Timing {
    pub const NORMAL: Timing = Timing { min_away_secs: MIN_AWAY_SECS, ripen_base: 20.0, ripen_span: 41 };
    pub const FAST: Timing = Timing { min_away_secs: 4, ripen_base: 1.0, ripen_span: 3 };
}

/// Squad members per party member: the arena sim's first measured starting point (a squad of the party's size wipes the scripted parties).
pub const SQUAD_SCALE: f64 = 0.6;
/// The most survivors remembered per campaign.
pub const MAX_SURVIVORS: usize = 16;
/// A hunt's squad dissolves after this long (real seconds) at the latest.
pub const HUNT_TTL: f64 = 900.0;
/// The host must answer a `hunt` within this long.
pub const ACK_WAIT: f64 = 30.0;
/// The ground a game's `area` report stays good for.
pub const AREA_FRESH: f64 = 20.0;
/// An ambush is this far from the nearest player at the least, and no farther than MAX from the party's centre.
pub const AMBUSH_MIN: f32 = 2200.0;
pub const AMBUSH_MAX: f32 = 3600.0;
/// The party's centre moving farther than this between two route samples (1 s apart) is a jump, not a walk (a sprint is ~600 a second).
pub const TRAIL_JUMP: f32 = 1500.0;
/// Every counter is a answer to one tactic; the share of the squad they may be.
pub const COUNTER_SHARE: f64 = 0.5;
const LEDGER_MAX_LINES: usize = 400;
const MAX_LEVEL: u32 = 100;

fn hex(s: &str) -> Option<u32> {
    u32::from_str_radix(s, 16).ok().filter(|&v| v != 0)
}

// ---------------------------------------------------------------------------------------------------------------------------------
// The catalog: vanilla levelled lists and what their actors carry
// ---------------------------------------------------------------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq)]
pub struct Entry {
    pub list: u32,
    pub level: u32,
    pub base: u32,
    pub edid: String,
    pub tags: Vec<String>,
}

impl Entry {
    pub fn has(&self, t: &str) -> bool {
        self.tags.iter().any(|x| x == t)
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct List {
    pub form: u32,
    pub edid: String,
    pub family: String,
}

#[derive(Debug, Clone, Default)]
pub struct Catalog {
    pub lists: Vec<List>,
    pub entries: Vec<Entry>,
    pub res: Vec<(String, u32, u32)>,   // element, grade %, ALCH
    pub wards: Vec<(u32, u32)>,         // min pc level, SPEL
    pub detect: Option<u32>,
    pub shields: Vec<(u32, u32)>,       // min pc level, ARMO
    pub factions: Vec<(String, u32)>,
}

impl Catalog {
    pub fn parse(text: &str) -> Catalog {
        let mut c = Catalog::default();
        for line in text.lines() {
            let t: Vec<&str> = line.split_whitespace().collect();
            match t.first().copied() {
                Some("list") if t.len() == 4 => {
                    if let Some(form) = hex(t[1]) {
                        c.lists.push(List { form, edid: t[2].into(), family: t[3].into() });
                    }
                }
                Some("e") if t.len() == 6 => {
                    if let (Some(list), Some(base), Ok(level)) = (hex(t[1]), hex(t[3]), t[2].parse::<u32>()) {
                        c.entries.push(Entry { list, level, base, edid: t[4].into(), tags: t[5].split(',').map(String::from).collect() });
                    }
                }
                Some("res") if t.len() == 4 => {
                    if let (Ok(g), Some(f)) = (t[2].parse::<u32>(), hex(t[3])) {
                        c.res.push((t[1].into(), g, f));
                    }
                }
                Some("ward") if t.len() == 3 => {
                    if let (Ok(l), Some(f)) = (t[1].parse::<u32>(), hex(t[2])) {
                        c.wards.push((l, f));
                    }
                }
                Some("detect") if t.len() == 2 => c.detect = hex(t[1]),
                Some("shield") if t.len() == 3 => {
                    if let (Ok(l), Some(f)) = (t[1].parse::<u32>(), hex(t[2])) {
                        c.shields.push((l, f));
                    }
                }
                Some("faction") if t.len() == 3 => {
                    if let Some(f) = hex(t[2]) {
                        c.factions.push((t[1].into(), f));
                    }
                }
                _ => {}
            }
        }
        c
    }

    pub fn vanilla() -> Catalog {
        Catalog::parse(CATALOG)
    }

    /// The entry a base is (the resolved NPC_ record of a vanilla levelled list), if it is one: this is what makes a survivor eligible.
    pub fn entry_of(&self, base: u32) -> Option<&Entry> {
        self.entries.iter().find(|e| e.base == base)
    }

    pub fn family_of(&self, base: u32) -> Option<&str> {
        let e = self.entry_of(base)?;
        self.lists.iter().find(|l| l.form == e.list).map(|l| l.family.as_str())
    }

    fn lists_of<'a>(&'a self, family: &'a str) -> impl Iterator<Item = &'a List> {
        self.lists.iter().filter(move |l| l.family == family)
    }

    /// What a vanilla levelled list offers at a PC level: the entries of the highest level that is not above it (the engine's rule for an
    /// ordinary list), and, after that, each lower level, highest first (a squad short of budget takes a lower tier of the same list).
    pub fn tiers(&self, list: u32, band: u32) -> Vec<Vec<&Entry>> {
        let mut levels: Vec<u32> = self.entries.iter().filter(|e| e.list == list && e.level <= band.max(1)).map(|e| e.level).collect();
        levels.sort_unstable_by(|a, b| b.cmp(a));
        levels.dedup();
        levels.into_iter().map(|l| self.entries.iter().filter(|e| e.list == list && e.level == l).collect()).collect()
    }

    fn by_level<T: Copy>(&self, v: &[(u32, T)], level: u32) -> Option<T> {
        v.iter().filter(|(l, _)| *l <= level).max_by_key(|(l, _)| *l).map(|(_, x)| *x).or(v.first().map(|x| x.1))
    }
}

/// A tiny deterministic generator (the hunt's id is its seed: the same hunt picks the same members everywhere and in every test).
pub struct Rng(u64);

impl Rng {
    pub fn new(seed: u64) -> Rng {
        Rng(seed.wrapping_mul(0x9E3779B97F4A7C15) ^ 0xD1B54A32D192ED03)
    }
    pub fn next(&mut self) -> u64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        self.0
    }
    pub fn below(&mut self, n: usize) -> usize {
        (self.next() >> 11) as usize % n.max(1)
    }
}

// ---------------------------------------------------------------------------------------------------------------------------------
// Slice 1: the tactics profile
// ---------------------------------------------------------------------------------------------------------------------------------

const FIELDS: [&str; 20] = [
    "melee", "ranged", "spell", "unarmed", "sneak", "power", "bash", "shout", "heal", "heavy", "light", "bare", "fire", "frost", "shock", "destr", "conj", "resto", "alter", "illus",
];

#[derive(Debug, Clone, Default, PartialEq)]
pub struct Tactics {
    pub n: [u32; 20],
    pub range_sum: f64, // of the ranged/spell hits' distances, in units
    pub range_n: u32,
}

fn field(name: &str) -> Option<usize> {
    FIELDS.iter().position(|f| *f == name)
}

impl Tactics {
    pub fn get(&self, name: &str) -> u32 {
        field(name).map_or(0, |i| self.n[i])
    }

    pub fn add(&mut self, name: &str, k: u32) {
        if let Some(i) = field(name) {
            self.n[i] = self.n[i].saturating_add(k);
        }
        self.bound();
    }

    /// Counts are halved when their total reaches WINDOW, so the profile is bounded and follows the player's recent play.
    fn bound(&mut self) {
        let total: u32 = self.n.iter().sum();
        if total >= WINDOW {
            for v in self.n.iter_mut() {
                *v /= 2;
            }
            self.range_sum /= 2.0;
            self.range_n /= 2;
        }
    }

    /// Blows landed (melee + ranged + spell + unarmed): the denominator of the shares.
    pub fn hits(&self) -> u32 {
        self.get("melee") + self.get("ranged") + self.get("spell") + self.get("unarmed")
    }

    pub fn share(&self, name: &str) -> f64 {
        let h = self.hits();
        if h == 0 {
            0.0
        } else {
            self.get(name) as f64 / h as f64
        }
    }

    pub fn armour_samples(&self) -> u32 {
        self.get("heavy") + self.get("light") + self.get("bare")
    }

    pub fn merge(&mut self, o: &Tactics) {
        for (a, b) in self.n.iter_mut().zip(o.n.iter()) {
            *a = a.saturating_add(*b);
        }
        self.range_sum += o.range_sum;
        self.range_n = self.range_n.saturating_add(o.range_n);
        self.bound();
    }

    pub fn is_empty(&self) -> bool {
        self.n.iter().all(|&v| v == 0)
    }

    fn encode(&self) -> String {
        let mut s: Vec<String> = FIELDS.iter().zip(self.n.iter()).filter(|(_, &v)| v > 0).map(|(f, v)| format!("{f}={v}")).collect();
        if self.range_n > 0 {
            s.push(format!("rs={:.0}", self.range_sum));
            s.push(format!("rn={}", self.range_n));
        }
        s.join(" ")
    }

    fn decode<'a>(it: impl Iterator<Item = &'a str>) -> Tactics {
        let mut t = Tactics::default();
        for kv in it {
            let Some((k, v)) = kv.split_once('=') else { continue };
            match (k, v.parse::<f64>().ok().filter(|v| v.is_finite() && *v >= 0.0)) {
                ("rs", Some(v)) => t.range_sum = v.min(1e9),
                ("rn", Some(v)) => t.range_n = v.min(1e6) as u32,
                (k, Some(v)) => {
                    if let Some(i) = field(k) {
                        t.n[i] = (v as u32).min(WINDOW * 4);
                    }
                }
                _ => {}
            }
        }
        t
    }

    /// What the party's tactics make weak (section 12 C's table), strongest first, each weakness once.
    pub fn weaknesses(&self) -> Vec<(Weakness, f64)> {
        let mut w = Vec::new();
        let h = self.hits();
        if h >= 5 {
            let spell = self.share("spell");
            if spell >= 0.25 {
                w.push((Weakness::Mage, spell));
            }
            let melee = self.share("melee") + self.share("unarmed");
            if melee >= 0.6 {
                w.push((Weakness::MeleeHeavy, melee));
            }
            let sneak = self.get("sneak") as f64 / h as f64;
            if self.get("sneak") >= 3 && sneak >= 0.1 {
                w.push((Weakness::Sneak, (sneak * 2.0).min(1.0)));
            }
        }
        if self.get("heal") >= 5 {
            w.push((Weakness::Healer, (self.get("heal") as f64 / 20.0).min(1.0)));
        }
        let a = self.armour_samples();
        if a >= 5 && self.get("heavy") as f64 / a as f64 >= 0.5 {
            // a heavy-armour player is slow: fast light flankers; the same samples with a good deal of blows taken in melee make a tank
            w.push((Weakness::HeavyArmour, self.get("heavy") as f64 / a as f64));
        }
        if self.get("shout") >= 3 {
            w.push((Weakness::Shouter, (self.get("shout") as f64 / 12.0).min(1.0)));
        }
        w.sort_by(|a, b| b.1.total_cmp(&a.1));
        w
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Weakness {
    Mage,
    MeleeHeavy,
    Sneak,
    Healer,
    HeavyArmour,
    Shouter,
}

impl Weakness {
    /// The catalog tags a member must carry to answer this tactic (any one of the groups, every tag of the group), best group first.
    /// The answers are the doc's table: a mage-hunter (a caster with a ward or absorb), archers against melee, a tracker or Detect
    /// Life against a sneak, a brute against a healer or a tank, a flanker against slow heavy armour, an interrupter against a shouter.
    pub fn wants(self) -> &'static [&'static [&'static str]] {
        match self {
            Weakness::Mage => &[&["mage", "ward", "absorb"], &["mage", "ward"]],
            Weakness::MeleeHeavy => &[&["archer", "bow"]],
            Weakness::Sneak => &[&["tracker"], &["detect_life"]],
            Weakness::Healer => &[&["brute"]],
            Weakness::HeavyArmour => &[&["flanker", "dagger"], &["flanker"]],
            Weakness::Shouter => &[&["bash", "shield"], &["stagger_spell"]],
        }
    }
    pub fn name(self) -> &'static str {
        match self {
            Weakness::Mage => "mage",
            Weakness::MeleeHeavy => "melee",
            Weakness::Sneak => "sneak",
            Weakness::Healer => "healer",
            Weakness::HeavyArmour => "heavy",
            Weakness::Shouter => "shouter",
        }
    }
}

/// A character's key: (player id, character name). The campaign is the ledger's directory.
type Who = (String, String);

// ---------------------------------------------------------------------------------------------------------------------------------
// Survivors (part A)
// ---------------------------------------------------------------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq)]
pub struct Survivor {
    pub key: String,        // "r<ref>" for a placed ref, "b<base>" for a spawn (its levelled base is the identity)
    pub id: u32,            // the ref or NetId the report named (a NetId means nothing after a restart)
    pub base: u32,
    pub level: u32,
    pub family: String,
    pub placed: bool,       // a placed ref the game can find again
    pub fled: bool,
    pub cautious: u8,       // how many fights it left alive by running (each makes it flee earlier, never stronger)
    pub seen_day: f64,
    pub seen_unix: u64,
    pub fight: Tactics,     // what the party did in THAT fight
    pub pos: [f32; 3],
    pub space: u32,
    pub hunts: u32,
    /// the server's clock at the last report of it (not kept in the ledger): a repeated report of one fight is one fight
    pub at: f64,
}

impl Survivor {
    fn encode(&self) -> String {
        format!(
            "surv {} {:08X} {:08X} {} {} {} {} {} {:.3} {} {:.0} {:.0} {:.0} {:08X} {}",
            self.key,
            self.id,
            self.base,
            self.level,
            self.family,
            self.placed as u8,
            self.fled as u8,
            self.cautious,
            self.seen_day,
            self.seen_unix,
            self.pos[0],
            self.pos[1],
            self.pos[2],
            self.space,
            self.fight.encode()
        )
    }

    fn decode(t: &[&str]) -> Option<Survivor> {
        if t.len() < 15 {
            return None;
        }
        Some(Survivor {
            key: t[1].to_string(),
            id: hex(t[2]).unwrap_or(0),
            base: hex(t[3])?,
            level: t[4].parse().ok()?,
            family: t[5].to_string(),
            placed: t[6] == "1",
            fled: t[7] == "1",
            cautious: t[8].parse().ok()?,
            seen_day: t[9].parse().ok()?,
            seen_unix: t[10].parse().ok()?,
            pos: [t[11].parse().ok()?, t[12].parse().ok()?, t[13].parse().ok()?],
            space: u32::from_str_radix(t[14], 16).ok()?,
            fight: Tactics::decode(t[15..].iter().copied()),
            hunts: 0,
            at: f64::NEG_INFINITY,
        })
    }
}

/// What the survivor itself is given on its return (the same actor, its own fight): vanilla potions, a ward, a shield, Detect Life.
#[derive(Debug, Clone, PartialEq)]
pub enum Counter {
    Resist { element: String, grade: u32, potion: u32 },
    Ward(u32),
    Shield(u32),
    DetectLife(u32),
}

impl Counter {
    fn wire(&self) -> String {
        match self {
            Counter::Resist { element, grade, potion } => format!("res:{element}:{grade}:{potion:08X}"),
            Counter::Ward(f) => format!("ward:{f:08X}"),
            Counter::Shield(f) => format!("shield:{f:08X}"),
            Counter::DetectLife(f) => format!("detect:{f:08X}"),
        }
    }
}

/// The survivor's own counters, from what the party did in its fight. At most three, strongest first.
pub fn counters_for(cat: &Catalog, fight: &Tactics, level: u32) -> Vec<Counter> {
    let mut v: Vec<(f64, Counter)> = Vec::new();
    let h = fight.hits().max(1) as f64;
    for (school, el) in [("fire", "fire"), ("frost", "frost"), ("shock", "shock")] {
        let n = fight.get(school);
        if n >= 2 {
            let grade = if level <= 10 { 25 } else if level <= 25 { 50 } else { 75 };
            if let Some(&(_, g, p)) = cat.res.iter().filter(|(e, g, _)| e == el && *g <= grade).max_by_key(|(_, g, _)| *g) {
                v.push((n as f64 / h + 1.0, Counter::Resist { element: el.into(), grade: g, potion: p }));
            }
        }
    }
    if fight.share("spell") >= 0.25 && fight.get("spell") >= 2 {
        if let Some(w) = cat.by_level(&cat.wards, level) {
            v.push((fight.share("spell") + 0.5, Counter::Ward(w)));
        }
    }
    if fight.share("ranged") >= 0.25 && fight.get("ranged") >= 2 {
        if let Some(s) = cat.by_level(&cat.shields, level) {
            v.push((fight.share("ranged") + 0.5, Counter::Shield(s)));
        }
    }
    if fight.get("sneak") >= 2 {
        if let Some(d) = cat.detect {
            v.push((fight.get("sneak") as f64 / h + 0.5, Counter::DetectLife(d)));
        }
    }
    v.sort_by(|a, b| b.0.total_cmp(&a.0));
    v.into_iter().take(3).map(|x| x.1).collect()
}

// ---------------------------------------------------------------------------------------------------------------------------------
// Part C: the squad
// ---------------------------------------------------------------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq)]
pub struct Member {
    pub base: u32,
    pub list: u32,
    pub level: u32,
    pub edid: String,
    /// Some(weakness) = picked because it answers that tactic of the party; None = an ordinary member of the survivor's family.
    pub counter: Option<Weakness>,
    pub tag: String,
    pub cost: u32,
}

#[derive(Debug, Clone, Default, PartialEq)]
pub struct Squad {
    pub members: Vec<Member>,
    pub cost: u32,
    pub budget: u32,
}

impl Squad {
    pub fn counters(&self) -> usize {
        self.members.iter().filter(|m| m.counter.is_some()).count()
    }
}

/// The level band for enemies from the party's levels (section 11): 0.5 x the highest + 0.5 x the mean.
pub fn level_band(levels: &[u32]) -> u32 {
    if levels.is_empty() {
        return 1;
    }
    let max = *levels.iter().max().unwrap() as f64;
    let mean = levels.iter().map(|&l| l as f64).sum::<f64>() / levels.len() as f64;
    ((0.5 * max + 0.5 * mean).round() as u32).clamp(1, MAX_LEVEL)
}

/// The Director's seam (section 8). The Director is not built; this is its interface and a simple stand-in.
pub trait Director {
    /// The cost the party can spend on one addition at this level band, in budget points.
    fn budget(&self, party: usize, band: u32) -> u32;
    /// Whether the pacing allows an addition now (never in a relax, never right after a near-wipe).
    fn allows(&self, now: f64, near_wipe: bool) -> bool;
}

/// The stand-in budget (section 7's table in points): 2 points a player plus 2 for the survivor; a member costs 1 well under the band, 2 near it,
/// and a counter costs one more. A near-wipe is a relax: no addition for NEAR_WIPE_COOLDOWN seconds after it.
pub struct SimpleBudget {
    pub cooldown: f64,
    last_wipe: std::cell::Cell<Option<f64>>,
}

pub const NEAR_WIPE_COOLDOWN: f64 = 180.0;

impl Default for SimpleBudget {
    fn default() -> Self {
        SimpleBudget { cooldown: NEAR_WIPE_COOLDOWN, last_wipe: std::cell::Cell::new(None) }
    }
}

impl Director for SimpleBudget {
    fn budget(&self, party: usize, _band: u32) -> u32 {
        2 * party.clamp(1, 5) as u32 + 2
    }
    fn allows(&self, now: f64, near_wipe: bool) -> bool {
        if near_wipe {
            self.last_wipe.set(Some(now));
        }
        self.last_wipe.get().is_none_or(|w| now - w >= self.cooldown)
    }
}

fn member_cost(e: &Entry, band: u32, counter: bool) -> u32 {
    (if e.level + 4 >= band { 2 } else { 1 }) + counter as u32
}

fn tag_of(e: &Entry, counter: Option<Weakness>) -> String {
    for t in ["brute", "archer", "ward", "tracker", "flanker", "bash", "mage", "tank", "1h", "2h"] {
        if e.has(t) {
            return if counter.is_some() || t != "1h" { t.to_string() } else { "melee".into() };
        }
    }
    "plain".into()
}

/// Section 12 C's squad: unmodified actors from the vanilla lists of the survivor's family at the level band, `size` of them. The party's
/// weaknesses (strongest first) pick up to min(weaknesses, size / 2) counters, one per tactic, each from a member that already carries
/// the answer; the rest are ordinary members of the same lists in the encounter's usual mix. Cost never passes the budget (a member too
/// dear is taken a tier down in its own list; nothing is invented or altered).
pub fn pick_squad(cat: &Catalog, family: &str, band: u32, size: usize, weak: &[(Weakness, f64)], budget: u32, seed: u64) -> Squad {
    let mut rng = Rng::new(seed);
    let mut sq = Squad { budget, ..Default::default() };
    let slots = ((size as f64 * COUNTER_SHARE).floor() as usize).min(weak.len());
    let mut seen: Vec<Weakness> = Vec::new();
    let mut lists: Vec<&List> = cat.lists_of(family).collect();
    let beasts: Vec<&List> = cat.lists_of("beast").collect();
    for (w, _) in weak {
        if sq.counters() >= slots || sq.members.len() >= size {
            break;
        }
        if seen.contains(w) {
            continue;
        }
        seen.push(*w);
        // candidates: the top tier of each list (the family's, and the beasts' for a tracker) whose entries carry the answer
        let pool: Vec<&List> = if *w == Weakness::Sneak { lists.iter().copied().chain(beasts.iter().copied()).collect() } else { lists.clone() };
        let mut found: Option<&Entry> = None;
        'groups: for group in w.wants() {
            let mut cands: Vec<&Entry> = Vec::new();
            for l in &pool {
                if let Some(top) = cat.tiers(l.form, band).first() {
                    cands.extend(top.iter().filter(|e| group.iter().all(|t| e.has(t))));
                }
            }
            if !cands.is_empty() {
                let i = rng.below(cands.len());
                found = Some(cands[i]);
                break 'groups;
            }
        }
        let Some(e) = found else { continue };
        let cost = member_cost(e, band, true);
        if sq.cost + cost > budget {
            continue;
        }
        sq.cost += cost;
        sq.members.push(Member { base: e.base, list: e.list, level: e.level, edid: e.edid.clone(), counter: Some(*w), tag: tag_of(e, Some(*w)), cost });
    }
    // the ordinary members: the encounter's usual mix, melee first (section 7: a ranged unit at two players, a support at three, ...)
    lists.sort_by_key(|l| l.form);
    let role_of = |l: &List| -> &'static str {
        let tags: Vec<&Entry> = cat.entries.iter().filter(|e| e.list == l.form).collect();
        if tags.iter().any(|e| e.has("archer")) {
            "archer"
        } else if tags.iter().any(|e| e.has("mage")) {
            "mage"
        } else {
            "melee"
        }
    };
    let want = ["melee", "archer", "melee", "mage", "melee"];
    let mut k = 0;
    let mut guard = 0;
    while sq.members.len() < size && guard < 40 {
        guard += 1;
        let role = want[k % want.len()];
        k += 1;
        let ls: Vec<&&List> = lists.iter().filter(|l| role_of(l) == role).collect();
        if ls.is_empty() {
            continue;
        }
        let l = ls[rng.below(ls.len())];
        // the top tier, or lower tiers if the budget is short
        for tier in cat.tiers(l.form, band) {
            let e = tier[rng.below(tier.len())];
            let cost = member_cost(e, band, false);
            if sq.cost + cost <= budget {
                sq.cost += cost;
                sq.members.push(Member { base: e.base, list: e.list, level: e.level, edid: e.edid.clone(), counter: None, tag: tag_of(e, None), cost });
                break;
            }
        }
        if sq.cost >= budget {
            break;
        }
    }
    sq
}

// ---------------------------------------------------------------------------------------------------------------------------------
// Where the ambush goes
// ---------------------------------------------------------------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Ambush {
    pub pos: [f32; 3],
    pub yaw: f32,
}

pub struct PlaceCtx<'a> {
    pub space: u32,
    pub centre: [f32; 3],
    pub heading: [f32; 2], // a unit vector in xy: the party's route
    pub players: &'a [[f32; 3]],
    pub seed: u64,
}

/// Where a hunting party waits: ahead on the party's route, out of the party's reach and (the host's engine checks it) out of its sight.
pub trait Placer {
    fn ambush(&self, c: &PlaceCtx) -> Option<Ambush>;
}

/// No navmesh to hand: a point on the ring ahead of the party (the host's engine refuses one it cannot stand on or that is in sight).
pub struct RingPlacer;

impl Placer for RingPlacer {
    fn ambush(&self, c: &PlaceCtx) -> Option<Ambush> {
        let mut rng = Rng::new(c.seed);
        let spread = (rng.below(81) as f32 - 40.0).to_radians(); // within 40 degrees of the route
        let dist = AMBUSH_MIN + 200.0 + rng.below(((AMBUSH_MAX - AMBUSH_MIN - 400.0) as usize).max(1)) as f32;
        let (s, co) = spread.sin_cos();
        let d = [c.heading[0] * co - c.heading[1] * s, c.heading[0] * s + c.heading[1] * co];
        let pos = [c.centre[0] + d[0] * dist, c.centre[1] + d[1] * dist, c.centre[2]];
        ambush_ok(c, pos).then_some(Ambush { pos, yaw: (-d[1]).atan2(-d[0]) })
    }
}

/// With the game's navmesh (the story's gamedata): a spot on the walkable surface ahead of the party that a body can WALK to the party from
/// (so never behind a wall or a cliff the navmesh does not cross). Its world is the party's worldspace: an interior has none, so none
/// is picked there.
pub struct NavPlacer<'a>(pub &'a crate::gamedata::navmesh::Navmeshes);

impl Placer for NavPlacer<'_> {
    fn ambush(&self, c: &PlaceCtx) -> Option<Ambush> {
        let tris = self.0.triangles_near(c.space, 0, c.centre, AMBUSH_MAX);
        let mut cands: Vec<[f32; 3]> = tris
            .into_iter()
            .map(|t| t.2)
            .filter(|p| {
                let (dx, dy) = (p[0] - c.centre[0], p[1] - c.centre[1]);
                let d = (dx * dx + dy * dy).sqrt();
                d >= AMBUSH_MIN + 200.0 && d <= AMBUSH_MAX && (dx * c.heading[0] + dy * c.heading[1]) / d.max(1.0) >= 0.5 && ambush_ok(c, *p)
            })
            .collect();
        if cands.is_empty() {
            return None;
        }
        let mut rng = Rng::new(c.seed);
        for _ in 0..12 {
            let i = rng.below(cands.len());
            let p = cands.swap_remove(i);
            // reachable on foot, without a detour of more than 1.8 times the straight line
            if let Some(r) = self.0.route(c.space, 0, p, c.centre, 200.0, 4000) {
                let len: f32 = r.windows(2).map(|w| ((w[0][0] - w[1][0]).powi(2) + (w[0][1] - w[1][1]).powi(2)).sqrt()).sum();
                let straight = ((p[0] - c.centre[0]).powi(2) + (p[1] - c.centre[1]).powi(2)).sqrt();
                if len <= 1.8 * straight + 400.0 {
                    return Some(Ambush { pos: p, yaw: (c.centre[1] - p[1]).atan2(c.centre[0] - p[0]) });
                }
            }
            if cands.is_empty() {
                break;
            }
        }
        None
    }
}

/// The rules every placer keeps: far enough from every player.
pub fn ambush_ok(c: &PlaceCtx, pos: [f32; 3]) -> bool {
    c.players.iter().all(|p| ((p[0] - pos[0]).powi(2) + (p[1] - pos[1]).powi(2)).sqrt() >= AMBUSH_MIN)
}

// ---------------------------------------------------------------------------------------------------------------------------------
// The engine of it
// ---------------------------------------------------------------------------------------------------------------------------------

#[derive(Debug, Clone)]
pub struct PlayerView {
    pub id: u16,
    pub pid: String,
    pub pos: [f32; 3],
    pub space: u32,
}

pub struct Ctx<'a> {
    pub players: &'a [PlayerView],
    pub host: u16,
    pub unix: u64,
    /// all but one of the party down, or the one standing under a quarter health (the Director's near-wipe), now
    pub near_wipe: bool,
    /// a story stage moved lately (the campaign's quests are doing something): no ambush while it is busy
    pub story_busy: bool,
    pub placer: &'a dyn Placer,
}

#[derive(Debug, Clone, PartialEq)]
enum Phase {
    Asked { since: f64 },
    Active { since: f64, netids: Vec<(u32, u32, bool)> },
}

#[derive(Debug, Clone)]
struct Hunt {
    id: u32,
    key: String,
    phase: Phase,
    members: Vec<Member>,
    /// the bases the host was asked to place (the survivor's, then the members'): nothing else is accepted as the hunt's
    asked: Vec<u32>,
    /// the survivor is alive and the squad has not all fallen: ended by kills or the TTL
    alive: Vec<u32>,
}

#[derive(Debug, Clone, Default)]
struct Area {
    kind: String,
    at: f64,
}

pub struct Grudges {
    pub enabled: bool,
    pub squads: bool,
    cat: Catalog,
    path: Option<PathBuf>,
    lines: usize,
    director: Box<dyn Director>,
    timing: Timing,
    /// squad members per party member (`--grudge-squad-scale`): 0.6 is the starting point from the arena sim (docs/sim/COOP-BALANCE.md), to be tuned in the gym
    pub squad_scale: f64,
    profiles: BTreeMap<Who, Tactics>,
    saved: BTreeMap<Who, String>,
    chars: BTreeMap<u16, String>,
    levels: BTreeMap<u16, u32>,
    areas: BTreeMap<u16, Area>,
    fight: Tactics,        // the party's tactics in the fight under way
    fight_last: f64,
    fight_targets: BTreeMap<u32, f64>, // foes struck in it -> when
    survivors: Vec<Survivor>,
    day: f64,
    last_hunt_day: Option<f64>,
    last_hunt_unix: Option<u64>,
    hunt: Option<Hunt>,
    hunt_seq: u32,
    ripe_since: Option<f64>,
    backoff_until: f64,
    denials: u32,
    trail: VecDeque<(f64, [f32; 3])>,
    trail_at: f64,
    diag_at: f64,
    taps: BTreeMap<u16, (f64, f64)>,
    pub stats: Stats,
}

#[derive(Debug, Default, Clone)]
pub struct Stats {
    pub tac: u64,
    pub refused: u64,
    pub survivors_seen: u64,
    pub forgotten: u64,
    pub hunts: u64,
    pub denied: u64,
    pub squad_members: u64,
    pub counters: u64,
}

fn out(to: To, name: &'static str, payload: String) -> Out {
    Out { to, name, payload }
}

impl Grudges {
    pub fn new(enabled: bool, squads: bool, path: Option<PathBuf>) -> Grudges {
        let mut g = Grudges {
            enabled,
            squads: enabled && squads,
            cat: Catalog::vanilla(),
            path,
            lines: 0,
            director: Box::<SimpleBudget>::default(),
            timing: Timing::NORMAL,
            squad_scale: SQUAD_SCALE,
            profiles: BTreeMap::new(),
            saved: BTreeMap::new(),
            chars: BTreeMap::new(),
            levels: BTreeMap::new(),
            areas: BTreeMap::new(),
            fight: Tactics::default(),
            fight_last: f64::NEG_INFINITY,
            fight_targets: BTreeMap::new(),
            survivors: Vec::new(),
            day: 0.0,
            last_hunt_day: None,
            last_hunt_unix: None,
            hunt: None,
            hunt_seq: 0,
            ripe_since: None,
            backoff_until: 0.0,
            denials: 0,
            trail: VecDeque::new(),
            trail_at: f64::NEG_INFINITY,
            diag_at: f64::NEG_INFINITY,
            taps: BTreeMap::new(),
            stats: Stats::default(),
        };
        g.restore();
        g
    }

    pub fn with_director(mut self, d: Box<dyn Director>) -> Grudges {
        self.director = d;
        self
    }

    pub fn with_squad_scale(mut self, s: f64) -> Grudges {
        if s.is_finite() {
            self.squad_scale = s.clamp(0.1, 1.5);
        }
        self
    }

    /// How many members a hunt brings for a party: round(scale x party), at least 1, at most 5.
    pub fn squad_size(&self, party: usize) -> usize {
        ((self.squad_scale * party as f64).round() as usize).clamp(1, 5)
    }

    pub fn with_timing(mut self, t: Timing) -> Grudges {
        self.timing = t;
        self
    }

    pub fn with_catalog(mut self, c: Catalog) -> Grudges {
        self.cat = c;
        self
    }

    pub fn catalog(&self) -> &Catalog {
        &self.cat
    }

    // ---- the ledger ----

    fn restore(&mut self) {
        let Some(p) = self.path.clone() else { return };
        let text = std::fs::read_to_string(&p).unwrap_or_default();
        for line in text.lines() {
            self.lines += 1;
            let t: Vec<&str> = line.split_whitespace().collect();
            match t.first().copied() {
                Some("tac") if t.len() >= 3 => {
                    self.profiles.insert((t[1].to_string(), t[2].to_string()), Tactics::decode(t[3..].iter().copied()));
                }
                Some("surv") => {
                    if let Some(s) = Survivor::decode(&t) {
                        self.survivors.retain(|x| x.key != s.key);
                        self.survivors.push(s);
                    }
                }
                Some("gone") if t.len() == 2 => self.survivors.retain(|x| x.key != t[1]),
                Some("hunt") if t.len() >= 4 => {
                    self.last_hunt_day = t[1].parse().ok().or(self.last_hunt_day);
                    self.last_hunt_unix = t[2].parse().ok().or(self.last_hunt_unix);
                    self.hunt_seq = self.hunt_seq.max(t[3].parse().unwrap_or(0));
                }
                _ => {}
            }
        }
        // the ledger's last word on each profile is what is on disk
        for (k, v) in &self.profiles {
            self.saved.insert(k.clone(), v.encode());
        }
        if self.survivors.len() > MAX_SURVIVORS {
            let cut = self.survivors.len() - MAX_SURVIVORS;
            self.survivors.drain(..cut);
        }
    }

    fn ledger(&mut self, line: String) {
        let Some(p) = self.path.as_ref() else { return };
        if let Ok(mut f) = OpenOptions::new().create(true).append(true).open(p) {
            let _ = writeln!(f, "{line}");
            self.lines += 1;
        }
        if self.lines > LEDGER_MAX_LINES {
            self.compact();
        }
    }

    /// Rewrites the ledger as one line per profile, per survivor and the caps: bounded however long the campaign runs.
    fn compact(&mut self) {
        let Some(p) = self.path.clone() else { return };
        let mut text = String::new();
        for (k, v) in &self.profiles {
            if !v.is_empty() {
                text += &format!("tac {} {} {}\n", k.0, k.1, v.encode());
            }
        }
        for s in &self.survivors {
            text += &s.encode();
            text.push('\n');
        }
        if let (Some(d), Some(u)) = (self.last_hunt_day, self.last_hunt_unix) {
            text += &format!("hunt {d:.3} {u} {}\n", self.hunt_seq);
        }
        let tmp = p.with_extension("tmp");
        if std::fs::write(&tmp, &text).is_ok() && std::fs::rename(&tmp, &p).is_ok() {
            self.lines = text.lines().count();
        }
    }

    // ---- who ----

    fn who(&self, pid: &str, id: u16) -> Who {
        (pid.to_string(), self.chars.get(&id).cloned().unwrap_or_else(|| "-".into()))
    }

    /// Operator seed lines (`tac * * melee=60`, test and tuning only, written into the ledger by hand): a profile every player starts from.
    fn seeded(&self, who: &Who) -> Option<&Tactics> {
        self.profiles.get(&("*".to_string(), "*".to_string())).filter(|_| who.0 != "*")
    }

    pub fn profile_of(&self, pid: &str, character: &str) -> Tactics {
        let mut t = self.profiles.get(&(pid.to_string(), character.to_string())).cloned().unwrap_or_default();
        if let Some(s) = self.seeded(&(pid.to_string(), character.to_string())) {
            if t.is_empty() {
                t = s.clone();
            }
        }
        t
    }

    /// The party's profile: every present player's, summed.
    pub fn party_profile(&self, players: &[PlayerView]) -> Tactics {
        let mut t = Tactics::default();
        for p in players {
            let who = self.who(&p.pid, p.id);
            t.merge(&self.profile_of(&who.0, &who.1));
        }
        t
    }

    fn tap(&mut self, id: u16, now: f64) -> bool {
        let b = self.taps.entry(id).or_insert((30.0, now));
        b.0 = (b.0 + (now - b.1).max(0.0) * 20.0).min(30.0);
        b.1 = now;
        if b.0 < 1.0 {
            return false;
        }
        b.0 -= 1.0;
        true
    }

    fn bump(&mut self, who: &Who, name: &str, k: u32) {
        if who.0 == "*" {
            return;
        }
        self.profiles.entry(who.clone()).or_default().add(name, k);
        self.fight.add(name, k);
    }

    fn snapshot(&mut self, who: &Who) {
        let Some(t) = self.profiles.get(who) else { return };
        let enc = t.encode();
        if self.saved.get(who) != Some(&enc) {
            self.saved.insert(who.clone(), enc.clone());
            self.ledger(format!("tac {} {} {}", who.0, who.1, enc));
        }
    }

    // ---- telemetry in ----

    /// A blow or a spell cast: the fight under way (its own record of the party's tactics), or a new one if the last was over 30 s ago.
    fn open_fight(&mut self, now: f64) {
        if now - self.fight_last > 30.0 {
            self.fight = Tactics::default();
            self.fight_targets.clear();
        }
        self.fight_last = now;
    }

    /// A relayed blow (hits.rs): what the weapon was and how it was struck. `pid` is the attacker's player id. `range` is the distance.
    pub fn on_hit(&mut self, sender: u16, pid: &str, h: &Hit, now: f64, range: Option<f32>) {
        if !self.enabled {
            return;
        }
        let who = self.who(pid, sender);
        self.open_fight(now);
        let kind = match h.kind {
            'm' => "melee",
            'r' => "ranged",
            's' => "spell",
            _ => "unarmed",
        };
        self.bump(&who, kind, 1);
        if h.flags & 1 != 0 {
            self.bump(&who, "power", 1);
        }
        if h.flags & 2 != 0 {
            self.bump(&who, "sneak", 1);
        }
        if h.flags & 4 != 0 {
            self.bump(&who, "bash", 1);
        }
        if let Some(r) = range {
            if (h.kind == 'r' || h.kind == 's') && r.is_finite() {
                let p = self.profiles.entry(who.clone()).or_default();
                p.range_sum += r as f64;
                p.range_n += 1;
            }
        }
        self.fight_targets.insert(h.target, now);
        // a hit on a remembered survivor refreshes its record
        let day = self.day;
        if let Some(s) = self.survivors.iter_mut().find(|s| s.id == h.target) {
            s.seen_day = day;
        }
        self.snapshot(&who);
    }

    /// The games' own lines. `pid` is the sender's player id (coop.rs keeps it).
    pub fn on_event(&mut self, sender: u16, pid: &str, name: &str, payload: &str, now: f64, ctx: &Ctx) -> Vec<Out> {
        let mut o = Vec::new();
        if !self.enabled {
            return o;
        }
        match name {
            "tac" => {
                if !self.tap(sender, now) {
                    self.stats.refused += 1;
                    return o;
                }
                self.on_tac(sender, pid, payload, now, ctx.host);
            }
            "surv" => self.on_surv(sender, pid, payload, now, ctx),
            "hunt_placed" => self.on_placed(sender, payload, now, ctx, &mut o),
            "hunt_denied" => {
                if sender == ctx.host {
                    self.on_denied(payload, now)
                }
            }
            _ => {}
        }
        o
    }

    fn on_tac(&mut self, sender: u16, pid: &str, payload: &str, now: f64, host: u16) {
        self.stats.tac += 1;
        let t: Vec<&str> = payload.split_whitespace().collect();
        let Some(&tag) = t.first() else { return };
        let arg = t.get(1).copied().unwrap_or("");
        match tag {
            "char" => {
                let c: String = arg.chars().filter(|c| c.is_alphanumeric() || *c == '_' || *c == '-').take(32).collect();
                if !c.is_empty() {
                    self.chars.insert(sender, c);
                }
            }
            "level" => {
                if let Ok(l) = arg.parse::<u32>() {
                    self.levels.insert(sender, l.clamp(1, MAX_LEVEL));
                }
            }
            "day" if sender == host => {
                // (the world host's clock is the campaign's: another game cannot move the caps or the fading of what the party fought)
                if let Ok(d) = arg.parse::<f64>() {
                    if d.is_finite() && d >= 0.0 && d < 1e6 {
                        self.day = self.day.max(d);
                        // an operator's seed line (the gym's) says "seen N days before the first day a game reports" with a negative day
                        for s in self.survivors.iter_mut().filter(|s| s.seen_day < 0.0) {
                            s.seen_day = (d + s.seen_day).max(0.0);
                        }
                    }
                }
            }
            "area" => {
                if matches!(arg, "wild" | "town" | "interior" | "scene") {
                    self.areas.insert(sender, Area { kind: arg.to_string(), at: now });
                }
            }
            _ => {
                let who = self.who(pid, sender);
                match tag {
                    "school" if ["fire", "frost", "shock", "destr", "conj", "resto", "alter", "illus"].contains(&arg) => {
                        self.open_fight(now);
                        self.bump(&who, arg, 1);
                    }
                    "shout" => self.bump(&who, "shout", 1),
                    "heal" => self.bump(&who, "heal", 1),
                    "armor" if ["heavy", "light"].contains(&arg) => self.bump(&who, arg, 1),
                    "armor" if arg == "none" => self.bump(&who, "bare", 1),
                    "range" => {
                        if let Some(r) = arg.parse::<f64>().ok().filter(|r| r.is_finite() && *r >= 0.0 && *r < 20000.0) {
                            let p = self.profiles.entry(who.clone()).or_default();
                            p.range_sum += r;
                            p.range_n += 1;
                        }
                    }
                    _ => {}
                }
                self.snapshot(&who);
            }
        }
    }

    fn on_surv(&mut self, sender: u16, pid: &str, payload: &str, now: f64, ctx: &Ctx) {
        let t: Vec<&str> = payload.split_whitespace().collect();
        if t.len() != 9 {
            self.stats.refused += 1;
            return;
        }
        let (Some(id), Some(base)) = (hex(t[0]), hex(t[1])) else { self.stats.refused += 1; return };
        let (Ok(level), Ok(flags), Ok(fled)) = (t[2].parse::<u32>(), t[3].parse::<u8>(), t[8].parse::<u8>()) else { self.stats.refused += 1; return };
        let pos: Vec<f32> = t[4..7].iter().filter_map(|v| v.parse::<f32>().ok().filter(|v| v.is_finite())).collect();
        let Some(space) = u32::from_str_radix(t[7], 16).ok() else { self.stats.refused += 1; return };
        if pos.len() != 3 {
            self.stats.refused += 1;
            return;
        }
        // story safety: the game says it is a story actor, or it is no vanilla encounter base at all (a unique, a boss, a quest NPC),
        // or it is not an exterior fight: never remembered
        let Some(family) = self.cat.family_of(base).filter(|f| *f != "beast").map(String::from) else { self.stats.refused += 1; return };
        if flags & 8 != 0 || flags & 4 == 0 || (flags & 3) == 0 {
            self.stats.refused += 1;
            return;
        }
        // only a foe the party struck in the fight under way: the hits the server relayed name it
        if !self.fight_targets.contains_key(&id) {
            self.stats.refused += 1;
            return;
        }
        let _ = (sender, pid);
        let placed = flags & 1 != 0;
        let key = if placed { format!("r{id:08X}") } else { format!("b{base:08X}") };
        let fled = fled != 0;
        let (day, unix) = (self.day, ctx.unix);
        let fight = self.fight.clone();
        let prior = self.survivors.iter().position(|s| s.key == key);
        if prior.is_some_and(|i| now - self.survivors[i].at < 120.0) {
            return; // the same fight reported again (another tick, a retry): once
        }
        self.stats.survivors_seen += 1;
        let (cautious, hunts) = prior.map_or((0, 0), |i| (self.survivors[i].cautious, self.survivors[i].hunts));
        let mut s = Survivor {
            key: key.clone(),
            id,
            base,
            level: level.clamp(1, MAX_LEVEL),
            family,
            placed,
            fled,
            cautious: (cautious + fled as u8).min(2),
            seen_day: day,
            seen_unix: unix,
            fight,
            pos: [pos[0], pos[1], pos[2]],
            space,
            hunts,
            at: now,
        };
        if let Some(i) = prior {
            // a refreshed record keeps what it learned in earlier fights and adds this one's
            let mut f = self.survivors[i].fight.clone();
            f.merge(&s.fight);
            s.fight = f;
            self.survivors.remove(i);
        }
        // the survivor that is out hunting the party is not a new record: it lives or dies within its hunt
        self.ledger(s.encode());
        self.survivors.push(s);
        if self.survivors.len() > MAX_SURVIVORS {
            let old = self.survivors.remove(0);
            self.ledger(format!("gone {}", old.key));
        }
    }

    /// (r967) The base of a member of the hunt in the world now, by the id its game placed it under.
    pub fn base_of(&self, id: u32) -> Option<u32> {
        match &self.hunt.as_ref()?.phase {
            Phase::Active { netids, .. } => netids.iter().find(|n| n.0 == id).map(|n| n.1),
            Phase::Asked { .. } => None,
        }
    }

    /// A foe died (coop.rs's `killed`: its ref or NetId): a survivor's record ends with it, a hunt's member is accounted for.
    pub fn on_killed(&mut self, victim: u32) -> Vec<Out> {
        let mut o = Vec::new();
        if !self.enabled {
            return o;
        }
        if let Some(i) = self.survivors.iter().position(|s| s.id == victim) {
            let s = self.survivors.remove(i);
            self.ledger(format!("gone {}", s.key));
        }
        if let Some(h) = self.hunt.as_mut() {
            h.alive.retain(|&n| n != victim);
            if matches!(h.phase, Phase::Active { .. }) && h.alive.is_empty() {
                let id = h.id;
                self.hunt = None;
                o.push(out(To::All, "hunt_end", id.to_string()));
            }
        }
        o
    }

    fn on_placed(&mut self, sender: u16, payload: &str, now: f64, ctx: &Ctx, o: &mut Vec<Out>) {
        let t: Vec<&str> = payload.split_whitespace().collect();
        let (Some(h), Some(list)) = (self.hunt.as_mut(), t.get(1)) else { return };
        if sender != ctx.host || t[0].parse::<u32>().ok() != Some(h.id) || !matches!(h.phase, Phase::Asked { .. }) {
            return; // not the host, a stale hunt, or already placed (a repeat changes nothing: exactly once)
        }
        let mut netids: Vec<(u32, u32, bool)> = Vec::new();
        let mut left = h.asked.clone();
        for item in list.split(',') {
            let p: Vec<&str> = item.split(':').collect();
            if p.len() == 2 {
                if let (Some(n), Some(b)) = (hex(p[0]), hex(p[1])) {
                    // only what was asked: each asked base once (a host cannot add actors to a hunt)
                    let Some(at) = left.iter().position(|&x| x == b) else { continue };
                    left.remove(at);
                    let counter = h.members.iter().any(|m| m.base == b && m.counter.is_some());
                    netids.push((n, b, counter));
                }
            }
        }
        if netids.is_empty() {
            return;
        }
        h.alive = netids.iter().map(|x| x.0).collect();
        h.phase = Phase::Active { since: now, netids: netids.clone() };
        let (id, key) = (h.id, h.key.clone());
        self.denials = 0;
        self.last_hunt_day = Some(self.day);
        self.last_hunt_unix = Some(ctx.unix);
        self.stats.hunts += 1;
        if let Some(s) = self.survivors.iter_mut().find(|s| s.key == key) {
            s.hunts += 1;
        }
        let (seq, d, u) = (self.hunt_seq, self.day, ctx.unix);
        self.ledger(format!("hunt {d:.3} {u} {seq}"));
        o.push(out(To::All, "hunt_roster", Self::roster(id, &netids)));
    }

    fn roster(id: u32, netids: &[(u32, u32, bool)]) -> String {
        format!("{id} {}", netids.iter().map(|(n, b, c)| format!("{n:08X}:{b:08X}:{}", if *c { "c" } else { "o" })).collect::<Vec<_>>().join(","))
    }

    fn on_denied(&mut self, payload: &str, now: f64) {
        let t: Vec<&str> = payload.split_whitespace().collect();
        let Some(h) = self.hunt.as_ref() else { return };
        if t.first().and_then(|v| v.parse::<u32>().ok()) != Some(h.id) || !matches!(h.phase, Phase::Asked { .. }) {
            return;
        }
        self.hunt = None;
        self.stats.denied += 1;
        self.denials += 1;
        // a refusal costs no cap: the cap counts hunts that happened. Try again later, and less often after each refusal.
        self.backoff_until = now + 45.0 * self.denials as f64;
    }

    /// A game joined while a hunt lasts: it is told who the squad is (the spawns themselves replay through the spawn replication).
    pub fn on_join(&self, id: u16) -> Vec<Out> {
        match self.hunt.as_ref().map(|h| (&h.phase, h.id)) {
            Some((Phase::Active { netids, .. }, hid)) => vec![out(To::One(id), "hunt_roster", Self::roster(hid, netids))],
            _ => Vec::new(),
        }
    }

    pub fn on_leave(&mut self, id: u16) {
        self.chars.remove(&id);
        self.levels.remove(&id);
        self.areas.remove(&id);
        self.taps.remove(&id);
    }

    pub fn active_hunt(&self) -> Option<u32> {
        self.hunt.as_ref().map(|h| h.id)
    }

    /// The living members of the hunt under way (the survivor and its squad, by NetId), once the host placed them: they hunt the
    /// party (fights.rs `hunters`: no stand-down at the detection cutoff while a player is in their space).
    pub fn hunters(&self) -> Vec<u32> {
        match self.hunt.as_ref() {
            Some(h) if matches!(h.phase, Phase::Active { .. }) => h.alive.clone(),
            _ => Vec::new(),
        }
    }

    pub fn survivors(&self) -> &[Survivor] {
        &self.survivors
    }

    pub fn day(&self) -> f64 {
        self.day
    }

    // ---- the decision ----

    fn party_levels(&self, players: &[PlayerView]) -> Vec<u32> {
        players.iter().map(|p| self.levels.get(&p.id).copied().unwrap_or(1)).collect()
    }

    fn wild(&self, players: &[PlayerView], now: f64) -> bool {
        !players.is_empty() && players.iter().all(|p| self.areas.get(&p.id).is_some_and(|a| a.kind == "wild" && now - a.at <= AREA_FRESH))
    }

    fn heading(&self) -> Option<[f32; 2]> {
        let (t1, p1) = *self.trail.back()?;
        let (_, p0) = self.trail.iter().find(|(t, _)| t1 - t <= 20.0).copied()?;
        let d = [p1[0] - p0[0], p1[1] - p0[1]];
        let len = (d[0] * d[0] + d[1] * d[1]).sqrt();
        (len >= 600.0).then(|| [d[0] / len, d[1] / len])
    }

    /// Every ~100 ms.
    pub fn tick(&mut self, now: f64, ctx: &Ctx) -> Vec<Out> {
        let mut o = Vec::new();
        if !self.enabled {
            return o;
        }
        // forget what the party has not met again in FADE_DAYS in-game days
        let day = self.day;
        let before = self.survivors.len();
        let hunted = self.hunt.as_ref().map(|h| h.key.clone());
        let mut gone: Vec<String> = Vec::new();
        self.survivors.retain(|s| {
            let keep = day - s.seen_day < FADE_DAYS || hunted.as_deref() == Some(s.key.as_str());
            if !keep {
                gone.push(s.key.clone());
            }
            keep
        });
        for k in gone {
            self.ledger(format!("gone {k}"));
        }
        self.stats.forgotten += (before - self.survivors.len()) as u64;
        // the route: the party's centre, sampled once a second
        if !ctx.players.is_empty() && now - self.trail_at >= 1.0 {
            self.trail_at = now;
            let n = ctx.players.len() as f32;
            let c = ctx.players.iter().fold([0.0f32; 3], |a, p| [a[0] + p.pos[0] / n, a[1] + p.pos[1] / n, a[2] + p.pos[2] / n]);
            // a jump no walk makes in a second (a setpos, a load door, a fast travel, a join) is no route: the trail starts again there.
            // grudge-ambush (batch-1117-2144): the scene's setpos 16 800 west of the gate read as 'walking' and the hunt was asked 6 s before
            // the walk began, the squad placed while the bots had not set off
            if self.trail.back().is_some_and(|(_, q)| ((c[0] - q[0]).powi(2) + (c[1] - q[1]).powi(2)).sqrt() > TRAIL_JUMP) {
                self.trail.clear();
            }
            self.trail.push_back((now, c));
            while self.trail.front().is_some_and(|(t, _)| now - t > 30.0) {
                self.trail.pop_front();
            }
        }
        // a hunt under way
        if let Some(h) = self.hunt.as_ref() {
            let (end, id) = match &h.phase {
                Phase::Asked { since } => (now - since > ACK_WAIT, h.id),
                Phase::Active { since, .. } => (now - since > HUNT_TTL || ctx.players.is_empty(), h.id),
            };
            if end {
                let asked = matches!(h.phase, Phase::Asked { .. });
                self.hunt = None;
                if asked {
                    self.stats.denied += 1;
                    self.denials += 1;
                    self.backoff_until = now + 45.0 * self.denials as f64;
                } else {
                    o.push(out(To::All, "hunt_end", id.to_string()));
                }
            }
            return o;
        }
        self.director.allows(now, ctx.near_wipe);
        if !self.hunt_ready(now, ctx) {
            self.ripe_since = None;
            if now - self.diag_at >= 30.0 {
                self.diag_at = now;
                println!("grudges: no hunt: {}", self.why_idle(now, ctx));   // (the gym: a scene that never sees a hunt says which condition never held)
            }
            return o;
        }
        // ripen: the conditions must hold for a spell (20-60 s, by the hunt that would be), so a hunt does not snap on the instant they do
        let since = *self.ripe_since.get_or_insert(now);
        let next = self.hunt_seq + 1;
        if now - since < self.timing.ripen_base + (Rng::new(next as u64).below(self.timing.ripen_span)) as f64 {
            return o;
        }
        if let Some(m) = self.launch(now, ctx) {
            o.push(m);
        } else if now - self.diag_at >= 30.0 {
            self.diag_at = now;
            println!("grudges: ready (ripe for {:.0} s) but no ambush point was found ahead of the party (the placer returned none: no navmesh there, or no ground clear of sight)", now - since);
        }
        o
    }

    /// The conditions of section 12 C and the safety rules, checked together. Public so the tests (and the gym's trigger) can ask.
    pub fn hunt_ready(&self, now: f64, ctx: &Ctx) -> bool {
        if !self.enabled || self.hunt.is_some() || now < self.backoff_until || ctx.players.is_empty() || ctx.story_busy || !ctx.players.iter().any(|p| p.id == ctx.host) {
            return false;
        }
        if !self.director.allows(now, ctx.near_wipe) || ctx.near_wipe {
            return false;
        }
        // the caps: once per 2 in-game days and once per real hour
        if self.last_hunt_day.is_some_and(|d| self.day - d < HUNT_EVERY_DAYS) || self.last_hunt_unix.is_some_and(|u| ctx.unix.saturating_sub(u) < HUNT_EVERY_SECS) {
            return false;
        }
        // not in a fight, not in a town, an interior or a scene; every game says so, freshly
        if now - self.fight_last < 60.0 || !self.wild(ctx.players, now) {
            return false;
        }
        self.candidate(ctx).is_some() && self.heading().is_some()
    }

    /// Why `hunt_ready` is false, in words, first condition that fails (the same order). For the log every 30 s and the gym's reading of a scene.
    pub fn why_idle(&self, now: f64, ctx: &Ctx) -> String {
        if !self.enabled {
            return "grudges are off".to_string();
        }
        if self.hunt.is_some() {
            return "a hunt is under way".to_string();
        }
        if now < self.backoff_until {
            return format!("backing off after a denied hunt ({:.0} s left)", self.backoff_until - now);
        }
        if ctx.players.is_empty() {
            return "no players".to_string();
        }
        if ctx.story_busy {
            return "a quest stage moved within the last 90 s".to_string();
        }
        if !ctx.players.iter().any(|p| p.id == ctx.host) {
            return format!("the world host (#{}) is not among the players {:?}", ctx.host, ctx.players.iter().map(|p| p.id).collect::<Vec<_>>());
        }
        if ctx.near_wipe || !self.director.allows(now, ctx.near_wipe) {
            return "the director holds the hunt back (the party is near a wipe, or it has had enough)".to_string();
        }
        if let Some(d) = self.last_hunt_day.filter(|d| self.day - d < HUNT_EVERY_DAYS) {
            return format!("a hunt ran on day {d:.2}; one per {HUNT_EVERY_DAYS} days (now day {:.2})", self.day);
        }
        if self.last_hunt_unix.is_some_and(|u| ctx.unix.saturating_sub(u) < HUNT_EVERY_SECS) {
            return "a hunt ran within the last real hour".to_string();
        }
        if now - self.fight_last < 60.0 {
            return format!("a fight {:.0} s ago", now - self.fight_last);
        }
        if !self.wild(ctx.players, now) {
            let seen: Vec<String> = ctx.players.iter().map(|p| match self.areas.get(&p.id) {
                Some(a) => format!("#{} {} {:.0} s ago", p.id, a.kind, now - a.at),
                None => format!("#{} no area told", p.id),
            }).collect();
            return format!("not every game says its ground is wild (and fresh within {AREA_FRESH} s): {}", seen.join(", "));
        }
        if self.candidate(ctx).is_none() {
            let s: Vec<String> = self.survivors.iter().map(|s| format!(
                "{} away {} s (need {}), {:.2} days (need {MIN_AWAY_DAYS}), space {:#x} vs the players' {:?}",
                s.key, ctx.unix.saturating_sub(s.seen_unix), self.timing.min_away_secs, self.day - s.seen_day, s.space, ctx.players.iter().map(|p| p.space).collect::<Vec<_>>())).collect();
            return format!("no survivor is ready: {}", if s.is_empty() { "none remembered".to_string() } else { s.join("; ") });
        }
        if self.heading().is_none() {
            return "the party's route is not clear yet (under 600 units in the last 20 s: standing or turning)".to_string();
        }
        match self.ripe_since {
            Some(t) => format!("ready; ripening for {:.0} s", now - t),
            None => "ready".to_string(),
        }
    }

    fn candidate(&self, ctx: &Ctx) -> Option<&Survivor> {
        // gone long enough to be "later"; the first of those (oldest) comes back first
        self.survivors
            .iter()
            .filter(|s| {
                ctx.unix.saturating_sub(s.seen_unix) >= self.timing.min_away_secs
                    && self.day - s.seen_day >= MIN_AWAY_DAYS
                    && s.space != 0
                    && ctx.players.iter().all(|p| p.space == s.space)
            })
            .min_by(|a, b| a.seen_unix.cmp(&b.seen_unix))
    }

    fn launch(&mut self, now: f64, ctx: &Ctx) -> Option<Out> {
        let s = self.candidate(ctx)?.clone();
        let heading = self.heading()?;
        let id = self.hunt_seq + 1;
        let positions: Vec<[f32; 3]> = ctx.players.iter().map(|p| p.pos).collect();
        let n = ctx.players.len() as f32;
        let centre = positions.iter().fold([0.0f32; 3], |a, p| [a[0] + p[0] / n, a[1] + p[1] / n, a[2] + p[2] / n]);
        let space = ctx.players[0].space;
        let ambush = ctx.placer.ambush(&PlaceCtx { space, centre, heading, players: &positions, seed: id as u64 })?;
        let band = level_band(&self.party_levels(ctx.players));
        let party = ctx.players.len();
        let weak = self.party_profile(ctx.players).weaknesses();
        let squad = if self.squads {
            pick_squad(&self.cat, &s.family, band, self.squad_size(party), &weak, self.director.budget(party, band), id as u64)
        } else {
            Squad::default()
        };
        let counters = counters_for(&self.cat, &s.fight, s.level);
        self.hunt_seq = id;
        self.stats.squad_members += squad.members.len() as u64;
        self.stats.counters += (squad.counters() + counters.len()) as u64;
        let cs = if counters.is_empty() { "-".to_string() } else { counters.iter().map(Counter::wire).collect::<Vec<_>>().join(",") };
        let ms = squad
            .members
            .iter()
            .map(|m| format!("{:08X}:{}:{}", m.base, if m.counter.is_some() { "c" } else { "o" }, m.tag))
            .collect::<Vec<_>>()
            .join(" ");
        let payload = format!(
            "{id} {:08X} {:.0} {:.0} {:.0} {:.3} {band} S {:08X} {:08X} {} {} C {cs} M {}",
            space,
            ambush.pos[0],
            ambush.pos[1],
            ambush.pos[2],
            ambush.yaw,
            s.base,
            if s.placed { s.id } else { 0 },
            s.fled as u8,
            s.cautious,
            if ms.is_empty() { "-".to_string() } else { ms }
        );
        let asked: Vec<u32> = std::iter::once(s.base).chain(squad.members.iter().map(|m| m.base)).collect();
        self.hunt = Some(Hunt { id, key: s.key, phase: Phase::Asked { since: now }, members: squad.members, asked, alive: Vec::new() });
        self.ripe_since = None;
        Some(out(To::One(ctx.host), "hunt", payload))
    }

    pub fn summary(&self) -> String {
        format!(
            "grudges: {} profiles, {} survivors remembered, {} hunts ({} squad members, {} counters), {} denied, {} forgotten, {} tac lines, {} refused",
            self.profiles.len(),
            self.survivors.len(),
            self.stats.hunts,
            self.stats.squad_members,
            self.stats.counters,
            self.stats.denied,
            self.stats.forgotten,
            self.stats.tac,
            self.stats.refused
        )
    }
}

#[cfg(test)]
mod tests;
