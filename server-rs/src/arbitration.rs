//! Interaction arbitration (docs/design/interaction-arbitration.md): when two or more players reach for the same shared
//! thing within a moment, exactly one wins, every game is told who, and the winner's result is applied once everywhere.
//!
//! An extension of claims (claim.rs): the same first-come lease, with a request/grant protocol around it, a deterministic tie
//! for requests that arrive in the same server pump, a record of what is spent, and a ledger that survives a restart.
//!
//! - **One-shot classes** (`take`, `quest`, `use`, `harvest`, `drop`): a grant is a short lease. The winner's game applies the
//!   engine's effect and says `done`; the key is then *spent* (for good, or until a respawn time), every game is told `taken`
//!   (the losers apply the winner's result), and any later request is refused `gone`.
//! - **Lease classes** (`cont`, `furn`, `mount`; talking to a person is talk.rs): the grant is held until the holder `rel`eases it (or `done`, which
//!   also publishes what it did: a container's taken items), leaves, or stops refreshing. The others are refused `busy`.
//! - **Order.** Requests are resolved in server receive order. Requests that reach the server in the same pump (a few ms) are
//!   a tie, broken by a hash of (key, the player's pid): the same answer whatever order they arrived in, and not always the
//!   same player (the lowest id would always be the host).
//! - **Exactly once.** A request is `<pid> <seq> <class> <key>`; a repeat of the same request (a lost reply, a retry, a
//!   reconnect) from the holder is answered with the same grant and changes nothing. A spent key answers its winner's repeat
//!   with the grant again (`again`) and everyone else `gone`. The ledger (`<campaign>/arbitration.log`) is written before a
//!   grant is sent; on restart spent keys stay spent and an unfinished grant is reserved for its pid for `GRANT_TTL`.
//!
//! ModEvents in `shieldkin.arb`, answered here and never relayed:
//!   game -> server  req "<pid> <seq> <class> <key>"       (a lease class is refreshed by repeating it)
//!                   done "<pid> <seq> <key> [detail...]"   the effect was applied; detail is what the others must apply
//!                   rel "<pid> <key>"                      let a lease go without a result
//!   server -> games grant "<seq> <key> <class> [again]"    (to the sender)
//!                   refuse "<seq> <key> <holder id> <why>" (to the sender; why: busy | gone | class)
//!                   taken "<key> <winner id> <class> [detail...]"   (to all: apply the winner's result once)
//!                   held "<key> <id> <class>" | free "<key>"        (to all, lease classes: who has it)
//!
//! **Personal classes** (docs/design/loot.md): `own` (a loose item), `ownh` (a harvestable, 12 h) and `ownc` (a container, a
//! lease): inside the arbiter the key is `<pid>/<key>`, so players never contend. No `taken`, `held` or `free` is ever sent
//! for them and they are not in `snapshot`. A spent personal key answers its pid's same seq `again` and another seq `mine`
//! (refuse <seq> <key> <sender id> mine). A lease held by an older connection of the same pid is taken over. `ownc` grants
//! carry the character's take record (`max <form>:<n> ...`, loot.rs) and its `done` is recorded exactly once per
//! (pid, key, seq) even after the lease is gone; the ledger's `own` lines rebuild the record.

use crate::claim::{Claims, Lease};
use crate::loot::Loot;
use std::collections::{BTreeMap, BTreeSet};
use std::fs::{File, OpenOptions};
use std::io::{BufRead, BufReader, Write};
use std::path::PathBuf;

pub const NS: &str = "shieldkin.arb";
/// A one-shot grant not finished with `done` this long (s) is freed: the winner's game never answered.
pub const GRANT_TTL: f64 = 20.0;
/// A game that was granted a one-shot and was away longer than this (s) has lost it.
const LAPSE_GRACE: f64 = 300.0;
/// A repeatable activator refuses a second player this long (wall s) after the first one's use.
pub const ACT_WINDOW: u64 = 5;
const MAX_KEY: usize = 120;
const MAX_DETAIL: usize = 1000;
/// Spent keys are never forgotten, except those with a respawn.
const FOREVER: u64 = 0;

/// How a class is arbitrated.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Rule {
    /// A grant, then `done`: the key is spent for `respawn` s of wall time (0: for good).
    OneShot { respawn: u64 },
    /// A grant held for at most `ttl` s between refreshes.
    Lease { ttl: f64 },
}

pub fn rule(class: &str) -> Option<Rule> {
    Some(match class {
        "take" | "quest" | "drop" | "use" => Rule::OneShot { respawn: FOREVER },
        // A repeatable activator (a lever, a button): whoever uses it first within the window wins, then it is open to all again.
        "act" => Rule::OneShot { respawn: ACT_WINDOW },
        "harvest" => Rule::OneShot { respawn: 12 * 3600 },
        "cont" | "ownc" => Rule::Lease { ttl: 45.0 },
        "own" => Rule::OneShot { respawn: FOREVER },
        "ownh" => Rule::OneShot { respawn: 12 * 3600 },
        "furn" => Rule::Lease { ttl: 300.0 },
        "mount" => Rule::Lease { ttl: 600.0 },
        _ => return None,
    })
}

/// Per-player classes: their keys are `<pid>/<key>` inside, and nothing about them is broadcast.
pub fn personal(class: &str) -> bool {
    matches!(class, "own" | "ownh" | "ownc")
}

fn pkey(pid: &str, key: &str) -> String {
    format!("{pid}/{key}")
}

/// (mq-run round 131) A runtime-created quest item (an alias the plugin fills by Create Reference to Object: MQ303's staff) has an id
/// of its own in each game, so a world pickup of one is keyed by its quest and alias, `qa:<quest hex8>:<alias>`, class `quest`.
pub fn alias_key(quest: u32, alias: i32) -> String {
    format!("qa:{quest:08X}:{alias}")
}

/// The quest and alias an `alias_key` names.
pub fn parse_alias_key(key: &str) -> Option<(u32, i32)> {
    let rest = key.strip_prefix("qa:")?;
    let (q, a) = rest.split_once(':')?;
    let quest = u32::from_str_radix(q, 16).ok().filter(|_| q.len() == 8)?;
    let alias = a.parse::<i32>().ok().filter(|&a| (0..=4096).contains(&a))?;
    Some((quest, alias))
}

/// A party member's take, as a granted result (`taken`) says it, that the story may hear as a created item's take.
#[derive(Debug, Clone, PartialEq)]
pub enum ItemTake {
    /// a world pickup of a quest alias's created item (`qa:` key)
    Alias { quest: u32, alias: i32, winner: u16 },
    /// items that left a container or a body for the winner's pack (its `done` detail: `<base hex8>:<-n>[q]` words, before `base`)
    Bases { container: u32, bases: Vec<u32>, winner: u16 },
}

/// (r893, SK_CONTAINER_THEFT) A shared container's granted takes with their counts: (the grant's key, the container, the winner,
/// [(base, how many left it)]), from the `taken` results' `done` detail (`<base hex8>:<-n>[q]` words before `base`).
pub fn container_takes(outs: &[Out]) -> Vec<(String, u32, u16, Vec<(u32, i32)>)> {
    let mut v = Vec::new();
    for o in outs.iter().filter(|o| o.name == "taken") {
        let mut it = o.payload.split(' ');
        let (Some(key), Some(winner), Some("cont")) = (it.next(), it.next().and_then(|w| w.parse::<u16>().ok()), it.next()) else { continue };
        let Some(container) = key.strip_prefix("cont:").and_then(|f| u32::from_str_radix(&f[..f.len().min(8)], 16).ok()) else { continue };
        let items = left(it);
        if !items.is_empty() {
            v.push((format!("{key} {}", o.payload), container, winner, items));
        }
    }
    v
}

/// What left a container in a `done` detail: [(base, how many)] of its `<base hex8>:<-n>[q]` words before `base`.
fn left<'a>(words: impl Iterator<Item = &'a str>) -> Vec<(u32, i32)> {
    words
        .take_while(|w| *w != "base")
        .filter_map(|w| {
            let (f, n) = w.split_once(':')?;
            let (f, n) = (u32::from_str_radix(f, 16).ok()?, n.trim_end_matches('q').parse::<i32>().ok()?);
            (f != 0 && n < 0).then_some((f, -n))
        })
        .collect()
}

/// (r950, SK_OWN_CONTAINER_THEFT) The same for a member's own copy of a container (`ownc`, PersonalLoot: what every real game asks for). Its
/// done tells nobody `taken`, so `container_takes` never saw one: build 458's server-theft-container had Bjorn's two daggers out of the shop's
/// barrel judged by no one (his engine's StealAlarm is off, the server read `cont` alone). One accepted end of a loot is one visit.
pub fn own_container_takes(looted: &[Looted]) -> Vec<(String, u32, u16, Vec<(u32, i32)>)> {
    looted
        .iter()
        .filter(|l| l.class == "ownc")
        .filter_map(|l| {
            let items = left(l.detail.split(' '));
            (!items.is_empty()).then_some((format!("{} {} {} {}", l.pid, l.key, l.seq, l.detail), l.container()?, l.who, items))
        })
        .collect()
}

/// The takes in granted results (`taken` to all): a `qa:` key, or a shared container's (`cont`) items that went out of it.
pub fn item_takes(outs: &[Out]) -> Vec<ItemTake> {
    let mut v = Vec::new();
    for o in outs.iter().filter(|o| o.name == "taken") {
        let mut it = o.payload.split(' ');
        let (Some(key), Some(winner), Some(class)) = (it.next(), it.next().and_then(|w| w.parse::<u16>().ok()), it.next()) else { continue };
        if let Some((quest, alias)) = parse_alias_key(key) {
            if class == "quest" {
                v.push(ItemTake::Alias { quest, alias, winner });
            }
            continue;
        }
        let Some(container) = key.strip_prefix("cont:").and_then(|f| u32::from_str_radix(&f[..f.len().min(8)], 16).ok()) else { continue };
        if class != "cont" {
            continue;
        }
        let mut bases = Vec::new();
        for w in it.take_while(|w| *w != "base") {
            let Some((f, n)) = w.split_once(':') else { continue };
            let n = n.trim_end_matches('q');
            if let (Ok(f), Ok(n)) = (u32::from_str_radix(f, 16), n.parse::<i32>()) {
                if f != 0 && n < 0 {
                    bases.push(f);
                }
            }
        }
        if !bases.is_empty() {
            v.push(ItemTake::Bases { container, bases, winner });
        }
    }
    v
}

#[derive(Debug, Clone, PartialEq)]
pub struct Out {
    /// None: every game; Some(id): that game.
    pub to: Option<u16>,
    pub name: &'static str,
    pub payload: String,
}

/// (r723) A loot that ended as the arbiter accepted its `done`: a shared container's lease (`cont`: the looter's copy held a quest
/// object) or a personal visit (`ownc`: it held none). Who (the game's id and its pid), the key (`cont:<form hex8>`) and what its game
/// says it took (the delta words `<base hex8>:<signed n>[q]`, the base counts dropped). The server's take of a body's created quest
/// items reads these (bodyloot.rs; behind SK_ALIAS_ITEM_LOOT until r736).
#[derive(Debug, Clone, PartialEq)]
pub struct Looted {
    pub who: u16,
    pub pid: String,
    pub key: String,
    pub class: String,
    pub detail: String,
    /// (r950) the visit's seq: two visits that took the same are two thefts
    pub seq: u64,
}

impl Looted {
    /// The looted reference (the key's form), or None for another kind of key.
    pub fn container(&self) -> Option<u32> {
        let f = self.key.strip_prefix("cont:")?;
        u32::from_str_radix(&f[..f.len().min(8)], 16).ok().filter(|&c| c != 0)
    }

    /// The bases the looter's game says left the container for its pack (a negative count).
    pub fn took(&self) -> Vec<u32> {
        self.detail
            .split_whitespace()
            .take_while(|w| *w != "base")
            .filter_map(|w| {
                let (f, n) = w.split_once(':')?;
                let n: i32 = n.trim_end_matches('q').parse().ok()?;
                u32::from_str_radix(f, 16).ok().filter(|&f| f != 0 && n < 0)
            })
            .collect()
    }
}

/// The delta words of a `done` detail, the base counts (`base ...`) dropped.
fn delta_words(detail: &str) -> String {
    detail.split_whitespace().take_while(|w| *w != "base").collect::<Vec<_>>().join(" ")
}

#[derive(Debug, Clone)]
struct Req {
    id: u16,
    pid: String,
    seq: u64,
    class: String,
    key: String,
}

#[derive(Debug, Clone, PartialEq)]
struct Spent {
    pid: String,
    id: u16,
    seq: u64,
    class: String,
    until: u64, // wall seconds; FOREVER (0) = never
}

#[derive(Debug, Clone, PartialEq)]
struct Open {
    pid: String,
    seq: u64,
    class: String,
    at: f64, // server clock when granted (a lease from before a restart is reserved from the restart)
}

#[derive(Default)]
pub struct Arbiter {
    leases: Claims,
    batch: Vec<Req>,
    spent: BTreeMap<String, Spent>,
    /// One-shot grants not yet done: the pid and seq they went to.
    open: BTreeMap<String, Open>,
    /// Lease classes: the key's class, pid and seq of the holder (for the repeat answer and `held` events).
    leased: BTreeMap<String, Open>,
    /// Open grants from before a restart: reserved for their pid until this server time.
    reserved: BTreeMap<String, (String, f64)>,
    pids: BTreeMap<u16, String>,
    /// `ownc`: the seqs granted per internal key (the latest few), so a `done` after the lease is gone is still the holder's.
    pcont: BTreeMap<String, BTreeSet<u64>>,
    /// The per-character container take record.
    pub loot: Loot,
    ledger: Option<File>,
    /// Wall clock (unix s), set by the server before each call; ledger lines and respawns use it.
    pub wall: u64,
    pub grants: u64,
    pub refusals: u64,
    pub spent_count: u64,
    pub expired: u64,
    /// (r723) Each accepted end of a loot (`take_looted`, which main.rs drains every pass; at most 256 held): the server's take of a
    /// body's created quest items on any member's loot of it (bodyloot.rs).
    looted: Vec<Looted>,
}

/// FNV-1a: the same on every machine and run (the tie-break must not depend on a hasher's random keys).
fn fnv(s: &str) -> u64 {
    s.bytes().fold(0xcbf29ce484222325, |h, b| (h ^ b as u64).wrapping_mul(0x100000001b3))
}

fn valid_key(k: &str) -> bool {
    !k.is_empty() && k.len() <= MAX_KEY && !k.contains(char::is_whitespace)
}

fn valid_pid(p: &str) -> bool {
    (8..=64).contains(&p.len()) && p.bytes().all(|c| c.is_ascii_hexdigit())
}

impl Arbiter {
    /// The ledger at `path` (replayed, then appended to); memory only with `None`. `now` is the server clock at start.
    pub fn open(path: Option<PathBuf>, now: f64) -> std::io::Result<Arbiter> {
        let mut a = Arbiter::default();
        if let Some(p) = path {
            if let Ok(f) = File::open(&p) {
                for line in BufReader::new(f).lines().map_while(Result::ok) {
                    a.replay(&line);
                }
            }
            a.ledger = Some(OpenOptions::new().create(true).append(true).open(p)?);
        }
        for (k, o) in std::mem::take(&mut a.open) {
            a.reserved.insert(k, (o.pid, now + GRANT_TTL));
        }
        Ok(a)
    }

    /// One ledger line: `<wall> grant <class> <key> <pid> <seq>` | `done <class> <key> <pid> <seq> <until>` | `free <key>`.
    fn replay(&mut self, line: &str) {
        let t: Vec<&str> = line.split_whitespace().collect();
        if t.iter().any(|w| w.rsplit_once("cont:").and_then(|(_, f)| u32::from_str_radix(f, 16).ok()).is_some_and(crate::servermade::of_this_run)) {
            return; // (r1015: a body of the last run's; its NetId is another character's now)
        }
        match t.get(1).copied() {
            Some("grant") if t.len() >= 6 => {
                if let (Some(Rule::OneShot { .. }), Ok(seq)) = (rule(t[2]), t[5].parse()) {
                    self.open.insert(t[3].to_string(), Open { pid: t[4].to_string(), seq, class: t[2].to_string(), at: 0.0 });
                } else if let (true, Ok(seq)) = (t[2] == "ownc", t[5].parse()) {
                    self.note_pcont(t[3], seq);
                }
            }
            Some("done") if t.len() >= 7 => {
                if let (Ok(seq), Ok(until)) = (t[5].parse(), t[6].parse()) {
                    self.open.remove(t[3]);
                    self.spent.insert(t[3].to_string(), Spent { pid: t[4].to_string(), id: 0, seq, class: t[2].to_string(), until });
                }
            }
            Some("free") if t.len() >= 3 => {
                self.open.remove(t[2]);
            }
            Some("own") if t.len() >= 5 => {
                if let Ok(seq) = t[4].parse() {
                    self.loot.apply(t[3], t[2], seq, &t[5..].join(" "));
                }
            }
            _ => {}
        }
    }

    fn note_pcont(&mut self, ik: &str, seq: u64) {
        if self.pcont.len() >= 50_000 && !self.pcont.contains_key(ik) {
            return;
        }
        let s = self.pcont.entry(ik.to_string()).or_default();
        s.insert(seq);
        while s.len() > 16 {
            let m = *s.iter().next().unwrap();
            s.remove(&m);
        }
    }

    /// Is the (internal or external) key one of a personal class right now?
    fn is_personal_key(&self, k: &str) -> bool {
        self.open.get(k).or(self.leased.get(k)).is_some_and(|o| personal(&o.class))
    }

    fn log(&mut self, what: &str) {
        if let Some(f) = self.ledger.as_mut() {
            let _ = writeln!(f, "{} {}", self.wall, what);
            let _ = f.flush();
        }
    }

    /// What a game that joins late must be told so it shows the same world: every one-shot key still spent, as `taken` (with no
    /// detail: a container's delta is not kept). A repeatable activator's window is too short to matter.
    pub fn snapshot(&self) -> Vec<Out> {
        self.spent
            .iter()
            .filter(|(_, s)| s.class != "act" && !personal(&s.class) && (s.until == FOREVER || s.until > self.wall))
            .map(|(k, s)| Out { to: None, name: "taken", payload: format!("{k} {} {}", s.id, s.class) })
            .collect()
    }

    pub fn spent_keys(&self) -> usize {
        self.spent.len()
    }

    pub fn is_spent(&self, key: &str) -> bool {
        self.spent.get(key).is_some_and(|s| s.until == FOREVER || s.until > self.wall)
    }

    pub fn holder(&self, key: &str, now: f64) -> Option<u16> {
        self.leases.holder(key, now)
    }

    /// (r723) The loots that ended since the last call, oldest first.
    pub fn take_looted(&mut self) -> Vec<Looted> {
        std::mem::take(&mut self.looted)
    }

    fn note_looted(&mut self, who: u16, pid: &str, key: &str, class: &str, detail: &str, seq: u64) {
        if self.looted.len() < 256 {
            self.looted.push(Looted { who, pid: pid.to_string(), key: key.to_string(), class: class.to_string(), detail: delta_words(detail), seq });
        }
    }

    /// A game's event. `req` is queued for `flush` (so a tie is broken, not arrival-ordered); the rest act at once.
    pub fn on_event(&mut self, sender: u16, name: &str, payload: &str, now: f64) -> Vec<Out> {
        let t: Vec<&str> = payload.split_whitespace().collect();
        match (name, t.as_slice()) {
            ("req", [pid, seq, class, key]) if valid_pid(pid) && valid_key(key) => {
                let Ok(seq) = seq.parse() else { return vec![] };
                self.pids.insert(sender, pid.to_string());
                self.batch.push(Req { id: sender, pid: pid.to_string(), seq, class: class.to_string(), key: key.to_string() });
                vec![]
            }
            ("done", [pid, seq, key, ..]) if valid_pid(pid) && valid_key(key) => {
                let Ok(seq) = seq.parse() else { return vec![] };
                let detail = detail_of(payload, 3);
                self.done(sender, pid, seq, key, &detail, now)
            }
            ("rel", [pid, key]) if valid_pid(pid) && valid_key(key) => {
                let ik = pkey(pid, key);
                if self.is_personal_key(&ik) {
                    // (the holder may be an older connection of the same player)
                    return match self.leases.holder(&ik, now) {
                        Some(h) => self.release(h, &ik),
                        None => vec![],
                    };
                }
                self.release(sender, key)
            }
            _ => vec![],
        }
    }

    /// Resolves the requests that arrived since the last call: the end of a server pump. Requests of one pump are a tie,
    /// ordered by a hash of (key, pid) whatever order they came in; across pumps it is receive order.
    pub fn flush(&mut self, now: f64) -> Vec<Out> {
        let mut batch = std::mem::take(&mut self.batch);
        batch.sort_by_key(|r| (fnv(&format!("{}\n{}", r.key, r.pid)), r.id, r.seq));
        let mut out = Vec::new();
        for r in batch {
            self.request(r, now, &mut out);
        }
        out
    }

    fn refuse(&mut self, r: &Req, holder: u16, why: &str, out: &mut Vec<Out>) {
        self.refusals += 1;
        out.push(Out { to: Some(r.id), name: "refuse", payload: format!("{} {} {} {}", r.seq, r.key, holder, why) });
    }

    fn request(&mut self, r: Req, now: f64, out: &mut Vec<Out>) {
        let Some(rule) = rule(&r.class) else {
            return self.refuse(&r, 0, "class", out);
        };
        let per = personal(&r.class);
        // (a personal key is the player's own: `<pid>/<key>` inside, the plain key outside)
        let ik = if per { pkey(&r.pid, &r.key) } else { r.key.clone() };
        // Spent: the winner's own repeat gets its grant back (a lost reply, a retry after a restart); anyone else is too late.
        if let Some(s) = self.spent.get(&ik).cloned() {
            if s.until == FOREVER || s.until > self.wall {
                if s.pid == r.pid && s.seq == r.seq {
                    out.push(Out { to: Some(r.id), name: "grant", payload: format!("{} {} {} again", r.seq, r.key, r.class) });
                } else if per {
                    self.refuse(&r, r.id, "mine", out); // (this character took it already: an old save, a relaunch)
                } else {
                    self.refuse(&r, s.id, "gone", out);
                }
                return;
            }
            self.spent.remove(&ik); // (a respawned plant, a new chance)
        }
        // An unfinished grant from before a restart is its pid's until it lapses.
        if let Some((pid, until)) = self.reserved.get(&ik).cloned() {
            if now >= until {
                self.reserved.remove(&ik);
            } else if pid != r.pid {
                return self.refuse(&r, 0, "busy", out);
            }
        }
        let ttl = match rule {
            Rule::OneShot { .. } => GRANT_TTL,
            Rule::Lease { ttl } => ttl,
        };
        let mut l = self.leases.lease(r.id, &ik, ttl, now);
        let mut takeover = false;
        if let (true, Lease::Held(h)) = (per, l) {
            // The same player on a newer connection (a reconnect before the old drop was seen): the old one lets go.
            takeover = self.open.get(&ik).or(self.leased.get(&ik)).is_some_and(|o| o.pid == r.pid && o.seq == r.seq);
            self.leases.release(h, &ik);
            l = self.leases.lease(r.id, &ik, ttl, now);
        }
        match l {
            Lease::Held(h) => self.refuse(&r, h, "busy", out),
            l => {
                let again = (l == Lease::Refreshed || takeover) && self.open.get(&ik).or(self.leased.get(&ik)).is_some_and(|o| o.pid == r.pid && o.seq == r.seq);
                let o = Open { pid: r.pid.clone(), seq: r.seq, class: r.class.clone(), at: now };
                if !again || (l == Lease::Granted && !takeover) {
                    self.grants += u64::from(l == Lease::Granted);
                    match rule {
                        Rule::OneShot { .. } => {
                            self.log(&format!("grant {} {} {} {}", r.class, ik, r.pid, r.seq));
                            self.open.insert(ik.clone(), o);
                        }
                        Rule::Lease { .. } => {
                            if l == Lease::Granted || per {
                                self.log(&format!("grant {} {} {} {}", r.class, ik, r.pid, r.seq));
                            }
                            if l == Lease::Granted && !per {
                                out.push(Out { to: None, name: "held", payload: format!("{} {} {}", r.key, r.id, r.class) });
                            }
                            self.leased.insert(ik.clone(), o);
                        }
                    }
                }
                if r.class == "ownc" {
                    self.note_pcont(&ik, r.seq);
                }
                self.reserved.remove(&ik);
                let max = if r.class == "ownc" { self.loot.max_words(&r.pid, &r.key) } else { String::new() };
                out.push(Out {
                    to: Some(r.id),
                    name: "grant",
                    payload: format!("{} {} {}{}{}", r.seq, r.key, r.class, if again { " again" } else { "" }, if max.is_empty() { String::new() } else { format!(" max {max}") }),
                });
            }
        }
    }

    fn done(&mut self, sender: u16, pid: &str, seq: u64, key: &str, detail: &str, now: f64) -> Vec<Out> {
        let ik = pkey(pid, key);
        let pclass = self
            .open
            .get(&ik)
            .or(self.leased.get(&ik))
            .map(|o| o.class.clone())
            .filter(|c| personal(c))
            .or_else(|| self.pcont.get(&ik).is_some_and(|s| s.contains(&seq)).then(|| "ownc".to_string()));
        if let Some(class) = pclass {
            return self.done_personal(sender, pid, seq, key, &ik, &class, detail, now);
        }
        let holder = self.leases.holder(key, now);
        // The holder's. Or the holder's again after its grant lapsed while it was away (a drop, a stall) and nobody has taken
        // the key since: its effect was applied, so it is spent for it, not given a second time. Anything else is nothing.
        let lapsed = holder.is_none() && !self.is_spent(key) && self.open.get(key).is_some_and(|o| o.pid == pid && o.seq == seq && now - o.at < LAPSE_GRACE);
        if holder != Some(sender) && !lapsed {
            return vec![]; // not the holder (late, repeated, or never granted): changes nothing
        }
        let class = self.open.get(key).or(self.leased.get(key)).map(|o| o.class.clone()).unwrap_or_default();
        let mut detail = detail.to_string();
        let mut out = Vec::new();
        match rule(&class) {
            Some(Rule::OneShot { respawn }) => {
                let until = if respawn == FOREVER { FOREVER } else { self.wall + respawn };
                self.log(&format!("done {class} {key} {pid} {seq} {until}"));
                self.open.remove(key);
                self.spent.insert(key.to_string(), Spent { pid: pid.to_string(), id: sender, seq, class: class.clone(), until });
                self.spent_count += 1;
            }
            Some(Rule::Lease { .. }) => {
                // A shared container's result that carries the holder's base counts: the holder's record keeps it (so its next
                // personal visit gets `max`), and the others are told the delta only (an old client would take base words for deltas).
                if class == "cont" {
                    if let Some(i) = detail.split_whitespace().position(|w| w == "base") {
                        if !self.loot.seen(pid, key, seq) {
                            self.log(&format!("own {key} {pid} {seq} {detail}"));
                            self.loot.apply(pid, key, seq, &detail);
                        }
                        detail = detail.split_whitespace().take(i).collect::<Vec<_>>().join(" ");
                    }
                }
                if !detail.is_empty() {
                    self.log(&format!("delta {key} {pid} {detail}")); // (a container's change, for the record)
                }
                self.log(&format!("free {key}"));
                self.leased.remove(key);
                out.push(Out { to: None, name: "free", payload: key.to_string() });
                if class == "cont" {
                    self.note_looted(sender, pid, key, &class, &detail, seq); // (r723: the end of a member's loot, for bodyloot.rs)
                }
            }
            None => return vec![],
        }
        self.leases.release(sender, key);
        out.push(Out { to: None, name: "taken", payload: format!("{key} {sender} {class}{}", if detail.is_empty() { String::new() } else { format!(" {detail}") }) });
        out
    }

    /// `done` of a personal class: from the player's pid whatever connection it comes on. Nothing is broadcast.
    #[allow(clippy::too_many_arguments)]
    fn done_personal(&mut self, sender: u16, pid: &str, seq: u64, key: &str, ik: &str, class: &str, detail: &str, now: f64) -> Vec<Out> {
        match rule(class) {
            Some(Rule::OneShot { respawn }) => {
                let holder = self.leases.holder(ik, now);
                let ok = !self.is_spent(ik) && self.open.get(ik).is_some_and(|o| o.pid == pid && o.seq == seq && (holder.is_some() || now - o.at < LAPSE_GRACE));
                if !ok {
                    return vec![];
                }
                let until = if respawn == FOREVER { FOREVER } else { self.wall + respawn };
                self.log(&format!("done {class} {ik} {pid} {seq} {until}"));
                self.open.remove(ik);
                self.spent.insert(ik.to_string(), Spent { pid: pid.to_string(), id: sender, seq, class: class.to_string(), until });
                self.spent_count += 1;
                if let Some(h) = holder {
                    self.leases.release(h, ik);
                }
            }
            Some(Rule::Lease { .. }) => {
                if self.loot.seen(pid, key, seq) || !self.pcont.get(ik).is_some_and(|s| s.contains(&seq)) {
                    return vec![]; // (recorded already, or never granted)
                }
                self.log(&format!("own {key} {pid} {seq} {detail}")); // (the ledger first, then memory)
                self.loot.apply(pid, key, seq, detail);
                if class == "ownc" {
                    self.note_looted(sender, pid, key, class, detail, seq); // (r723: the end of a member's loot, for bodyloot.rs; once per seq)
                }
                // the visit is over: let the lease go, unless a newer visit of the same character holds it
                if self.leased.get(ik).is_some_and(|o| o.seq == seq) {
                    if let Some(h) = self.leases.holder(ik, now) {
                        self.leases.release(h, ik);
                    }
                    self.leased.remove(ik);
                    self.log(&format!("free {ik}"));
                }
            }
            None => {}
        }
        vec![]
    }

    fn release(&mut self, sender: u16, key: &str) -> Vec<Out> {
        let per = self.is_personal_key(key);
        if !self.leases.release(sender, key) {
            return vec![];
        }
        self.log(&format!("free {key}"));
        self.open.remove(key);
        self.leased.remove(key);
        if per {
            return vec![];
        }
        vec![Out { to: None, name: "free", payload: key.to_string() }]
    }

    fn freed(&mut self, keys: Vec<crate::claim::Out>) -> Vec<Out> {
        keys.into_iter()
            .filter_map(|o| {
                let per = self.is_personal_key(&o.payload);
                self.log(&format!("free {}", o.payload));
                self.leased.remove(&o.payload); // (an unfinished one-shot stays in `open`: its winner may yet say done)
                self.expired += 1;
                (!per).then_some(Out { to: None, name: "free", payload: o.payload })
            })
            .collect()
    }

    /// The connection dropped but the player may come back (the grace period): the conversation, seat, container or horse it
    /// held is free at once, nobody waits on a lost connection. A one-shot grant is kept until it lapses (`GRANT_TTL`): its
    /// effect may be applied already, and the returning game says `done`.
    pub fn on_drop(&mut self, id: u16) -> Vec<Out> {
        let keys: Vec<String> = self.leases.held_by(id).into_iter().filter(|k| self.leased.contains_key(k)).collect();
        let mut out = Vec::new();
        for k in keys {
            out.extend(self.release(id, &k));
        }
        out
    }

    /// The holder left for good: what it held is free. A one-shot it finished is already spent; one it was granted and never
    /// finished is free to the next player.
    pub fn on_leave(&mut self, id: u16) -> Vec<Out> {
        self.pids.remove(&id);
        self.batch.retain(|r| r.id != id);
        for k in self.leases.held_by(id) {
            self.open.remove(&k);
        }
        let o = self.leases.on_leave(id);
        self.freed(o)
    }

    /// Grants and leases not refreshed for their time-to-live are freed; lapsed restart reservations are dropped.
    pub fn tick(&mut self, now: f64) -> Vec<Out> {
        self.reserved.retain(|_, (_, until)| now < *until);
        let o = self.leases.tick(now);
        self.freed(o)
    }
}

/// The text after the first `skip` words of `payload`, whitespace-collapsed and bounded (no newline reaches a ledger).
fn detail_of(payload: &str, skip: usize) -> String {
    let d: Vec<&str> = payload.split_whitespace().skip(skip).collect();
    let mut s = d.join(" ");
    s.truncate(MAX_DETAIL);
    s
}

#[cfg(test)]
mod tests {
    use super::*;

    const A: &str = "aaaaaaaa11111111";
    const B: &str = "bbbbbbbb22222222";
    const C: &str = "cccccccc33333333";

    fn req(a: &mut Arbiter, id: u16, pid: &str, seq: u64, class: &str, key: &str) {
        a.on_event(id, "req", &format!("{pid} {seq} {class} {key}"), 0.0);
    }
    fn winners(out: &[Out]) -> Vec<u16> {
        out.iter().filter(|o| o.name == "grant").filter_map(|o| o.to).collect()
    }
    fn refused(out: &[Out]) -> Vec<u16> {
        out.iter().filter(|o| o.name == "refuse").filter_map(|o| o.to).collect()
    }
    fn tmp(name: &str) -> PathBuf {
        let p = std::env::temp_dir().join(format!("sk-arb-{}-{}", std::process::id(), name));
        let _ = std::fs::remove_file(&p);
        p
    }

    #[test]
    fn three_at_once_one_wins_whatever_the_arrival_order() {
        let players = [(1u16, A), (2, B), (3, C)];
        let mut first = None;
        for perm in [[0, 1, 2], [0, 2, 1], [1, 0, 2], [1, 2, 0], [2, 0, 1], [2, 1, 0]] {
            let mut a = Arbiter::default();
            for &i in &perm {
                req(&mut a, players[i].0, players[i].1, 7, "take", "item:0001348A");
            }
            let out = a.flush(0.1);
            assert_eq!(winners(&out).len(), 1, "exactly one grant: {out:?}");
            assert_eq!(refused(&out).len(), 2);
            assert!(out.iter().filter(|o| o.name == "refuse").all(|o| o.payload.ends_with(" busy")));
            let w = winners(&out)[0];
            assert_eq!(*first.get_or_insert(w), w, "the same winner in every arrival order");
        }
    }

    /// (mq-run round 131) a created quest item's pickup by its quest and alias: one of three wins, and the `taken` names it; a body's
    /// loot names the bases that left it.
    #[test]
    fn a_created_items_alias_key_has_one_winner_and_its_take_is_parsed() {
        assert_eq!(alias_key(0x46EF0, 5), "qa:00046EF0:5");
        assert_eq!(parse_alias_key("qa:00046EF0:5"), Some((0x46EF0, 5)));
        assert_eq!(parse_alias_key("qa:46EF0:5"), None);
        assert_eq!(parse_alias_key("item:00046EF0"), None);
        let mut a = Arbiter::default();
        for (id, pid) in [(1u16, A), (2, B), (3, C)] {
            req(&mut a, id, pid, 2, "quest", "qa:00046EF0:5");
        }
        let o = a.flush(0.0);
        assert_eq!(winners(&o).len(), 1);
        let w = winners(&o)[0];
        let pid = [A, B, C][w as usize - 1];
        let done = a.on_event(w, "done", &format!("{pid} 2 qa:00046EF0:5"), 0.5);
        assert_eq!(item_takes(&done), vec![ItemTake::Alias { quest: 0x46EF0, alias: 5, winner: w }]);
        req(&mut a, 2, B, 3, "cont", "cont:00013B66");
        a.flush(1.0);
        let done = a.on_event(2, "done", &format!("{B} 3 cont:00013B66 0004DE5B:-1q 0000000F:-20 0001397E:2 base 0004DE5B:1"), 2.0);
        assert_eq!(item_takes(&done), vec![ItemTake::Bases { container: 0x13B66, bases: vec![0x4DE5B, 0xF], winner: 2 }]);
        // (r893) with their counts, for the theft judge
        let ct = container_takes(&done);
        assert_eq!(ct.len(), 1);
        assert_eq!((ct[0].1, ct[0].2), (0x13B66, 2));
        assert!(ct[0].3.iter().all(|&(_, n)| n > 0) && ct[0].3.iter().map(|x| x.0).collect::<Vec<_>>() == vec![0x4DE5B, 0xF], "{:?}", ct[0].3);
    }

    #[test]
    fn the_tie_does_not_always_go_to_the_same_player() {
        let mut wins = [0u32; 3];
        for n in 0..60 {
            let mut a = Arbiter::default();
            for (id, pid) in [(1u16, A), (2, B), (3, C)] {
                req(&mut a, id, pid, 1, "take", &format!("item:{n:08X}"));
            }
            wins[winners(&a.flush(0.0))[0] as usize - 1] += 1;
        }
        assert!(wins.iter().all(|&w| w >= 8), "{wins:?}");
    }

    #[test]
    fn across_pumps_it_is_first_come() {
        let mut a = Arbiter::default();
        req(&mut a, 3, C, 1, "take", "item:1");
        let o1 = a.flush(0.0);
        req(&mut a, 1, A, 1, "take", "item:1");
        let o2 = a.flush(0.005);
        assert_eq!(winners(&o1), vec![3]);
        assert_eq!(refused(&o2), vec![1]);
        assert_eq!(o2[0].payload, "1 item:1 3 busy");
    }

    #[test]
    fn done_spends_the_key_and_tells_everyone_the_winners_result() {
        let mut a = Arbiter::default();
        req(&mut a, 2, B, 4, "take", "cont:00012345:Iron");
        a.flush(0.0);
        let o = a.on_event(2, "done", &format!("{B} 4 cont:00012345:Iron 1 Iron Dagger"), 0.5);
        assert_eq!(o, vec![Out { to: None, name: "taken", payload: "cont:00012345:Iron 2 take 1 Iron Dagger".into() }]);
        assert!(a.is_spent("cont:00012345:Iron"));
        // a later request is refused gone, naming the winner; the winner's own repeat is granted again, changing nothing
        req(&mut a, 1, A, 9, "take", "cont:00012345:Iron");
        req(&mut a, 2, B, 4, "take", "cont:00012345:Iron");
        let o = a.flush(1.0);
        assert!(o.contains(&Out { to: Some(1), name: "refuse", payload: "9 cont:00012345:Iron 2 gone".into() }));
        assert!(o.contains(&Out { to: Some(2), name: "grant", payload: "4 cont:00012345:Iron take again".into() }));
        assert!(a.on_event(1, "done", &format!("{A} 9 cont:00012345:Iron"), 1.0).is_empty(), "a done from a non-holder is nothing");
        assert_eq!(a.spent_count, 1);
    }

    #[test]
    fn a_repeated_request_is_the_same_grant() {
        let mut a = Arbiter::default();
        req(&mut a, 1, A, 5, "use", "lever:0002AD21");
        let o = a.flush(0.0);
        assert_eq!(o[0].payload, "5 lever:0002AD21 use");
        req(&mut a, 1, A, 5, "use", "lever:0002AD21"); // the reply was lost: asked again
        let o = a.flush(1.0);
        assert_eq!(o[0].payload, "5 lever:0002AD21 use again");
        assert_eq!(a.grants, 1);
    }

    #[test]
    fn a_seat_is_one_at_a_time_and_released_to_the_next() {
        let mut a = Arbiter::default();
        req(&mut a, 1, A, 1, "furn", "furn:000E4532");
        req(&mut a, 2, B, 1, "furn", "furn:000E4532");
        let o = a.flush(0.0);
        assert_eq!(winners(&o).len() + refused(&o).len(), 2);
        let w = winners(&o)[0];
        let l = refused(&o)[0];
        assert!(o.iter().any(|x| x.name == "held" && x.to.is_none()), "everyone is told who holds it");
        let wp = if w == 1 { A } else { B };
        let lp = if l == 1 { A } else { B };
        // the holder refreshes (still seated); the other is still busy
        req(&mut a, w, wp, 2, "furn", "furn:000E4532");
        req(&mut a, l, lp, 2, "furn", "furn:000E4532");
        assert_eq!(refused(&a.flush(30.0)), vec![l]);
        let o = a.on_event(w, "rel", &format!("{wp} furn:000E4532"), 31.0);
        assert_eq!(o, vec![Out { to: None, name: "free", payload: "furn:000E4532".into() }]);
        req(&mut a, l, lp, 3, "furn", "furn:000E4532");
        assert_eq!(winners(&a.flush(32.0)), vec![l]);
        assert!(!a.is_spent("furn:000E4532"), "a lease is never spent");
    }

    #[test]
    fn a_lease_class_done_frees_it_and_publishes_the_detail() {
        let mut a = Arbiter::default();
        req(&mut a, 1, A, 1, "cont", "cont:000ABCDE");
        a.flush(0.0);
        let o = a.on_event(1, "done", &format!("{A} 1 cont:000ABCDE 0001348A:2 0002AAAA:1"), 5.0);
        assert!(o.contains(&Out { to: None, name: "free", payload: "cont:000ABCDE".into() }));
        assert!(o.contains(&Out { to: None, name: "taken", payload: "cont:000ABCDE 1 cont 0001348A:2 0002AAAA:1".into() }));
        req(&mut a, 2, B, 1, "cont", "cont:000ABCDE");
        assert_eq!(winners(&a.flush(6.0)), vec![2]);
    }

    #[test]
    fn a_player_who_leaves_or_goes_silent_frees_what_it_held() {
        let mut a = Arbiter::default();
        req(&mut a, 1, A, 1, "take", "item:1");
        req(&mut a, 1, A, 2, "furn", "furn:2");
        a.flush(0.0);
        let o = a.on_leave(1);
        assert_eq!(o.len(), 2);
        assert!(a.open.is_empty());
        req(&mut a, 2, B, 1, "take", "item:1");
        assert_eq!(winners(&a.flush(1.0)), vec![2], "the grant never finished: free again");
        // silent: the one-shot lapses after GRANT_TTL, the chair after its lease
        assert!(a.tick(1.0 + GRANT_TTL - 1.0).is_empty());
        assert_eq!(a.tick(1.0 + GRANT_TTL).len(), 1);
        req(&mut a, 3, C, 1, "take", "item:1");
        assert_eq!(winners(&a.flush(30.0)), vec![3]);
    }

    #[test]
    fn a_dropped_connection_frees_the_seat_but_keeps_the_grant_for_a_while_so_a_done_after_a_reconnect_is_not_doubled() {
        let mut a = Arbiter::default();
        req(&mut a, 1, A, 1, "take", "item:1");
        req(&mut a, 1, A, 2, "furn", "furn:2");
        a.flush(0.0);
        let o = a.on_drop(1);
        assert_eq!(o, vec![Out { to: None, name: "free", payload: "furn:2".into() }]);
        // the item stays A's: B is refused, and A's done (sent again after the reconnect) spends it
        req(&mut a, 2, B, 1, "take", "item:1");
        assert_eq!(refused(&a.flush(1.0)), vec![2]);
        let o = a.on_event(1, "done", &format!("{A} 1 item:1"), 2.0);
        assert_eq!(o.len(), 1);
        assert!(a.is_spent("item:1"));
        // lapsed first (A was away longer than GRANT_TTL), nobody took it: A's done still spends it, once
        req(&mut a, 1, A, 3, "take", "item:3");
        a.flush(10.0);
        a.on_drop(1);
        a.tick(10.0 + GRANT_TTL + 1.0);
        assert_eq!(a.on_event(1, "done", &format!("{A} 3 item:3"), 40.0).len(), 1);
        req(&mut a, 2, B, 2, "take", "item:3");
        assert_eq!(refused(&a.flush(41.0)), vec![2]);
        // but if B took it after the lapse, A's done is nothing: B holds it
        req(&mut a, 1, A, 4, "take", "item:4");
        a.flush(50.0);
        a.tick(50.0 + GRANT_TTL + 1.0);
        req(&mut a, 2, B, 3, "take", "item:4");
        assert_eq!(winners(&a.flush(72.0)), vec![2]);
        assert!(a.on_event(1, "done", &format!("{A} 4 item:4"), 73.0).is_empty());
    }

    #[test]
    fn a_queued_request_of_a_player_who_left_is_dropped() {
        let mut a = Arbiter::default();
        req(&mut a, 1, A, 1, "take", "item:1");
        a.on_leave(1);
        assert!(a.flush(0.0).is_empty());
    }

    #[test]
    fn a_harvested_plant_comes_back_after_its_respawn() {
        let mut a = Arbiter::default();
        a.wall = 1_000;
        req(&mut a, 1, A, 1, "harvest", "plant:0003");
        a.flush(0.0);
        a.on_event(1, "done", &format!("{A} 1 plant:0003"), 0.1);
        req(&mut a, 2, B, 1, "harvest", "plant:0003");
        assert_eq!(refused(&a.flush(1.0)), vec![2]);
        a.wall = 1_000 + 12 * 3600 + 1;
        req(&mut a, 2, B, 2, "harvest", "plant:0003");
        assert_eq!(winners(&a.flush(2.0)), vec![2]);
    }

    #[test]
    fn a_repeatable_activator_refuses_the_second_player_only_inside_its_window() {
        let mut a = Arbiter::default();
        a.wall = 500;
        req(&mut a, 1, A, 1, "act", "act:0009DC6E");
        req(&mut a, 2, B, 1, "act", "act:0009DC6E");
        let o = a.flush(0.0);
        assert_eq!((winners(&o).len(), refused(&o).len()), (1, 1));
        let w = winners(&o)[0];
        a.on_event(w, "done", &format!("{} 1 act:0009DC6E", if w == 1 { A } else { B }), 0.1);
        a.wall = 503;
        req(&mut a, 3, C, 1, "act", "act:0009DC6E");
        assert_eq!(refused(&a.flush(3.0)), vec![3], "inside the window: too late");
        a.wall = 506;
        req(&mut a, 3, C, 2, "act", "act:0009DC6E");
        assert_eq!(winners(&a.flush(6.0)), vec![3], "after it: the lever is everyone's again");
        assert!(a.snapshot().is_empty(), "a repeatable activator is not carried to a late joiner");
    }

    #[test]
    fn a_late_joiner_is_told_what_is_spent() {
        let mut a = Arbiter::default();
        req(&mut a, 2, B, 1, "take", "item:0001348A");
        req(&mut a, 2, B, 2, "furn", "furn:000E4532");
        a.flush(0.0);
        a.on_event(2, "done", &format!("{B} 1 item:0001348A"), 0.1);
        assert_eq!(a.snapshot(), vec![Out { to: None, name: "taken", payload: "item:0001348A 2 take".into() }]);
    }

    #[test]
    fn bad_requests_are_ignored_or_refused() {
        let mut a = Arbiter::default();
        a.on_event(1, "req", "short 1 take k", 0.0); // pid too short
        a.on_event(1, "req", &format!("{A} x take k"), 0.0); // seq not a number
        a.on_event(1, "req", &format!("{A} 1 take"), 0.0); // no key
        a.on_event(1, "grab", &format!("{A} 1 take k"), 0.0);
        assert!(a.flush(0.0).is_empty());
        req(&mut a, 1, A, 1, "steal", "k");
        assert_eq!(a.flush(0.0)[0].payload, "1 k 0 class");
        // talking to a person is the server's dialogue (talk.rs), not an arbitration class any more
        req(&mut a, 1, A, 2, "talk", "npc:00013BBA");
        assert_eq!(a.flush(0.1)[0].payload, "2 npc:00013BBA 0 class");
    }

    #[test]
    fn the_ledger_keeps_spent_keys_and_reserves_unfinished_grants_across_a_restart() {
        let p = tmp("ledger");
        {
            let mut a = Arbiter::open(Some(p.clone()), 0.0).unwrap();
            a.wall = 100;
            req(&mut a, 1, A, 1, "take", "item:done");
            req(&mut a, 2, B, 1, "take", "item:open");
            req(&mut a, 3, C, 1, "furn", "furn:seat");
            a.flush(0.0);
            a.on_event(1, "done", &format!("{A} 1 item:done"), 1.0);
        }
        // the server restarts: player ids are new, pids are not
        let mut a = Arbiter::open(Some(p.clone()), 0.0).unwrap();
        assert!(a.is_spent("item:done"));
        req(&mut a, 7, C, 1, "take", "item:done");
        req(&mut a, 8, B, 1, "take", "item:open"); // B's unfinished grant: B gets it again
        req(&mut a, 9, A, 1, "take", "item:open"); // and A does not
        req(&mut a, 9, A, 2, "furn", "furn:seat"); // a lease is not restored: free
        let o = a.flush(1.0);
        assert!(o.contains(&Out { to: Some(7), name: "refuse", payload: "1 item:done 0 gone".into() }));
        assert!(winners(&o).contains(&8) && winners(&o).contains(&9));
        assert!(o.iter().any(|x| x.to == Some(9) && x.name == "refuse" && x.payload.starts_with("1 item:open ") && x.payload.ends_with(" busy")), "{o:?}");
        // the reservation lapses when it was never claimed
        let mut b = Arbiter::open(Some(p.clone()), 0.0).unwrap();
        b.tick(GRANT_TTL + 1.0);
        req(&mut b, 9, A, 1, "take", "item:open");
        assert_eq!(winners(&b.flush(GRANT_TTL + 2.0)), vec![9]);
        let _ = std::fs::remove_file(&p);
    }

    #[test]
    fn a_winners_retry_after_the_restart_is_granted_again_not_a_second_time() {
        let p = tmp("retry");
        {
            let mut a = Arbiter::open(Some(p.clone()), 0.0).unwrap();
            req(&mut a, 1, A, 3, "use", "lever:1");
            a.flush(0.0);
            a.on_event(1, "done", &format!("{A} 3 lever:1"), 0.1);
        }
        let mut a = Arbiter::open(Some(p.clone()), 0.0).unwrap();
        req(&mut a, 5, A, 3, "use", "lever:1");
        assert_eq!(a.flush(0.0)[0].payload, "3 lever:1 use again");
        assert_eq!(a.grants, 0, "no second grant");
        let _ = std::fs::remove_file(&p);
    }

    #[test]
    fn a_ledger_line_never_carries_a_newline_from_a_detail() {
        let mut a = Arbiter::default();
        req(&mut a, 1, A, 1, "cont", "cont:1");
        a.flush(0.0);
        let o = a.on_event(1, "done", &format!("{A} 1 cont:1 a\nb   c"), 1.0);
        assert!(o.iter().any(|x| x.payload == "cont:1 1 cont a b c"));
    }

    // ---- personal loot (docs/design/loot.md) ----

    fn no_broadcast(o: &[Out]) -> bool {
        o.iter().all(|x| x.to.is_some() && x.name != "taken" && x.name != "held" && x.name != "free")
    }

    #[test]
    fn three_players_own_the_same_item_at_once_and_all_are_granted() {
        let mut a = Arbiter::default();
        for (id, pid) in [(1u16, A), (2, B), (3, C)] {
            req(&mut a, id, pid, 1, "own", "item:0001348A");
        }
        let o = a.flush(0.0);
        assert_eq!(winners(&o).len(), 3);
        assert!(refused(&o).is_empty());
        assert!(o.iter().all(|x| x.payload == "1 item:0001348A own"));
        assert!(no_broadcast(&o));
        for (id, pid) in [(1u16, A), (2, B), (3, C)] {
            assert!(a.on_event(id, "done", &format!("{pid} 1 item:0001348A"), 1.0).is_empty(), "no taken for a personal done");
        }
        assert!(a.snapshot().is_empty(), "personal keys are never in the late-joiner list");
    }

    #[test]
    fn a_personal_item_is_spent_for_its_player_only() {
        let mut a = Arbiter::default();
        req(&mut a, 1, A, 1, "own", "item:7");
        a.flush(0.0);
        a.on_event(1, "done", &format!("{A} 1 item:7"), 0.5);
        assert_eq!(a.spent_count, 1);
        // B still takes it, A's repeat is the same grant, A on a new seq (an old save) is `mine`
        req(&mut a, 2, B, 1, "own", "item:7");
        req(&mut a, 1, A, 1, "own", "item:7");
        req(&mut a, 1, A, 2, "own", "item:7");
        let o = a.flush(1.0);
        assert!(o.contains(&Out { to: Some(2), name: "grant", payload: "1 item:7 own".into() }));
        assert!(o.contains(&Out { to: Some(1), name: "grant", payload: "1 item:7 own again".into() }));
        assert!(o.contains(&Out { to: Some(1), name: "refuse", payload: "2 item:7 1 mine".into() }));
        assert!(a.snapshot().is_empty());
    }

    #[test]
    fn a_reconnect_takes_over_the_old_connections_personal_grant() {
        let mut a = Arbiter::default();
        req(&mut a, 1, A, 1, "own", "item:9");
        a.flush(0.0);
        // the same player on connection 5 before the old drop is seen: not busy, the same grant again
        req(&mut a, 5, A, 1, "own", "item:9");
        let o = a.flush(1.0);
        assert_eq!(o, vec![Out { to: Some(5), name: "grant", payload: "1 item:9 own again".into() }]);
        // and its done comes from the new connection
        assert!(a.on_event(5, "done", &format!("{A} 1 item:9"), 2.0).is_empty());
        req(&mut a, 6, A, 2, "own", "item:9");
        assert_eq!(a.flush(3.0)[0].payload, "2 item:9 6 mine");
        // a done from a new connection while the old still holds is accepted too
        req(&mut a, 1, A, 3, "own", "item:10");
        a.flush(4.0);
        a.on_event(8, "done", &format!("{A} 3 item:10"), 4.5);
        req(&mut a, 9, A, 4, "own", "item:10");
        assert!(a.flush(5.0)[0].payload.ends_with(" mine"));
        // a different player can never take over
        req(&mut a, 1, A, 1, "own", "item:11");
        a.flush(6.0);
        req(&mut a, 2, B, 1, "own", "item:11");
        assert_eq!(winners(&a.flush(6.1)), vec![2]);
    }

    #[test]
    fn a_personal_plant_comes_back_after_its_respawn_for_that_player() {
        let mut a = Arbiter::default();
        a.wall = 1_000;
        req(&mut a, 1, A, 1, "ownh", "plant:0003");
        req(&mut a, 2, B, 1, "ownh", "plant:0003");
        assert_eq!(winners(&a.flush(0.0)).len(), 2);
        a.on_event(1, "done", &format!("{A} 1 plant:0003"), 0.1);
        req(&mut a, 1, A, 2, "ownh", "plant:0003");
        assert!(refused(&a.flush(1.0)) == vec![1], "A took it: mine");
        a.wall = 1_000 + 12 * 3600 + 1;
        req(&mut a, 1, A, 3, "ownh", "plant:0003");
        assert_eq!(winners(&a.flush(2.0)), vec![1]);
        // B's grant was unfinished: still its own
        assert!(a.snapshot().is_empty());
    }

    #[test]
    fn personal_containers_are_granted_to_all_and_the_next_visit_carries_the_max() {
        let mut a = Arbiter::default();
        for (id, pid) in [(1u16, A), (2, B), (3, C)] {
            req(&mut a, id, pid, 1, "ownc", "cont:00012345");
        }
        let o = a.flush(0.0);
        assert_eq!(winners(&o).len(), 3);
        assert!(o.iter().all(|x| x.payload == "1 cont:00012345 ownc"));
        assert!(no_broadcast(&o));
        let o = a.on_event(1, "done", &format!("{A} 1 cont:00012345 0001348A:-3 0002AAAA:-1q base 0001348A:10 0002AAAA:1"), 5.0);
        assert!(o.is_empty(), "nothing is told to anyone");
        // (r950) and the server still learns what left it, once, for the theft: `container_takes` reads `taken` alone and saw none
        assert!(container_takes(&o).is_empty());
        let l = a.take_looted();
        let t = own_container_takes(&l);
        assert_eq!(t.iter().map(|x| (x.1, x.2, x.3.clone())).collect::<Vec<_>>(), [(0x12345, 1, vec![(0x1348A, 3), (0x2AAAA, 1)])]);
        assert!(own_container_takes(&[Looted { class: "cont".into(), ..l[0].clone() }]).is_empty(), "a shared grant's is container_takes' own");
        a.on_event(1, "done", &format!("{A} 1 cont:00012345 0001348A:-3 0002AAAA:-1q base 0001348A:10 0002AAAA:1"), 5.0);
        assert!(own_container_takes(&a.take_looted()).is_empty(), "a done sent again is no second theft");
        assert!(a.on_event(2, "done", &format!("{B} 1 cont:00012345 0001348A:-1 base 0001348A:10"), 5.0).is_empty());
        req(&mut a, 1, A, 2, "ownc", "cont:00012345");
        req(&mut a, 3, C, 2, "ownc", "cont:00012345"); // C took nothing yet: its lease is still held, refreshed with a new seq
        let o = a.flush(6.0);
        assert!(o.contains(&Out { to: Some(1), name: "grant", payload: "2 cont:00012345 ownc max 0001348A:7 0002AAAA:0".into() }), "{o:?}");
        assert!(o.contains(&Out { to: Some(3), name: "grant", payload: "2 cont:00012345 ownc".into() }), "{o:?}");
        assert!(no_broadcast(&o));
        assert!(a.snapshot().is_empty());
    }

    #[test]
    fn a_container_done_counts_once_even_repeated_or_after_the_lease_was_freed() {
        let mut a = Arbiter::default();
        req(&mut a, 1, A, 1, "ownc", "cont:5");
        a.flush(0.0);
        let d = format!("{A} 1 cont:5 0001348A:-3 base 0001348A:10");
        a.on_event(1, "done", &d, 1.0);
        a.on_event(1, "done", &d, 1.1);
        a.on_event(4, "done", &d, 1.2);
        req(&mut a, 1, A, 2, "ownc", "cont:5");
        assert!(a.flush(2.0)[0].payload.ends_with(" max 0001348A:7"));
        // the connection drops mid-visit: the lease is freed, the done that follows the reconnect is still recorded, once
        a.on_event(1, "done", &format!("{A} 2 cont:5 0001348A:-2 base 0001348A:7"), 3.0);
        req(&mut a, 1, A, 3, "ownc", "cont:5");
        a.flush(4.0);
        assert!(no_broadcast(&a.on_drop(1)));
        let d = format!("{A} 3 cont:5 0001348A:-1");
        assert!(a.on_event(7, "done", &d, 5.0).is_empty());
        assert!(a.on_event(7, "done", &d, 5.1).is_empty());
        req(&mut a, 7, A, 4, "ownc", "cont:5");
        let o = a.flush(6.0);
        assert!(o[0].payload.ends_with(" max 0001348A:4"), "{o:?}");
        // a done for a visit never granted is nothing
        a.on_event(7, "done", &format!("{A} 99 cont:5 0001348A:-4"), 7.0);
        req(&mut a, 7, A, 5, "ownc", "cont:5");
        assert!(a.flush(8.0)[0].payload.ends_with(" max 0001348A:4"));
        // another player's record is separate, and a lease held by an older connection is taken over
        req(&mut a, 2, B, 1, "ownc", "cont:5");
        assert_eq!(a.flush(9.0)[0].payload, "1 cont:5 ownc");
        req(&mut a, 8, A, 6, "ownc", "cont:5");
        assert_eq!(winners(&a.flush(10.0)), vec![8], "a reconnect is not busy");
    }

    #[test]
    fn a_shared_container_done_with_a_base_is_told_without_it_and_feeds_the_holders_record() {
        let mut a = Arbiter::default();
        req(&mut a, 1, A, 1, "cont", "cont:00AA");
        a.flush(0.0);
        let o = a.on_event(1, "done", &format!("{A} 1 cont:00AA 0001348A:-3 0002AAAA:1q base 0001348A:10"), 1.0);
        assert!(o.contains(&Out { to: None, name: "taken", payload: "cont:00AA 1 cont 0001348A:-3 0002AAAA:1q".into() }), "{o:?}");
        assert!(o.contains(&Out { to: None, name: "free", payload: "cont:00AA".into() }));
        req(&mut a, 1, A, 2, "ownc", "cont:00AA");
        assert!(a.flush(2.0)[0].payload.ends_with(" ownc max 0001348A:7"));
        // without a base it is exactly as before
        req(&mut a, 2, B, 1, "cont", "cont:00BB");
        a.flush(3.0);
        let o = a.on_event(2, "done", &format!("{B} 1 cont:00BB 0001348A:-1"), 3.5);
        assert!(o.contains(&Out { to: None, name: "taken", payload: "cont:00BB 2 cont 0001348A:-1".into() }));
        req(&mut a, 2, B, 2, "ownc", "cont:00BB");
        assert_eq!(a.flush(4.0)[0].payload, "2 cont:00BB ownc");
    }

    #[test]
    fn a_quest_item_still_has_exactly_one_winner_beside_personal_loot() {
        let mut a = Arbiter::default();
        for (id, pid) in [(1u16, A), (2, B), (3, C)] {
            req(&mut a, id, pid, 1, "quest", "item:0002B1");
            req(&mut a, id, pid, 2, "own", "item:0001");
        }
        let o = a.flush(0.0);
        assert_eq!(o.iter().filter(|x| x.name == "grant" && x.payload.ends_with(" quest")).count(), 1);
        assert_eq!(o.iter().filter(|x| x.name == "refuse").count(), 2);
        assert_eq!(o.iter().filter(|x| x.name == "grant" && x.payload.ends_with(" own")).count(), 3);
    }

    #[test]
    fn personal_keys_survive_a_restart_with_the_max_and_replay_with_long_keys() {
        let p = tmp("personal");
        let long = format!("cont:{}", "F".repeat(115)); // an external key at the limit: the internal one is 16 + 1 + 120 chars
        {
            let mut a = Arbiter::open(Some(p.clone()), 0.0).unwrap();
            a.wall = 100;
            req(&mut a, 1, A, 1, "own", "item:done");
            req(&mut a, 1, A, 2, "ownh", "plant:done");
            req(&mut a, 1, A, 3, "ownc", "cont:77");
            req(&mut a, 1, A, 4, "ownc", &long);
            req(&mut a, 2, B, 1, "own", "item:open");
            a.flush(0.0);
            a.on_event(1, "done", &format!("{A} 1 item:done"), 1.0);
            a.on_event(1, "done", &format!("{A} 2 plant:done"), 1.0);
            a.on_event(1, "done", &format!("{A} 3 cont:77 0001348A:-3 base 0001348A:10"), 1.0);
            a.on_event(1, "done", &format!("{A} 4 {long} 0001348A:-1 base 0001348A:5"), 1.0);
        }
        let mut a = Arbiter::open(Some(p.clone()), 0.0).unwrap();
        a.wall = 200;
        assert!(a.snapshot().is_empty());
        req(&mut a, 7, A, 1, "own", "item:done"); // the same grant again
        req(&mut a, 7, A, 9, "own", "item:done"); // a relaunch's new seq
        req(&mut a, 8, B, 1, "own", "item:done"); // never took it: granted
        req(&mut a, 7, A, 10, "ownh", "plant:done");
        req(&mut a, 7, A, 11, "ownc", "cont:77");
        req(&mut a, 7, A, 12, "ownc", &long);
        req(&mut a, 8, B, 2, "own", "item:open"); // B's unfinished grant is B's again
        req(&mut a, 7, A, 13, "own", "item:open"); // and A, a different player, is not blocked by it
        let o = a.flush(1.0);
        assert!(o.contains(&Out { to: Some(7), name: "grant", payload: "1 item:done own again".into() }));
        assert!(o.contains(&Out { to: Some(7), name: "refuse", payload: "9 item:done 7 mine".into() }));
        assert!(o.contains(&Out { to: Some(8), name: "grant", payload: "1 item:done own".into() }));
        assert!(o.contains(&Out { to: Some(7), name: "refuse", payload: "10 plant:done 7 mine".into() }));
        assert!(o.contains(&Out { to: Some(7), name: "grant", payload: "11 cont:77 ownc max 0001348A:7".into() }), "{o:?}");
        assert!(o.contains(&Out { to: Some(7), name: "grant", payload: format!("12 {long} ownc max 0001348A:4") }), "{o:?}");
        assert!(o.contains(&Out { to: Some(8), name: "grant", payload: "2 item:open own".into() }));
        assert!(o.contains(&Out { to: Some(7), name: "grant", payload: "13 item:open own".into() }));
        let log = std::fs::read_to_string(&p).unwrap();
        assert!(log.lines().any(|l| l.contains(" own cont:77 ") && l.ends_with("0001348A:-3 base 0001348A:10")));
        let _ = std::fs::remove_file(&p);
    }

    /// (r723) The ends of loots the arbiter accepts are kept for the server's take of a body's created quest items (bodyloot.rs): a shared
    /// container's lease and a personal visit, each once (a repeat, a resend after a reconnect, a non-holder's `done` are not), the
    /// delta words without the base counts. (r736: always; the switch's off case, nothing kept, is gone with it.)
    #[test]
    fn r723_accepted_loot_ends_are_kept_once_each_with_their_takes() {
        let mut a = Arbiter::default();
        req(&mut a, 1, A, 1, "cont", "cont:00039655"); // (A's copy holds a quest object: the shared lease)
        req(&mut a, 2, B, 1, "ownc", "cont:00039655"); // (B's holds none: its own visit)
        let o = a.flush(0.0);
        let mut w = winners(&o);
        w.sort();
        assert_eq!(w, vec![1, 2], "A's lease and B's visit: {o:?}");
        req(&mut a, 3, C, 1, "cont", "cont:00039655"); // (C's holds one too: busy behind A, a pump later)
        assert_eq!(refused(&a.flush(0.2)), vec![3]);
        a.on_event(3, "done", &format!("{C} 1 cont:00039655 00039647:-1q"), 0.5); // (not the holder: nothing)
        a.on_event(1, "done", &format!("{A} 1 cont:00039655 00039647:-1q base 00039647:1"), 1.0);
        a.on_event(1, "done", &format!("{A} 1 cont:00039655 00039647:-1q base 00039647:1"), 1.1); // (heard again)
        a.on_event(2, "done", &format!("{B} 1 cont:00039655 0000000F:-25 base 0000000F:25"), 1.2);
        a.on_event(2, "done", &format!("{B} 1 cont:00039655 0000000F:-25 base 0000000F:25"), 1.3); // (a resend after a reconnect)
        let l = a.take_looted();
        assert_eq!(l.len(), 2, "A's lease end and B's visit end, once each: {l:?}");
        assert_eq!((l[0].who, l[0].class.as_str(), l[0].detail.as_str(), l[0].container()), (1, "cont", "00039647:-1q", Some(0x0003_9655)));
        assert_eq!((l[1].who, l[1].class.as_str(), l[1].detail.as_str(), l[1].pid.as_str()), (2, "ownc", "0000000F:-25", B));
        assert_eq!(l[0].took(), vec![0x0003_9647]);
        assert!(a.take_looted().is_empty(), "drained");
    }
}
