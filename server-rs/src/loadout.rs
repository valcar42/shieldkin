//! Loadouts (docs/design/loadouts.md): named sets of weapons, ammo, shout, armour and potions a player swaps between in one
//! motion. The player's game keeps the saved loadouts (its SKSE co-save) and applies them; the server is the referee:
//!
//! - **Shape and ownership are checked here, not trusted.** A loadout is bounded (name, pieces, forms unique, none empty-by-accident);
//!   every form in it must be held (the count the game declares, or in a realm the economy's holdings: `Ctx::held`), and none may
//!   be locked: a quest object (party-owned), a peace-bonded thing the campaign has not unlocked, or an item in flight in an
//!   escrow (`Ctx::locked`). A swap is checked again at the time it is asked, not only when the loadout was saved.
//! - **Armour re-kit timing is the server's.** `swap` is answered with `go <req> <slot> <secs>`: 0 out of combat, `rekit` seconds in
//!   combat (a player is in combat if their game says so, or the server saw them in a fight lately: `note_combat`). The armour
//!   comes off when the re-kit starts (the other games see the player exposed) and the new set goes on at the end; an `applied a`
//!   that arrives before the deadline is refused (`early`) and changes nothing. A re-kit the game reports interrupted (`applied x`)
//!   puts the old set back. Out of combat, a second armour swap within `armour_gap` seconds is also timed, so "I'm not in combat"
//!   is a claim a modified client can make once per gap and no more.
//! - **Weapons swap at once** (the game's own equip time; `weapon_secs` is only how long the game keeps the hands busy).
//! - **Others see it.** The gear a player wears is relayed (`gear`) to every other game when it changes, and replayed to a game
//!   that joins or comes back (`hello`). A relayed gear is always a subset of the player's saved slot: a game cannot put an item
//!   it never saved on its avatar.
//! - **Exactly once / idempotent:** every request has an id; a repeat gets the answer it got and changes nothing.
//!
//! ModEvents in `shieldkin.loadout` (every game -> server payload starts with the sender's `pid`, 8..64 hex digits; forms are 8 hex
//! digits, `-` for none; lists are comma-separated, `-` for empty; `held` is `form:count,...`; spells and shouts are declared 255):
//!   game -> server  hello   "<pid>"                                   (also: re-announce after a load or a reconnect)
//!                   save    "<pid> <req> <slot> <name> <right> <left> <ammo> <shout> <armour> <potions> <held>"
//!                   drop    "<pid> <req> <slot>"
//!                   swap    "<pid> <req> <slot> <combat 0|1> <held>"
//!                   applied "<pid> <req> <w|a|x>"                     w: hands and shout are on; a: armour is on; x: the re-kit was interrupted
//!   server -> game  saved   "<req> <slot>"        dropped "<req> <slot>"        refused "<req> <why>"
//!                   go      "<req> <slot> <rekit secs>"
//!                   gear    "<session id> <slot|-> <right> <left> <ammo> <shout> <armour>"   (to the others; the sender's own game ignores its own)
//!                   hint    "<tags>"              a counter hint (a grudge squad engaged): the game suggests a loadout

use std::collections::{BTreeMap, BTreeSet, VecDeque};

pub const NS: &str = "shieldkin.loadout";
/// The most loadouts a player may keep (the `Rules::slots` may be fewer).
pub const SLOTS_MAX: usize = 8;
pub const MAX_NAME: usize = 24;
pub const MAX_ARMOUR: usize = 16;
pub const MAX_POTIONS: usize = 4;
/// Saves a player may make per minute (a client in a loop is not a feature).
const SAVES_PER_MIN: usize = 30;
/// Swaps closer together than this are one swap too many.
const SWAP_GAP: f64 = 0.4;
/// An `applied a` this much before the deadline is still on time (clock and latency).
const TOLERANCE: f64 = 0.35;
/// A swap whose games never reported `applied` is forgotten after its deadline plus this.
const PENDING_STALE: f64 = 20.0;
const MAX_PLAYERS: usize = 4096;
const MAX_VERDICTS: usize = 16;

#[derive(Debug, Clone, PartialEq)]
pub struct Rules {
    pub slots: usize,
    /// Seconds an armour swap takes in combat.
    pub rekit: f64,
    /// Armour swaps closer than this (s) are timed even out of combat.
    pub armour_gap: f64,
    /// A player the server saw in a fight this recently (s) is in combat whatever their game claims.
    pub combat_memory: f64,
    /// How long the game keeps the hands busy for a weapon swap (told, not enforced).
    pub weapon_secs: f64,
}

impl Rules {
    /// The story campaign. The numbers are the proposal in docs/design/loadouts.md section 4 (user to decide).
    pub fn coop() -> Rules {
        Rules { slots: 4, rekit: 3.0, armour_gap: 10.0, combat_memory: 8.0, weapon_secs: 0.9 }
    }
    /// The Realm: players fight players, so a longer re-kit and a longer memory of a fight.
    pub fn realm() -> Rules {
        Rules { slots: 4, rekit: 5.0, armour_gap: 20.0, combat_memory: 15.0, weapon_secs: 0.9 }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct Out {
    /// None: every game; Some(id): that game.
    pub to: Option<u16>,
    pub name: &'static str,
    pub payload: String,
}

/// What the server knows of the world that a loadout is judged against.
pub struct Ctx<'a> {
    /// A form this player may not put in a loadout (quest object, peace-bonded, in an escrow): `(pid, form)`.
    pub locked: &'a dyn Fn(&str, u32) -> bool,
    /// The count of a form the server knows the player holds (a realm's economy), or None: the game's declaration stands.
    pub held: &'a dyn Fn(&str, u32) -> Option<u32>,
    pub realm: bool,
}

impl Ctx<'_> {
    pub fn open() -> Ctx<'static> {
        Ctx { locked: &|_, _| false, held: &|_, _| None, realm: false }
    }
}

#[derive(Debug, Clone, PartialEq, Default)]
pub struct Loadout {
    pub name: String,
    pub right: u32,
    pub left: u32,
    pub ammo: u32,
    pub shout: u32,
    pub armour: Vec<u32>,
    pub potions: Vec<u32>,
}

impl Loadout {
    /// Every non-empty form in it, with how many of each it needs (the same weapon in both hands needs two).
    pub fn needs(&self) -> BTreeMap<u32, u32> {
        let mut m = BTreeMap::new();
        for f in [self.right, self.left, self.ammo, self.shout].into_iter().chain(self.armour.iter().copied()).chain(self.potions.iter().copied()) {
            if f != 0 {
                *m.entry(f).or_insert(0) += 1;
            }
        }
        m
    }
}

/// What is worn and wielded now, as the server last heard it.
#[derive(Debug, Clone, PartialEq, Default)]
struct Gear {
    right: u32,
    left: u32,
    ammo: u32,
    shout: u32,
    armour: Vec<u32>,
    slot: Option<usize>,
}

#[derive(Debug, Clone)]
struct Pending {
    req: String,
    slot: usize,
    deadline: f64,
    armour: bool,
    /// What was worn when the re-kit began: what an interruption puts back.
    old_armour: Vec<u32>,
    old_slot: Option<usize>,
}

#[derive(Default)]
struct Player {
    slots: Vec<Option<Loadout>>,
    gear: Gear,
    pending: Option<Pending>,
    last_armour_swap: f64,
    last_swap: f64,
    last_combat: f64,
    saves: VecDeque<f64>,
    verdicts: VecDeque<(String, Vec<Out>)>,
}

#[derive(Default)]
pub struct Loadouts {
    pub rules: Option<Rules>,
    players: BTreeMap<String, Player>,
    sessions: BTreeMap<u16, String>,
    pub swaps: u64,
    pub rekits: u64,
    pub cancelled: u64,
    pub early: u64,
    pub refused: u64,
}

pub fn enc(s: &str) -> String {
    crate::errands::enc(s)
}

pub fn dec(s: &str) -> String {
    crate::errands::dec(s)
}

pub fn encode(name: &str, payload: &str) -> Vec<u8> {
    crate::coop::encode_ns(NS, name, payload)
}

fn valid_pid(p: &str) -> bool {
    (8..=64).contains(&p.len()) && p.bytes().all(|c| c.is_ascii_hexdigit())
}

fn valid_req(r: &str) -> bool {
    (1..=40).contains(&r.len()) && r.bytes().all(|c| c.is_ascii_alphanumeric() || c == b'-' || c == b'_')
}

fn form(s: &str) -> Option<u32> {
    if s == "-" {
        return Some(0);
    }
    (s.len() == 8 && s.bytes().all(|c| c.is_ascii_hexdigit())).then(|| u32::from_str_radix(s, 16).ok()).flatten()
}

fn forms(s: &str, max: usize) -> Option<Vec<u32>> {
    if s == "-" {
        return Some(vec![]);
    }
    let v: Option<Vec<u32>> = s.split(',').map(|f| form(f).filter(|&x| x != 0)).collect();
    v.filter(|v| v.len() <= max)
}

fn held_map(s: &str) -> Option<BTreeMap<u32, u32>> {
    let mut m = BTreeMap::new();
    if s == "-" {
        return Some(m);
    }
    for w in s.split(',') {
        let (f, n) = w.split_once(':')?;
        let f = form(f).filter(|&x| x != 0)?;
        let n: u32 = n.parse().ok().filter(|n| *n <= 1_000_000)?;
        m.insert(f, n);
    }
    (m.len() <= 64).then_some(m)
}

fn csv(v: &[u32]) -> String {
    if v.is_empty() {
        "-".into()
    } else {
        v.iter().map(|f| format!("{f:08X}")).collect::<Vec<_>>().join(",")
    }
}

fn one(f: u32) -> String {
    if f == 0 {
        "-".into()
    } else {
        format!("{f:08X}")
    }
}

/// Is this loadout well formed, held and unlocked? `held(form)` is the count the player holds (never less than what the loadout needs of it).
pub fn validate(pid: &str, l: &Loadout, held: &dyn Fn(u32) -> u32, locked: &dyn Fn(&str, u32) -> bool) -> Result<(), &'static str> {
    if l.name.is_empty() || l.name.chars().count() > MAX_NAME || l.name.chars().any(|c| c.is_control()) {
        return Err("name");
    }
    if l.armour.len() > MAX_ARMOUR {
        return Err("armour-count");
    }
    if l.potions.len() > MAX_POTIONS {
        return Err("potions-count");
    }
    let mut seen = BTreeSet::new();
    for f in l.armour.iter().chain(l.potions.iter()) {
        if !seen.insert(*f) {
            return Err("duplicate");
        }
    }
    for (f, n) in l.needs() {
        if locked(pid, f) {
            return Err("locked");
        }
        if held(f) < n {
            return Err("not-held");
        }
    }
    Ok(())
}

impl Loadouts {
    pub fn new(rules: Rules) -> Loadouts {
        Loadouts { rules: Some(rules), ..Default::default() }
    }

    fn rules(&self) -> Rules {
        self.rules.clone().unwrap_or_else(Rules::coop)
    }

    /// A game left: its session is unbound; the character's loadouts and gear stay for its return.
    pub fn on_leave(&mut self, id: u16) {
        if let Some(pid) = self.sessions.remove(&id) {
            if let Some(p) = self.players.get_mut(&pid) {
                p.pending = None;
            }
        }
    }

    /// The server saw this session in a fight (a hit sent or taken, a down): its armour swaps are timed for `combat_memory` seconds.
    pub fn note_combat(&mut self, id: u16, now: f64) {
        if let Some(p) = self.sessions.get(&id).and_then(|pid| self.players.get_mut(pid)) {
            p.last_combat = now;
        }
    }

    pub fn in_combat(&self, id: u16, now: f64) -> bool {
        let r = self.rules();
        self.sessions.get(&id).and_then(|pid| self.players.get(pid)).is_some_and(|p| p.last_combat > 0.0 && now - p.last_combat < r.combat_memory)
    }

    /// The loadout a player has saved in a slot.
    pub fn slot(&self, pid: &str, slot: usize) -> Option<&Loadout> {
        self.players.get(pid)?.slots.get(slot)?.as_ref()
    }

    /// What a session is wearing now (right, left, ammo, shout, armour), or None if the server has heard nothing from it.
    pub fn gear_of(&self, id: u16) -> Option<(u32, u32, u32, u32, Vec<u32>)> {
        let g = &self.sessions.get(&id).and_then(|pid| self.players.get(pid))?.gear;
        Some((g.right, g.left, g.ammo, g.shout, g.armour.clone()))
    }

    pub fn pending_of(&self, id: u16) -> bool {
        self.sessions.get(&id).and_then(|pid| self.players.get(pid)).is_some_and(|p| p.pending.is_some())
    }

    /// A counter hint for a player: the game suggests the loadout that suits these tags (a grudge squad's counters).
    pub fn hint(&self, id: u16, tags: &str) -> Option<Out> {
        let ok = !tags.is_empty() && tags.len() <= 120 && tags.bytes().all(|c| c.is_ascii_alphanumeric() || c == b'-' || c == b',' || c == b'_');
        ok.then(|| Out { to: Some(id), name: "hint", payload: tags.to_string() })
    }

    fn gear_out(&self, id: u16, pid: &str) -> Option<Out> {
        let g = &self.players.get(pid)?.gear;
        let slot = g.slot.map_or("-".to_string(), |s| s.to_string());
        Some(Out { to: None, name: "gear", payload: format!("{id} {slot} {} {} {} {} {}", one(g.right), one(g.left), one(g.ammo), one(g.shout), csv(&g.armour)) })
    }

    /// (r982) What a session's player has on by the server's own record of its equips (hands.rs), when it differs from what the other games
    /// were last shown: their word to dress its avatar. Until r982 only a loadout swap made one, so a sword drawn from the pack or
    /// a torch in the left hand never showed on the player's avatar (hands-equip-same, build 459, all three games). Ammo and
    /// shout stay a swap's. None: no change, no loadouts session yet (its `hello` asks again), or a swap under way (nobody is shown
    /// anyone exposed: its own end shows it).
    pub fn worn(&mut self, id: u16, right: u32, left: u32, armour: Vec<u32>) -> Option<Out> {
        let pid = self.sessions.get(&id)?.clone();
        let p = self.players.get_mut(&pid)?;
        if p.pending.is_some() {
            return None;
        }
        let same: std::collections::BTreeSet<u32> = armour.iter().copied().collect();
        if (p.gear.right, p.gear.left) == (right, left) && p.gear.armour.iter().copied().collect::<std::collections::BTreeSet<u32>>() == same {
            return None;
        }
        (p.gear.right, p.gear.left, p.gear.armour, p.gear.slot) = (right, left, armour, None);
        self.gear_out(id, &pid)
    }

    pub fn on_event(&mut self, sender: u16, name: &str, payload: &str, now: f64, ctx: &Ctx) -> Vec<Out> {
        let w: Vec<&str> = payload.split_whitespace().collect();
        let Some(&pid) = w.first() else { return vec![] };
        if !valid_pid(pid) || payload.len() > 1200 {
            return vec![];
        }
        let pid = pid.to_ascii_lowercase();
        if !self.players.contains_key(&pid) && self.players.len() >= MAX_PLAYERS {
            return vec![];
        }
        self.sessions.insert(sender, pid.clone());
        let slots = self.rules().slots.min(SLOTS_MAX);
        let p = self.players.entry(pid.clone()).or_default();
        if p.slots.len() < SLOTS_MAX {
            p.slots.resize(SLOTS_MAX, None);
        }
        if name == "hello" {
            let mut outs = Vec::new();
            for (&sid, other) in &self.sessions {
                if sid != sender && self.players.get(other).is_some_and(|o| o.gear != Gear::default()) {
                    if let Some(mut o) = self.gear_out(sid, other) {
                        o.to = Some(sender);
                        outs.push(o);
                    }
                }
            }
            if self.players.get(&pid).is_some_and(|p| p.gear != Gear::default()) {
                outs.extend(self.gear_out(sender, &pid)); // (we came back: everyone is shown what we wear)
            }
            return outs;
        }
        let Some(&req) = w.get(1) else { return vec![] };
        if !valid_req(req) {
            return vec![];
        }
        let req = req.to_string();
        // a repeated request gets its answer again and changes nothing
        if matches!(name, "save" | "drop" | "swap") {
            if let Some((_, outs)) = self.players.get(&pid).and_then(|p| p.verdicts.iter().find(|(r, _)| *r == req)) {
                return outs.clone();
            }
        }
        let outs = match name {
            "save" => self.on_save(sender, &pid, &req, &w, now, slots, ctx),
            "drop" => self.on_drop(sender, &pid, &req, &w, slots),
            "swap" => self.on_swap(sender, &pid, &req, &w, now, ctx),
            "applied" => return self.on_applied(sender, &pid, &req, &w, now),
            _ => return vec![],
        };
        if let Some(p) = self.players.get_mut(&pid) {
            // (a refusal for "busy" is not a verdict worth keeping: the same request may succeed once the busy one is done)
            if !outs.iter().any(|o| o.name == "refused" && (o.payload.ends_with(" busy") || o.payload.ends_with(" rate"))) {
                p.verdicts.push_back((req, outs.clone()));
                while p.verdicts.len() > MAX_VERDICTS {
                    p.verdicts.pop_front();
                }
            }
        }
        outs
    }

    fn refused(&mut self, sender: u16, req: &str, why: &str) -> Vec<Out> {
        self.refused += 1;
        vec![Out { to: Some(sender), name: "refused", payload: format!("{req} {why}") }]
    }

    #[allow(clippy::too_many_arguments)]
    fn on_save(&mut self, sender: u16, pid: &str, req: &str, w: &[&str], now: f64, slots: usize, ctx: &Ctx) -> Vec<Out> {
        if w.len() != 11 {
            return self.refused(sender, req, "malformed");
        }
        let Some(slot) = w[2].parse::<usize>().ok().filter(|&s| s < slots) else { return self.refused(sender, req, "slot") };
        let (Some(r), Some(l), Some(ammo), Some(shout), Some(armour), Some(potions), Some(held)) =
            (form(w[4]), form(w[5]), form(w[6]), form(w[7]), forms(w[8], MAX_ARMOUR + 1), forms(w[9], MAX_POTIONS + 1), held_map(w[10]))
        else {
            return self.refused(sender, req, "malformed");
        };
        let lo = Loadout { name: dec(w[3]), right: r, left: l, ammo, shout, armour, potions };
        {
            let p = self.players.get_mut(pid).unwrap();
            while p.saves.front().is_some_and(|t| now - t > 60.0) {
                p.saves.pop_front();
            }
            if p.saves.len() >= SAVES_PER_MIN {
                return self.refused(sender, req, "rate");
            }
            p.saves.push_back(now);
        }
        let held_fn = |f: u32| (ctx.held)(pid, f).unwrap_or_else(|| held.get(&f).copied().unwrap_or(0));
        if let Err(why) = validate(pid, &lo, &held_fn, ctx.locked) {
            return self.refused(sender, req, why);
        }
        self.players.get_mut(pid).unwrap().slots[slot] = Some(lo);
        vec![Out { to: Some(sender), name: "saved", payload: format!("{req} {slot}") }]
    }

    fn on_drop(&mut self, sender: u16, pid: &str, req: &str, w: &[&str], slots: usize) -> Vec<Out> {
        let Some(slot) = w.get(2).and_then(|s| s.parse::<usize>().ok()).filter(|&s| s < slots) else { return self.refused(sender, req, "slot") };
        let p = self.players.get_mut(pid).unwrap();
        p.slots[slot] = None;
        if p.gear.slot == Some(slot) {
            p.gear.slot = None;
        }
        vec![Out { to: Some(sender), name: "dropped", payload: format!("{req} {slot}") }]
    }

    fn on_swap(&mut self, sender: u16, pid: &str, req: &str, w: &[&str], now: f64, ctx: &Ctx) -> Vec<Out> {
        let r = self.rules();
        if w.len() != 5 {
            return self.refused(sender, req, "malformed");
        }
        let Some(slot) = w[2].parse::<usize>().ok().filter(|&s| s < r.slots.min(SLOTS_MAX)) else { return self.refused(sender, req, "slot") };
        let (Some(claimed), Some(held)) = (match w[3] { "0" => Some(false), "1" => Some(true), _ => None }, held_map(w[4])) else {
            return self.refused(sender, req, "malformed");
        };
        {
            let p = self.players.get_mut(pid).unwrap();
            if p.pending.as_ref().is_some_and(|pe| now > pe.deadline + PENDING_STALE) {
                p.pending = None; // (the game never reported: the swap is forgotten)
            }
            if p.pending.is_some() {
                return self.refused(sender, req, "busy");
            }
            if now - p.last_swap < SWAP_GAP {
                return self.refused(sender, req, "rate");
            }
        }
        let Some(lo) = self.players.get(pid).and_then(|p| p.slots[slot].clone()) else { return self.refused(sender, req, "empty") };
        let held_fn = |f: u32| (ctx.held)(pid, f).unwrap_or_else(|| held.get(&f).copied().unwrap_or(0));
        if let Err(why) = validate(pid, &lo, &held_fn, ctx.locked) {
            return self.refused(sender, req, why);
        }
        let p = self.players.get_mut(pid).unwrap();
        if claimed {
            p.last_combat = now;
        }
        let combat = p.last_combat > 0.0 && now - p.last_combat < r.combat_memory;
        let mut cur: Vec<u32> = p.gear.armour.clone();
        let mut want: Vec<u32> = lo.armour.clone();
        cur.sort_unstable();
        want.sort_unstable();
        let armour = cur != want;
        let gap_short = p.last_armour_swap > 0.0 && now - p.last_armour_swap < r.armour_gap;
        let rekit = if armour && (combat || gap_short) { r.rekit } else { 0.0 };
        p.last_swap = now;
        p.pending = Some(Pending { req: req.to_string(), slot, deadline: now + rekit, armour, old_armour: p.gear.armour.clone(), old_slot: p.gear.slot });
        self.swaps += 1;
        let mut outs = vec![Out { to: Some(sender), name: "go", payload: format!("{req} {slot} {rekit:.2}") }];
        if rekit > 0.0 {
            self.rekits += 1;
            // exposed: the others see the armour come off now
            let p = self.players.get_mut(pid).unwrap();
            p.gear.armour.clear();
            p.gear.slot = None;
            outs.extend(self.gear_out(sender, pid));
        }
        outs
    }

    fn on_applied(&mut self, sender: u16, pid: &str, req: &str, w: &[&str], now: f64) -> Vec<Out> {
        let Some(&part) = w.get(2) else { return vec![] };
        let Some(pe) = self.players.get(pid).and_then(|p| p.pending.clone()) else { return vec![] };
        if pe.req != req {
            return vec![];
        }
        let lo = self.players.get(pid).and_then(|p| p.slots[pe.slot].clone());
        let Some(lo) = lo else { return vec![] };
        match part {
            "w" => {
                let p = self.players.get_mut(pid).unwrap();
                p.gear.right = lo.right;
                p.gear.left = lo.left;
                p.gear.ammo = lo.ammo;
                p.gear.shout = lo.shout;
                if !pe.armour {
                    p.gear.slot = Some(pe.slot);
                    p.pending = None;
                }
                self.gear_out(sender, pid).into_iter().collect()
            }
            "a" => {
                if now < pe.deadline - TOLERANCE {
                    self.early += 1;
                    return self.refused(sender, req, "early");
                }
                let p = self.players.get_mut(pid).unwrap();
                p.gear.armour = lo.armour.clone();
                p.gear.slot = Some(pe.slot);
                p.last_armour_swap = now;
                p.pending = None;
                self.gear_out(sender, pid).into_iter().collect()
            }
            "x" => {
                // interrupted: the old set is back on; the others are shown it
                self.cancelled += 1;
                let p = self.players.get_mut(pid).unwrap();
                p.pending = None;
                p.gear.armour = pe.old_armour;
                p.gear.slot = pe.old_slot;
                p.last_armour_swap = now; // (an interrupted re-kit still counts: no flipping back and forth to dodge the timer)
                self.gear_out(sender, pid).into_iter().collect()
            }
            _ => vec![],
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    const P: &str = "aaaaaaaa11111111";
    const Q: &str = "bbbbbbbb22222222";
    const SWORD: &str = "00012EB7";
    const BOW: &str = "0003B562";
    const ARROW: &str = "0001397D";
    const IRON: [&str; 4] = ["00012E49", "00012E4A", "00012E46", "00012E47"];
    const LEATHER: [&str; 4] = ["00013920", "00013921", "0001391F", "00013922"];

    fn held_all() -> String {
        let mut v = vec![format!("{SWORD}:1"), format!("{BOW}:1"), format!("{ARROW}:50")];
        v.extend(IRON.iter().chain(LEATHER.iter()).map(|f| format!("{f}:1")));
        v.join(",")
    }
    fn save(l: &mut Loadouts, sid: u16, pid: &str, req: &str, slot: usize, name: &str, r: &str, ammo: &str, arm: &[&str], now: f64) -> Vec<Out> {
        let a = if arm.is_empty() { "-".into() } else { arm.join(",") };
        l.on_event(sid, "save", &format!("{pid} {req} {slot} {name} {r} - {ammo} - {a} - {}", held_all()), now, &Ctx::open())
    }
    fn setup() -> Loadouts {
        let mut l = Loadouts::new(Rules::coop());
        assert_eq!(save(&mut l, 1, P, "s1", 0, "Sword", SWORD, "-", &IRON, 1.0)[0].name, "saved");
        assert_eq!(save(&mut l, 1, P, "s2", 1, "Bow", BOW, ARROW, &LEATHER, 1.0)[0].name, "saved");
        l
    }
    fn swap(l: &mut Loadouts, sid: u16, pid: &str, req: &str, slot: usize, combat: u8, now: f64) -> Vec<Out> {
        l.on_event(sid, "swap", &format!("{pid} {req} {slot} {combat} {}", held_all()), now, &Ctx::open())
    }
    fn applied(l: &mut Loadouts, sid: u16, pid: &str, req: &str, part: &str, now: f64) -> Vec<Out> {
        l.on_event(sid, "applied", &format!("{pid} {req} {part}"), now, &Ctx::open())
    }
    fn go(outs: &[Out]) -> Option<String> {
        outs.iter().find(|o| o.name == "go").map(|o| o.payload.clone())
    }

    #[test]
    fn a_saved_loadout_is_stored_and_read_back() {
        let l = setup();
        let s = l.slot(P, 1).unwrap();
        assert_eq!((s.name.as_str(), s.right, s.ammo, s.armour.len()), ("Bow", 0x3B562, 0x1397D, 4));
    }

    #[test]
    fn out_of_combat_the_swap_is_instant_and_the_others_see_it() {
        let mut l = setup();
        let o = swap(&mut l, 1, P, "w1", 0, 0, 100.0);
        assert_eq!(go(&o).unwrap(), "w1 0 0.00");
        assert!(applied(&mut l, 1, P, "w1", "w", 100.1).iter().any(|o| o.name == "gear" && o.to.is_none() && o.payload.starts_with(&format!("1 - {SWORD} -"))));
        let o = applied(&mut l, 1, P, "w1", "a", 100.2);
        let g = o.iter().find(|o| o.name == "gear").unwrap();
        assert!(g.payload.ends_with(&IRON.join(",")), "{}", g.payload);
        assert_eq!(l.gear_of(1).unwrap().4.len(), 4);
        assert!(!l.pending_of(1));
    }

    #[test]
    fn in_combat_the_armour_takes_the_rekit_time_and_weapons_do_not() {
        let mut l = setup();
        swap(&mut l, 1, P, "w1", 0, 0, 100.0);
        applied(&mut l, 1, P, "w1", "w", 100.1);
        applied(&mut l, 1, P, "w1", "a", 100.2);
        let o = swap(&mut l, 1, P, "w2", 1, 1, 200.0);
        assert_eq!(go(&o).unwrap(), "w2 1 3.00");
        // the others see the armour come off at once
        let g = o.iter().find(|o| o.name == "gear").unwrap();
        assert!(g.payload.ends_with(" -"), "exposed: {}", g.payload);
        // the weapons are on at once
        assert!(applied(&mut l, 1, P, "w2", "w", 200.5).iter().any(|o| o.name == "gear"));
        assert!(l.pending_of(1), "the armour is still to come");
        // too early is refused and changes nothing
        let o = applied(&mut l, 1, P, "w2", "a", 201.0);
        assert_eq!(o[0].payload, "w2 early");
        assert_eq!(l.early, 1);
        assert_eq!(l.gear_of(1).unwrap().4.len(), 0, "the armour is still off");
        // on time
        let o = applied(&mut l, 1, P, "w2", "a", 203.0);
        assert!(o[0].payload.ends_with(&LEATHER.join(",")));
        assert_eq!(l.gear_of(1).unwrap().0, 0x3B562);
    }

    #[test]
    fn a_swap_that_changes_only_weapons_is_instant_even_in_combat() {
        let mut l = Loadouts::new(Rules::coop());
        save(&mut l, 1, P, "s1", 0, "Sword", SWORD, "-", &IRON, 1.0);
        save(&mut l, 1, P, "s2", 1, "Bow", BOW, ARROW, &IRON, 1.0);
        swap(&mut l, 1, P, "a", 0, 0, 10.0);
        applied(&mut l, 1, P, "a", "w", 10.1);
        applied(&mut l, 1, P, "a", "a", 10.2);
        let o = swap(&mut l, 1, P, "b", 1, 1, 50.0);
        assert_eq!(go(&o).unwrap(), "b 1 0.00");
        assert!(o.iter().all(|o| o.name != "gear"), "nobody is shown anyone exposed");
    }

    #[test]
    fn the_server_remembers_a_fight_a_game_denies() {
        let mut l = setup();
        swap(&mut l, 1, P, "w1", 0, 0, 100.0);
        applied(&mut l, 1, P, "w1", "w", 100.1);
        applied(&mut l, 1, P, "w1", "a", 100.2);
        l.note_combat(1, 150.0);
        assert!(l.in_combat(1, 155.0));
        assert!(!l.in_combat(1, 160.0));
        let o = swap(&mut l, 1, P, "w2", 1, 0, 155.0); // "I'm not in combat", said at 155
        assert_eq!(go(&o).unwrap(), "w2 1 3.00");
    }

    #[test]
    fn a_second_armour_swap_inside_the_gap_is_timed_even_out_of_combat() {
        let mut l = setup();
        swap(&mut l, 1, P, "w1", 0, 0, 100.0);
        applied(&mut l, 1, P, "w1", "w", 100.1);
        applied(&mut l, 1, P, "w1", "a", 100.2);
        assert_eq!(go(&swap(&mut l, 1, P, "w2", 1, 0, 103.0)).unwrap(), "w2 1 3.00");
        applied(&mut l, 1, P, "w2", "x", 104.0);
        assert_eq!(go(&swap(&mut l, 1, P, "w3", 1, 0, 120.0)).unwrap(), "w3 1 0.00", "the gap has passed");
    }

    #[test]
    fn an_interrupted_rekit_puts_the_old_set_back_and_is_counted() {
        let mut l = setup();
        swap(&mut l, 1, P, "w1", 0, 0, 100.0);
        applied(&mut l, 1, P, "w1", "w", 100.1);
        applied(&mut l, 1, P, "w1", "a", 100.2);
        swap(&mut l, 1, P, "w2", 1, 1, 200.0);
        let o = applied(&mut l, 1, P, "w2", "x", 201.0);
        assert!(o[0].payload.ends_with(&IRON.join(",")), "the others see the old iron again: {}", o[0].payload);
        assert_eq!(l.cancelled, 1);
        assert!(!l.pending_of(1));
        assert!(applied(&mut l, 1, P, "w2", "a", 204.0).is_empty(), "nothing pending: ignored");
        assert_eq!(l.gear_of(1).unwrap().4.len(), 4);
    }

    #[test]
    fn a_repeated_request_gets_the_same_answer_and_does_nothing_twice() {
        let mut l = setup();
        let a = swap(&mut l, 1, P, "w1", 0, 0, 100.0);
        let b = swap(&mut l, 1, P, "w1", 0, 0, 100.01);
        assert_eq!(a, b);
        assert_eq!(l.swaps, 1);
        let a = save(&mut l, 1, P, "s9", 2, "Third", SWORD, "-", &[], 2.0);
        let b = save(&mut l, 1, P, "s9", 2, "Third", SWORD, "-", &[], 3.0);
        assert_eq!(a, b);
    }

    #[test]
    fn a_swap_while_one_is_pending_is_busy_and_a_swap_too_soon_is_rate_limited() {
        let mut l = setup();
        swap(&mut l, 1, P, "w1", 0, 0, 100.0);
        assert_eq!(swap(&mut l, 1, P, "w2", 1, 0, 100.1)[0].payload, "w2 busy");
        applied(&mut l, 1, P, "w1", "w", 100.1);
        applied(&mut l, 1, P, "w1", "a", 100.2);
        assert_eq!(swap(&mut l, 1, P, "w3", 1, 0, 100.3)[0].payload, "w3 rate");
        assert_ne!(swap(&mut l, 1, P, "w3", 1, 0, 101.0)[0].name, "refused", "a refused-for-rate request may be asked again");
    }

    #[test]
    fn a_swap_nobody_reports_is_forgotten_after_its_deadline() {
        let mut l = setup();
        swap(&mut l, 1, P, "w1", 0, 0, 100.0);
        assert_eq!(swap(&mut l, 1, P, "w2", 1, 0, 110.0)[0].payload, "w2 busy");
        assert_eq!(swap(&mut l, 1, P, "w3", 1, 0, 130.0)[0].name, "go");
    }

    #[test]
    fn ownership_is_checked_at_save_and_again_at_swap() {
        let mut l = Loadouts::new(Rules::coop());
        // not held
        let o = l.on_event(1, "save", &format!("{P} s1 0 X {SWORD} - - - - - {BOW}:1"), 1.0, &Ctx::open());
        assert_eq!(o[0].payload, "s1 not-held");
        // held now, sold by the time of the swap
        let o = l.on_event(1, "save", &format!("{P} s2 0 X {SWORD} - - - - - {SWORD}:1"), 1.0, &Ctx::open());
        assert_eq!(o[0].name, "saved");
        let o = l.on_event(1, "swap", &format!("{P} w1 0 0 -"), 5.0, &Ctx::open());
        assert_eq!(o[0].payload, "w1 not-held");
        assert!(!l.pending_of(1));
    }

    #[test]
    fn the_same_weapon_in_both_hands_needs_two() {
        let mut l = Loadouts::new(Rules::coop());
        let o = l.on_event(1, "save", &format!("{P} s1 0 Dual {SWORD} {SWORD} - - - - {SWORD}:1"), 1.0, &Ctx::open());
        assert_eq!(o[0].payload, "s1 not-held");
        let o = l.on_event(1, "save", &format!("{P} s2 0 Dual {SWORD} {SWORD} - - - - {SWORD}:2"), 1.0, &Ctx::open());
        assert_eq!(o[0].name, "saved");
    }

    #[test]
    fn locked_things_cannot_be_in_a_loadout() {
        let mut l = Loadouts::new(Rules::coop());
        let quest = 0x0003_0000u32;
        let locked = move |_: &str, f: u32| f == quest || f == 0x12E49;
        let ctx = Ctx { locked: &locked, held: &|_, _| None, realm: false };
        let o = l.on_event(1, "save", &format!("{P} s1 0 X 00030000 - - - - - 00030000:1"), 1.0, &ctx);
        assert_eq!(o[0].payload, "s1 locked", "a quest object");
        let o = l.on_event(1, "save", &format!("{P} s2 0 X {SWORD} - - - 00012E49 - 00012E49:1,{SWORD}:1"), 1.0, &ctx);
        assert_eq!(o[0].payload, "s2 locked", "armour in flight in an escrow, or peace-bonded");
        let o = l.on_event(1, "save", &format!("{P} s3 0 X {SWORD} - - - - - {SWORD}:1"), 1.0, &ctx);
        assert_eq!(o[0].name, "saved");
    }

    #[test]
    fn a_realm_holding_overrides_what_the_game_declares() {
        let mut l = Loadouts::new(Rules::realm());
        let ctx = Ctx { locked: &|_, _| false, held: &|_, f| Some(if f == 0x12EB7 { 0 } else { 1 }), realm: true };
        let o = l.on_event(1, "save", &format!("{P} s1 0 X {SWORD} - - - - - {SWORD}:99"), 1.0, &ctx);
        assert_eq!(o[0].payload, "s1 not-held", "the economy says none, whatever the game says");
    }

    #[test]
    fn malformed_and_oversized_input_is_refused_or_ignored() {
        let mut l = Loadouts::new(Rules::coop());
        assert!(l.on_event(1, "save", "zz s1 0 X - - - - - - -", 1.0, &Ctx::open()).is_empty(), "a bad pid");
        assert_eq!(l.on_event(1, "save", &format!("{P} s1 9 X - - - - - - -"), 1.0, &Ctx::open())[0].payload, "s1 slot");
        assert_eq!(l.on_event(1, "save", &format!("{P} s2 0 X zz - - - - - -"), 1.0, &Ctx::open())[0].payload, "s2 malformed");
        assert_eq!(l.on_event(1, "save", &format!("{P} s3 0 X"), 1.0, &Ctx::open())[0].payload, "s3 malformed");
        let many: Vec<String> = (0..17).map(|i| format!("{:08X}", 0x100 + i)).collect();
        let held: Vec<String> = many.iter().map(|f| format!("{f}:1")).collect();
        let o = l.on_event(1, "save", &format!("{P} s4 0 X - - - - {} - {}", many.join(","), held.join(",")), 1.0, &Ctx::open());
        assert_eq!(o[0].payload, "s4 armour-count", "17 armour pieces");
        let long = "a".repeat(30);
        assert_eq!(l.on_event(1, "save", &format!("{P} s5 0 {long} - - - - - - -"), 1.0, &Ctx::open())[0].payload, "s5 name");
        let o = l.on_event(1, "save", &format!("{P} s6 0 X - - - - 00000100,00000100 - 00000100:2"), 1.0, &Ctx::open());
        assert_eq!(o[0].payload, "s6 duplicate");
        assert!(l.on_event(1, "swap", &format!("{P} bad_req! 0 0 -"), 1.0, &Ctx::open()).is_empty());
        assert_eq!(l.on_event(1, "swap", &format!("{P} w1 0 0 -"), 1.0, &Ctx::open())[0].payload, "w1 empty");
    }

    #[test]
    fn saves_are_rate_limited() {
        let mut l = Loadouts::new(Rules::coop());
        let mut last = String::new();
        for i in 0..40 {
            let o = l.on_event(1, "save", &format!("{P} r{i} 0 X {SWORD} - - - - - {SWORD}:1"), 10.0 + i as f64 * 0.1, &Ctx::open());
            last = o[0].payload.clone();
        }
        assert!(last.ends_with(" rate"), "{last}");
        let o = l.on_event(1, "save", &format!("{P} late 0 X {SWORD} - - - - - {SWORD}:1"), 100.0, &Ctx::open());
        assert_eq!(o[0].name, "saved", "a minute later it is fine");
    }

    #[test]
    fn a_late_joiner_is_shown_what_the_others_wear_and_a_returning_game_is_shown_to_all() {
        let mut l = setup();
        let _ = save(&mut l, 2, Q, "q1", 0, "Q", SWORD, "-", &IRON, 1.0);
        swap(&mut l, 1, P, "w1", 0, 0, 100.0);
        applied(&mut l, 1, P, "w1", "w", 100.1);
        applied(&mut l, 1, P, "w1", "a", 100.2);
        // a third game joins
        let o = l.on_event(3, "hello", "cccccccc33333333", 120.0, &Ctx::open());
        assert_eq!(o.len(), 1);
        assert_eq!(o[0].to, Some(3));
        assert!(o[0].payload.starts_with(&format!("1 0 {SWORD}")));
        // player 1 drops and comes back as another session: everyone is told, the loadouts are still there
        l.on_leave(1);
        let o = l.on_event(7, "hello", P, 130.0, &Ctx::open());
        assert!(o.iter().any(|o| o.to.is_none() && o.payload.starts_with("7 0 ")), "{o:?}");
        assert!(l.slot(P, 1).is_some());
    }

    #[test]
    fn r982_what_a_player_equips_is_shown_to_the_others_once_and_to_a_late_joiner() {
        let mut l = setup();
        let o = l.worn(1, 0x12EB7, 0x1D4EC, vec![0x12E49]).expect("a change is told");
        assert!(o.to.is_none() && o.name == "gear" && o.payload.starts_with("1 - "), "{o:?}");
        assert_eq!(l.gear_of(1).map(|g| (g.0, g.1, g.4)), Some((0x12EB7, 0x1D4EC, vec![0x12E49])));
        assert!(l.worn(1, 0x12EB7, 0x1D4EC, vec![0x12E49]).is_none(), "the same again tells nobody");
        assert!(l.worn(9, 0x12EB7, 0, vec![]).is_none(), "no loadouts session: nothing until its hello");
        let j = l.on_event(3, "hello", "cccccccc33333333", 120.0, &Ctx::open());
        assert!(j.iter().any(|o| o.to == Some(3) && o.payload.starts_with("1 - ")), "a late joiner is shown it: {j:?}");
        let off = l.worn(1, 0, 0, vec![]).expect("taken off is told too");
        assert!(off.payload.starts_with("1 - "), "{off:?}");
    }

    #[test]
    fn a_gear_is_always_a_subset_of_the_saved_slot() {
        let mut l = setup();
        swap(&mut l, 1, P, "w1", 1, 0, 100.0);
        // a game cannot claim anything: `applied` carries no forms, the server relays what it saved
        let o = applied(&mut l, 1, P, "w1", "w", 100.1);
        assert!(o[0].payload.contains(BOW) && o[0].payload.contains(ARROW));
        assert!(!o[0].payload.contains(SWORD));
    }

    #[test]
    fn an_applied_for_another_request_is_ignored() {
        let mut l = setup();
        swap(&mut l, 1, P, "w1", 0, 0, 100.0);
        assert!(applied(&mut l, 1, P, "other", "w", 100.1).is_empty());
        assert!(l.pending_of(1));
    }

    #[test]
    fn a_counter_hint_is_for_one_game_and_its_tags_are_checked() {
        let l = Loadouts::new(Rules::coop());
        assert_eq!(l.hint(2, "mage-hunter,fire").unwrap().to, Some(2));
        assert!(l.hint(2, "a b").is_none());
        assert!(l.hint(2, "").is_none());
    }

    #[test]
    fn the_realm_rekits_longer() {
        let mut l = Loadouts::new(Rules::realm());
        save(&mut l, 1, P, "s1", 0, "Sword", SWORD, "-", &IRON, 1.0);
        save(&mut l, 1, P, "s2", 1, "Bow", BOW, ARROW, &LEATHER, 1.0);
        swap(&mut l, 1, P, "w1", 0, 0, 100.0);
        applied(&mut l, 1, P, "w1", "w", 100.1);
        applied(&mut l, 1, P, "w1", "a", 100.2);
        assert_eq!(go(&swap(&mut l, 1, P, "w2", 1, 1, 200.0)).unwrap(), "w2 1 5.00");
    }
}
