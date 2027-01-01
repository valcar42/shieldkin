//! A scene's attack package (the UseWeapon templates) landing its blow on a target the story left at one hit: the target dies by the
//! server's decision.
//!
//! mq-run round 96 (leg 11 `mqrun-11-mq206`; found in round 91's replay, server-rs/tests/mq206_vision.rs): MQ206BattleScene 00044241
//! phase 45 ("Kill move on Gormlaith") ends on GetStageDone MQ206 85 (scenes.txt `SPE 00044241 45 ... 3b00 ... 93610300 5500`), which
//! MQ206GormlaithScript.OnDying sets (state waitingforalduin). Stage 82's fragment (QF_MQ206_00036193 Fragment_66) makes her mortal:
//! `GetActorBase().SetEssential(false)` and `SetActorValue("health", 1)`. In phase 45 the scene runs, on Ancient Alduin (alias 57),
//! MQ206AlduinAttackGormlaithKill 000FF529: template UseWeaponCreature 0004F750, its "Target to Attack" (input 03) `tgt=4,3A` = alias
//! 58 Gormlaith, "Always Hit?" (04) true, "Do No Damage?" (08) false (packages.txt `I 000FF529 ..`, the template's `D 0004F750 ..`
//! names). The engine's attack cannot miss and does damage, she is at 1 health and mortal: the first blow kills her (the engine plays
//! the dragon's kill move on an NPC for it, idles.txt KillMoveDragonToNPC). The vision's Alduin is a server scene actor and every
//! game's copy of both is the server's puppet, so no engine lands the blow and no game ever reports the death.
//!
//! The rule (the engine's package data, with a stated stand-in for the timing): while a running scene's package action is an attack
//! package (a UseWeapon template) whose Always Hit is on and Do No Damage off, its target dies once the action has run `BLOW_S` and the
//! target is one blow from death (Story::one_blow_kills: alive, mortal, a script left its health at `LETHAL_HEALTH` or less). The
//! attack goes on while the action runs (Never End), so a target the story makes mortal later dies at the next tick after that. The
//! death is the server's: fights.rs `kill` where the server fights it, else the `death` fact (every game's DeathRelay kills its copy,
//! OnDying / OnDeath run once on the server, main.rs `send_fights`), the same path as killmoves.rs. A death the ledger has first is the
//! same death, once. Switch: `--no-scene-blows` (replay: SK_LEG_NO_SCENE_BLOWS=1).
//!
//! mq-run round 225 (leg 00 `mqrun-00-mq101`, batch-1202-1033: MQ101Scene4 000CD68E sat 10 min in phase 11 "Wait for Lokir to die",
//! GetDead alias 14): the archers' MQ101ArcherFireLokirPackage 000F7B57 is no UseWeapon template's package but its own procedure tree
//! (`T 000F7B57 1 0 Procedure UseWeapon`, its inputs named on itself: Target `tgt=4,E` = alias 14 Lokir, AlwaysHit, DoNoDamage off,
//! RepeatFire on). Lokir is the scene's server puppet on every screen (round 113), so the games' arrows are visual only and nobody killed
//! him. Read now too: a package with its own UseWeapon procedure. A Repeat Fire attack keeps shooting, so a mortal target (not essential,
//! protected or invulnerable) dies at any health, `REPEAT_S` after the first blow (a stand-in: Lokir, 25 health, takes about two of the
//! engine's arrows). And the action's span, not the host brain's package completion, is what runs it (story.rs `scene_attack_rows`:
//! the brain called the archers' package done 2 s in). Switch: SK_SCENE_BLOW_SPAN=0.
//!
//! mq-run round 227: the repeat-fire kill is the sim's archery, not a fixed delay. Each archer's shots are its bow's (sk-sim
//! loadout.rs `load`: the attacker's record at the party's level, its bow and best arrow, its Marksman): one lands every
//! `full_draw_secs(bow speed)` (+0x3CE8A0's curve to full power) + `RELOAD_S`, the first `LEAD_S` + a full draw after the action
//! starts, each for `npc_arrow_damage` (arrow_land's formula: (bow + arrow) x DAMAGE_WEAPON_MULT x skill mult x power 1, armour,
//! difficulty 1 between NPCs). The target (its record's health, or the health a script set) dies when the shots of every archer on it
//! add up to its health: the time is computed, the same on every run. Not decompiled (stand-ins, docs/re/COMBAT.md "UseWeapon
//! procedure", open): `LEAD_S` (the procedure's start to its first draw: the weapon's draw), `RELOAD_S` (a release to the next draw),
//! the release at full draw, and the arrow's flight (no live positions for scene puppets: not counted). An attacker with no bow in
//! its loadout (or no loadout data) keeps round 225's `BLOW_S + REPEAT_S`.

use std::collections::{BTreeMap, BTreeSet};

/// From the attack action's start to its first landed blow: a stand-in (the engine's approach and swing, not decompiled). MQ206's
/// phase 45 has no timer of its own; the engine's dragon closes and bites within a few seconds.
pub const BLOW_S: f64 = 3.0;

/// A target at this health or less dies by one landed blow (no damage model: the server only lands the blow that cannot fail).
pub const LETHAL_HEALTH: f32 = 1.0;

/// (round 225) A Repeat Fire attack's further shots before a mortal target at any health dies: a stand-in (the engine's reload and flight).
pub const REPEAT_S: f64 = 3.0;

/// (round 227) The UseWeapon procedure's start to its first draw (the weapon's draw): a stand-in, not decompiled.
pub const LEAD_S: f64 = 1.0;

/// (round 227) A repeat-firing UseWeapon's release to its next draw (the bow's release and nock): a stand-in, not decompiled.
pub const RELOAD_S: f64 = 1.0;

/// (round 227) An archer's shots at one target: each lands `damage`, the first at the action's start + `first`, then one per `every`.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Shots {
    pub damage: f32,
    pub first: f64,
    pub every: f64,
}

impl Shots {
    /// The shots of an archer `attacker` (its record's loadout) at `target`, `dist` units away when known (the arrow's flight at full
    /// power, PROJ speed x arrow_speed_mult(1)): None when its loadout has no bow.
    pub fn of(cat: &sk_sim::combat::loadout::Catalog, attacker: (u32, u32), target: (u32, u32), level: u32, dist: Option<f32>) -> Option<(Shots, f32)> {
        use sk_sim::combat::{self as c, loadout};
        let a = loadout::load(cat, attacker.1, level, attacker.0 as u64)?;
        if a.weapon.class != c::Class::Bow {
            return None;
        }
        let t = loadout::load(cat, target.1, level, target.0 as u64)?;
        let draw = c::full_draw_secs(a.weapon.speed) as f64;
        let flight = dist.map_or(0.0, |d| (d / (a.ammo_speed * c::arrow_speed_mult(1.0)).max(1.0)) as f64);
        let damage = c::npc_arrow_damage(&a, &t, 1.0);
        (0.0 < damage).then_some((Shots { damage, first: LEAD_S + draw + flight, every: draw + RELOAD_S }, t.health))
    }

    /// How many have landed by `now` for an action started at `start`.
    pub fn landed(&self, start: f64, now: f64) -> u32 {
        let t = now - start - self.first;
        if t < 0.0 {
            0
        } else {
            (t / self.every).floor() as u32 + 1
        }
    }
}

/// (round 227) When the shots of these archers (their action's start, their shots) take `health` off: the k-th landing that does.
pub fn death_at(archers: &[(f64, Shots)], health: f32) -> Option<f64> {
    let mut lands: Vec<(f64, f32)> = Vec::new();
    for (start, s) in archers {
        let n = (health / s.damage).ceil().max(1.0) as u32;
        lands.extend((0..n).map(|k| (start + s.first + k as f64 * s.every, s.damage)));
    }
    lands.sort_by(|a, b| a.0.total_cmp(&b.0));
    let mut left = health;
    for (t, d) in lands {
        left -= d;
        if left <= 0.0 {
            return Some(t);
        }
    }
    None
}

/// (round 227) The loadout catalog the archers' shots read (simhost.rs `loadout_catalog`, loaded once).
pub fn loadout() -> Option<&'static sk_sim::combat::loadout::Catalog<'static>> {
    static CAT: std::sync::OnceLock<Option<&'static sk_sim::combat::loadout::Catalog<'static>>> = std::sync::OnceLock::new();
    *CAT.get_or_init(crate::simhost::loadout_catalog)
}

/// An attack package's target: a specific reference, or an alias of the scene's quest.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Target {
    Ref(u32),
    Alias(i32),
}

/// What an attack package (template UseWeapon / UseWeaponCreature) says: its target, and whether its blows always land with damage.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Attack {
    pub target: Target,
    pub always_hit: bool,
    pub no_damage: bool,
    /// (round 225) Repeat Fire: it keeps shooting while the action runs
    pub repeat: bool,
}

impl Attack {
    /// Does every blow land and hurt (Always Hit on, Do No Damage off)?
    pub fn lands(&self) -> bool {
        self.always_hit && !self.no_damage
    }
}

fn hex(s: &str) -> Option<u32> {
    u32::from_str_radix(s, 16).ok()
}

/// The attack package `pkg` in packages.txt: None when it is no UseWeapon template's package or names no target.
pub fn attack_of(packages_text: &str, pkg: u32) -> Option<Attack> {
    let mut template = 0u32;
    let mut own_use_weapon = false;
    let mut edids: BTreeMap<u32, String> = BTreeMap::new();
    let mut inputs: Vec<(u8, String, String)> = Vec::new();
    let mut names: BTreeMap<(u32, u8), String> = BTreeMap::new();
    for line in packages_text.lines() {
        let t: Vec<&str> = line.split_whitespace().collect();
        match t.first() {
            Some(&"P") if t.len() >= 3 => {
                let Some(f) = hex(t[1]) else { continue };
                edids.insert(f, t[2].to_string());
                if f == pkg {
                    template = t.iter().find_map(|x| x.strip_prefix("template=")).and_then(hex).unwrap_or(0);
                }
            }
            Some(&"I") if t.len() >= 5 && hex(t[1]) == Some(pkg) => {
                if let Ok(id) = u8::from_str_radix(t[2], 16) {
                    inputs.push((id, t[3].to_string(), t[4..].join(" ")));
                }
            }
            Some(&"T") if t.len() >= 6 && hex(t[1]) == Some(pkg) && t[4] == "Procedure" && t[5].eq_ignore_ascii_case("UseWeapon") => {
                own_use_weapon = true;
            }
            Some(&"D") if t.len() >= 4 => {
                if let (Some(tpl), Ok(id)) = (hex(t[1]), u8::from_str_radix(t[2], 16)) {
                    names.insert((tpl, id), t[3..].join(" "));
                }
            }
            _ => {}
        }
    }
    attack_from(template, own_use_weapon, &edids, &inputs, &names, pkg)
}

/// `attack_of`'s decision from the lines it read (r807: `AttackIndex::attack` reads the same from its one scan).
fn attack_from(template: u32, own_use_weapon: bool, edids: &BTreeMap<u32, String>, inputs: &[(u8, String, String)], names: &BTreeMap<(u32, u8), String>, pkg: u32) -> Option<Attack> {
    let by_template = template != 0 && edids.get(&template).is_some_and(|e| e.to_ascii_lowercase().starts_with("useweapon"));
    // (round 225) a package whose own procedure tree is a UseWeapon: its inputs are named on itself (`D <pkg> ..`)
    let own = !by_template && own_use_weapon;
    if !by_template && !own {
        return None;
    }
    let namer = if by_template { template } else { pkg };
    let named = |want: &[&str]| inputs.iter().find(|(id, _, _)| names.get(&(namer, *id)).is_some_and(|n| want.iter().any(|w| n.eq_ignore_ascii_case(w))));
    let flag = |want: &[&str]| named(want).is_some_and(|(_, _, v)| v == "b1");
    let (_, kind, val) = named(&["Target to Attack", "Target"])?;
    if kind != "SingleRef" {
        return None;
    }
    let v: Vec<&str> = val.trim_start_matches("tgt=").split(',').collect();
    let target = match (v.first().copied(), v.get(1).and_then(|x| hex(x))) {
        (Some("0"), Some(r)) if r != 0 => Target::Ref(r),
        (Some("4"), Some(a)) => Target::Alias(a as i32),
        _ => return None,
    };
    Some(Attack {
        target,
        always_hit: flag(&["Always Hit?", "AlwaysHit"]),
        no_damage: flag(&["Do No Damage?", "DoNoDamage"]),
        repeat: flag(&["Repeat Fire?", "RepeatFire"]),
    })
}

/// (r807, 12-17) `SK_BLOWS_ONE_SCAN=1`: a package's attack (`attack_of`) is read from one scan of packages.txt (`AttackIndex`), not a scan
/// of the whole export for each new scene attack package: Helgen's yard at MQ101 160 armed its scene attacks in one pass and the server's
/// first forced-greet pass (whose tail runs the blows) took 0.84 s of its 0.96 s in them on the PC's sim lane. Off (=0): a scan a
/// package, as before. The index holds exactly the lines `attack_of` reads, so every attack is the same.
/// On by default since 12-17 (batch 449; =0 off): its in-game proof, dev/r807 with the S2 switches (batch-1217-1401/0ca239e3): helgen-release-after-load, host-puppet-helgen-release, nav-helgen-keep, stall-mq101-368-soldiers and stall-mq101-485-activate 5/5 PASS with it on, the servers' stalls 7 + 3 (longest 972 ms).
pub fn one_scan_on() -> bool {
    match ONE_SCAN.load(std::sync::atomic::Ordering::Relaxed) {
        1 => false,
        2 => true,
        _ => std::env::var("SK_BLOWS_ONE_SCAN").map_or(true, |v| v != "0"), // (on by default since batch 449, =0 off: the doc line above)
    }
}
static ONE_SCAN: std::sync::atomic::AtomicU8 = std::sync::atomic::AtomicU8::new(0);
/// (r807) Tests: `SK_BLOWS_ONE_SCAN` for this process (None: the environment's).
pub fn set_one_scan(v: Option<bool>) {
    ONE_SCAN.store(match v { None => 0, Some(false) => 1, Some(true) => 2 }, std::sync::atomic::Ordering::Relaxed);
}

/// (r807) The lines of packages.txt `attack_of` reads, from one scan, for every package at once: each `P` line's editor id and
/// `template=` (the last line a form has), each `I` line's input by package (in the text's order), the packages whose own tree has a
/// `Procedure UseWeapon` (`T` lines), each `D` line's input name (the last). `attack(pkg)` is `attack_of(text, pkg)`.
#[derive(Default, Debug)]
pub struct AttackIndex {
    edids: BTreeMap<u32, String>,
    templates: BTreeMap<u32, u32>,
    inputs: BTreeMap<u32, Vec<(u8, String, String)>>,
    own_use_weapon: BTreeSet<u32>,
    names: BTreeMap<(u32, u8), String>,
}

impl AttackIndex {
    pub fn build(packages_text: &str) -> AttackIndex {
        let mut x = AttackIndex::default();
        for line in packages_text.lines() {
            let t: Vec<&str> = line.split_whitespace().collect();
            match t.first() {
                Some(&"P") if t.len() >= 3 => {
                    let Some(f) = hex(t[1]) else { continue };
                    x.edids.insert(f, t[2].to_string());
                    x.templates.insert(f, t.iter().find_map(|w| w.strip_prefix("template=")).and_then(hex).unwrap_or(0));
                }
                Some(&"I") if t.len() >= 5 => {
                    if let (Some(f), Ok(id)) = (hex(t[1]), u8::from_str_radix(t[2], 16)) {
                        x.inputs.entry(f).or_default().push((id, t[3].to_string(), t[4..].join(" ")));
                    }
                }
                Some(&"T") if t.len() >= 6 && t[4] == "Procedure" && t[5].eq_ignore_ascii_case("UseWeapon") => {
                    if let Some(f) = hex(t[1]) {
                        x.own_use_weapon.insert(f);
                    }
                }
                Some(&"D") if t.len() >= 4 => {
                    if let (Some(tpl), Ok(id)) = (hex(t[1]), u8::from_str_radix(t[2], 16)) {
                        x.names.insert((tpl, id), t[3..].join(" "));
                    }
                }
                _ => {}
            }
        }
        x
    }

    /// `attack_of(text, pkg)` from the index.
    pub fn attack(&self, pkg: u32) -> Option<Attack> {
        let template = self.templates.get(&pkg).copied().unwrap_or(0);
        let none = Vec::new();
        let inputs = self.inputs.get(&pkg).unwrap_or(&none);
        attack_from(template, self.own_use_weapon.contains(&pkg), &self.edids, inputs, &self.names, pkg)
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Blow {
    pub attacker: u32,
    pub target: u32,
    pub package: u32,
    pub due: f64,
    /// (round 225) a Repeat Fire attack: it kills a mortal target at any health (`kills`' second argument)
    pub repeat: bool,
    /// (round 227) a repeat-firing archer's shots (None: round 225's delay) and its target's health, from its action's `start`
    pub shots: Option<(Shots, f32)>,
    pub start: f64,
}

/// The landing attacks the running scenes have now, and the deaths they owe.
#[derive(Default)]
pub struct Blows {
    attacks: BTreeMap<u32, Option<Attack>>, // package -> what it is (parsed once)
    index: Option<((usize, usize), AttackIndex)>, // (r807, SK_BLOWS_ONE_SCAN) the text's (address, length) and its one scan
    running: BTreeMap<(u32, u32), Blow>,    // (attacker, package) -> its blow
    done: BTreeSet<u32>,                    // targets killed by a blow (once)
}

impl Blows {
    /// The running scene package rows (quest, actor, package) at `now`: each landing attack's blow is armed from its first sight; an
    /// action that ended takes its blow with it. `fill`: a quest alias's reference. -> the blows armed now (for the log).
    /// `aim(attacker, target)`: (round 227) a repeat-firing attacker's shots and the target's health (`Shots::of`), None: no archery.
    /// (r933) The attacks' index of `packages_text`, built before the first look needs it (the same text must be given to `look`).
    pub fn prepare(&mut self, packages_text: &str) {
        if one_scan_on() {
            self.index = Some(((packages_text.as_ptr() as usize, packages_text.len()), AttackIndex::build(packages_text)));
        }
    }

    pub fn look(&mut self, packages_text: &str, rows: &[(u32, u32, u32)], fill: impl Fn(u32, i32) -> u32, aim: impl Fn(u32, u32) -> Option<(Shots, f32)>, now: f64) -> Vec<Blow> {
        let mut seen = BTreeSet::new();
        let mut armed = Vec::new();
        for &(quest, actor, pkg) in rows {
            let a = match self.attacks.get(&pkg) {
                Some(a) => *a,
                None => {
                    let a = if one_scan_on() {
                        let key = (packages_text.as_ptr() as usize, packages_text.len());
                        if self.index.as_ref().is_none_or(|i| i.0 != key) {
                            self.index = Some((key, AttackIndex::build(packages_text)));
                        }
                        self.index.as_ref().unwrap().1.attack(pkg)
                    } else {
                        attack_of(packages_text, pkg)
                    };
                    self.attacks.insert(pkg, a);
                    a
                }
            };
            let Some(a) = a.filter(|a| a.lands()) else { continue };
            let target = match a.target {
                Target::Ref(r) => r,
                Target::Alias(al) => fill(quest, al),
            };
            if target == 0 || target == actor {
                continue;
            }
            seen.insert((actor, pkg));
            if !self.running.contains_key(&(actor, pkg)) {
                let repeat = a.repeat;
                let shots = if repeat { aim(actor, target) } else { None };
                let due = match shots {
                    Some((s, _)) => now + s.first,
                    None => now + BLOW_S + if repeat { REPEAT_S } else { 0.0 },
                };
                let b = Blow { attacker: actor, target, package: pkg, due, repeat, shots, start: now };
                self.running.insert((actor, pkg), b);
                armed.push(b);
            }
        }
        self.running.retain(|k, _| seen.contains(k));
        armed
    }

    /// The blows that land now: the action has run `BLOW_S` and its target is one blow from death (`kills`), each target once.
    /// `kills(target, repeat)`: a one-blow kill, or (repeat) a repeat-firing attack's kill of a mortal target.
    /// (round 227) A target an archer shoots (`Blow::shots`) dies when every running archer's shots on it add up to its health
    /// (`health(target)`: a script's, else its record's from `Shots::of`).
    pub fn due(&mut self, now: f64, kills: impl Fn(u32, bool) -> bool, health: impl Fn(u32) -> Option<f32>) -> Vec<Blow> {
        let mut out = Vec::new();
        for b in self.running.values() {
            let landed = match b.shots {
                Some((_, rec)) => self.death_of(b.target, health(b.target).unwrap_or(rec)).is_some_and(|t| t <= now),
                None => b.due <= now,
            };
            if landed && !self.done.contains(&b.target) && !out.iter().any(|o: &Blow| o.target == b.target) && kills(b.target, b.repeat) {
                out.push(*b);
            }
        }
        for b in &out {
            self.done.insert(b.target);
        }
        out
    }

    /// (round 227) When the running archers' shots on `target` take `health` off (`death_at`).
    pub fn death_of(&self, target: u32, health: f32) -> Option<f64> {
        let archers: Vec<(f64, Shots)> = self.running.values().filter(|b| b.target == target).filter_map(|b| b.shots.map(|(s, _)| (b.start, s))).collect();
        death_at(&archers, health)
    }

    pub fn running(&self) -> usize {
        self.running.len()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const MQ206: u32 = 0x0003_6193;
    const ALDUIN: u32 = 0x0004_4447;
    const GORMLAITH: u32 = 0x0004_4446;
    const KILL_PKG: u32 = 0x000F_F529;
    const GORMLAITH_PKG: u32 = 0x0010_D4BB;

    // (packages.txt's lines for the two phase-45 packages and their templates, as exported)
    const TEXT: &str = "\
P 0004F750 UseWeaponCreature type=19 flags=0 template=00000000
D 0004F750 03 Target to Attack
D 0004F750 04 Always Hit?
D 0004F750 08 Do No Damage?
P 0001C338 UseWeapon type=19 flags=800000 template=00000000
D 0001C338 04 Target to Attack
D 0001C338 05 Always Hit?
D 0001C338 06 Do No Damage?
P 000FF529 MQ206AlduinAttackGormlaithKill type=18 flags=100000 template=0004F750
I 000FF529 01 Location loc=0,430A3,500
I 000FF529 03 SingleRef tgt=4,3A,0
I 000FF529 04 Bool b1
I 000FF529 08 Bool b0
P 0010D4BB MQ206GormlaithAttackAlduin type=18 flags=902000 template=0001C338
I 0010D4BB 04 SingleRef tgt=4,39,0
I 0010D4BB 05 Bool b0
I 0010D4BB 06 Bool b0
P 00016FAA Travel type=19 flags=0 template=00000000
P 00099999 SomeWalk type=18 flags=0 template=00016FAA
I 00099999 00 SingleRef tgt=4,3A,0
";

    fn fill(q: u32, a: i32) -> u32 {
        match (q, a) {
            (MQ206, 57) => ALDUIN,
            (MQ206, 58) => GORMLAITH,
            _ => 0,
        }
    }

    #[test]
    fn the_packages_read_as_the_engine_has_them() {
        assert_eq!(attack_of(TEXT, KILL_PKG), Some(Attack { target: Target::Alias(58), always_hit: true, no_damage: false, repeat: false }));
        assert!(attack_of(TEXT, KILL_PKG).unwrap().lands());
        let g = attack_of(TEXT, GORMLAITH_PKG).unwrap();
        assert_eq!(g.target, Target::Alias(57));
        assert!(!g.lands(), "Gormlaith's attack on Alduin can miss: no blow of ours");
        assert_eq!(attack_of(TEXT, 0x99999), None, "a walk is no attack");
        // (r807) the one scan's index reads every form of the text as attack_of does
        for text in [TEXT, ARCHERS] {
            let idx = AttackIndex::build(text);
            let forms: BTreeSet<u32> = text.lines().filter_map(|l| l.split_whitespace().nth(1).and_then(hex)).chain([0x12345, 0x99999]).collect();
            for f in forms {
                assert_eq!(idx.attack(f), attack_of(text, f), "{f:08X}");
            }
        }
        assert_eq!(attack_of(TEXT, 0x12345), None);
    }

    #[test]
    fn mq206_alduins_blow_kills_gormlaith_once_she_is_one_hit_from_death() {
        let mut b = Blows::default();
        let rows = [(MQ206, ALDUIN, KILL_PKG), (MQ206, GORMLAITH, GORMLAITH_PKG)];
        let armed = b.look(TEXT, &rows, fill, |_, _| None, 100.0);
        assert_eq!(armed, vec![Blow { attacker: ALDUIN, target: GORMLAITH, package: KILL_PKG, due: 100.0 + BLOW_S, repeat: false, shots: None, start: 100.0 }]);
        assert!(b.due(100.0 + BLOW_S - 0.1, |_, _| true, |_| None).is_empty(), "not before the blow");
        assert!(b.due(100.0 + BLOW_S, |_, _| false, |_| None).is_empty(), "still essential / at full health: the blow does not kill");
        b.look(TEXT, &rows, fill, |_, _| None, 110.0);
        let d = b.due(110.0, |r, _| r == GORMLAITH, |_| None);
        assert_eq!(d.len(), 1, "made mortal later: the next blow kills");
        assert_eq!(d[0].target, GORMLAITH);
        assert!(b.due(120.0, |_, _| true, |_| None).is_empty(), "once");
    }

    #[test]
    fn an_action_that_ended_lands_nothing() {
        let mut b = Blows::default();
        b.look(TEXT, &[(MQ206, ALDUIN, KILL_PKG)], fill, |_, _| None, 0.0);
        assert_eq!(b.running(), 1);
        b.look(TEXT, &[], fill, |_, _| None, 1.0);
        assert_eq!(b.running(), 0);
        assert!(b.due(10.0, |_, _| true, |_| None).is_empty());
        // (an unfilled target alias, or the attacker itself, arms nothing)
        assert!(b.look(TEXT, &[(0x1, ALDUIN, KILL_PKG)], fill, |_, _| None, 0.0).is_empty());
    }

    // (round 225) MQ101Scene4 phase 11: the archers' own UseWeapon package on Lokir (packages.txt's lines as exported)
    const MQ101: u32 = 0x0003_372B;
    const LOKIR: u32 = 0x0006_54FB;
    const ARCHER: u32 = 0x000A_0001;
    const FIRE: u32 = 0x000F_7B57;
    const ARCHERS: &str = "\
P 000F7B57 MQ101ArcherFireLokirPackage type=18 flags=0 template=00000000 sched=-1,-1,0,-1,-1,0 loc=2,0,0 target=2,14,0 target2=4,E,0 iflags=FEFF
I 000F7B57 05 Location loc=2,0,0
I 000F7B57 06 TargetSelector tgt=2,14,0
I 000F7B57 07 SingleRef tgt=4,E,0
I 000F7B57 08 Bool b1
I 000F7B57 09 Bool b1
I 000F7B57 0C Bool b0
D 000F7B57 06 Weapon
D 000F7B57 07 Target
D 000F7B57 08 AlwaysHit
D 000F7B57 09 RepeatFire
D 000F7B57 0C DoNoDamage
T 000F7B57 0 -1 Sequence 1 0
T 000F7B57 1 0 Procedure UseWeapon 0 p=05,06,07,08,09,0A,0B,0C,0D,0E,0F,10,11,12,14,FF,FF,FF,FF
P 000F7B59 MQ101LokirtoMarker2Package type=18 flags=8302008 template=0001722F
I 000F7B59 00 SingleRef tgt=0,F7B58,0
";

    #[test]
    fn mq101_the_archers_own_use_weapon_kills_lokir_at_any_health() {
        let a = attack_of(ARCHERS, FIRE).expect("its own UseWeapon procedure");
        assert_eq!(a, Attack { target: Target::Alias(14), always_hit: true, no_damage: false, repeat: true });
        assert_eq!(attack_of(ARCHERS, 0xF7B59), None, "Lokir's own run is no attack");
        let fill = |q: u32, al: i32| if (q, al) == (MQ101, 14) { LOKIR } else { 0 };
        let mut b = Blows::default();
        let rows = [(MQ101, ARCHER, FIRE), (MQ101, ARCHER + 1, FIRE)];
        assert_eq!(b.look(ARCHERS, &rows, fill, |_, _| None, 300.0).len(), 2);
        // a one-blow rule alone (Lokir at 25 health) never kills; the repeat rule does, after BLOW_S + REPEAT_S, once
        assert!(b.due(300.0 + BLOW_S + REPEAT_S - 0.1, |_, r| r, |_| None).is_empty());
        assert!(b.due(400.0, |_, r| !r, |_| None).is_empty(), "no one-blow kill at full health");
        let d = b.due(300.0 + BLOW_S + REPEAT_S, |_, r| r, |_| None);
        assert_eq!(d.len(), 1, "two archers, one death");
        assert_eq!(d[0].target, LOKIR);
        assert!(b.due(500.0, |_, _| true, |_| None).is_empty(), "once");
    }

    // (round 227) the archers' shots: a target dies when every archer's shots on it add up to its health, at a computed time
    #[test]
    fn mq101_the_archers_shots_kill_lokir_when_they_add_up_to_his_health() {
        let fill = |q: u32, al: i32| if (q, al) == (MQ101, 14) { LOKIR } else { 0 };
        let s = Shots { damage: 10.0, first: 2.5, every: 2.5 };
        let aim = |a: u32, _t: u32| if a == ARCHER || a == ARCHER + 1 { Some((s, 25.0)) } else { None };
        let mut b = Blows::default();
        b.look(ARCHERS, &[(MQ101, ARCHER, FIRE)], fill, aim, 300.0);
        b.look(ARCHERS, &[(MQ101, ARCHER, FIRE), (MQ101, ARCHER + 1, FIRE)], fill, aim, 301.0);
        // archer 1 lands at 302.5, 305.0; archer 2 at 303.5: 10 + 10 + 10 >= 25 at 305.0
        assert_eq!(b.death_of(LOKIR, 25.0), Some(305.0));
        assert!(b.due(304.9, |_, r| r, |_| None).is_empty(), "two arrows: 20 of 25");
        let d = b.due(305.0, |_, r| r, |_| None);
        assert_eq!(d.len(), 1, "one death");
        assert!(b.due(400.0, |_, _| true, |_| None).is_empty(), "once");
        // a script's lower health is what the shots take off (the first arrow kills a target left at 5)
        let mut b = Blows::default();
        b.look(ARCHERS, &[(MQ101, ARCHER, FIRE)], fill, aim, 0.0);
        assert_eq!(b.due(2.5, |_, r| r, |_| Some(5.0)).len(), 1);
        // the switch's old rule: no shots, the delay
        assert_eq!(death_at(&[], 25.0), None);
        assert_eq!(s.landed(0.0, 2.4), 0);
        assert_eq!(s.landed(0.0, 5.0), 2);
    }

    // (round 227) the real records (SK_CATALOG's loadout.txt): Helgen's two wall archers (00105EE3 / 00106B85) and Lokir 000654FB
    #[test]
    fn mq101_the_wall_archers_shots_from_their_records() {
        let Some(cat) = loadout() else { return };
        let lokir = (LOKIR, 0x0004_679A);
        for archer in [(0x0010_5EE3, 0x0010_6B83), (0x0010_6B85, 0x0010_6B84)] {
            let (s, health) = Shots::of(cat, archer, lokir, 1, None).expect("a bow in the archer's loadout");
            println!("archer {:08X}: {:.2} damage, first at +{:.3} s, one every {:.3} s; Lokir's health {health}", archer.0, s.damage, s.first, s.every);
            assert!(s.damage > 0.0 && health > 0.0);
        }
        assert!(Shots::of(cat, lokir, (0x0010_5EE3, 0x0010_6B83), 1, None).is_none(), "Lokir has no bow");
    }
}
