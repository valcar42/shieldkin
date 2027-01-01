//! Campaign quest items (docs/design/campaigns.md, "Quest items belong to the campaign"): **the party carries them together.**
//! The owner, 2026-11-29: "Everyone has the quest item, they all cary it together. But be careful here, if there is an item that can
//! be used, then everyone can use it. That might be OK in some scenarios, not in other." (mq-run round 107; round 89's one-carrier
//! model, with its hand-over and leave grace, is gone.)
//!
//! **The record.** The campaign keeps every quest item it holds (`questitems.txt`, append-only, fsynced before any `want` that
//! depends on it). Every present game holds one copy of each: a game that lacks one (a late joiner, a rejoin, an old save, a game the
//! story's AddItem reached late) is told to hold it, the same catch-up path as story rewards. The count the story's scripts read
//! (GetItemCount on the player, the server's VM) is the record's, once for the party, not once per copy (main.rs keeps the VM's
//! player count in step: `adopted`).
//!
//! **Leaving is the server's, once.** The story takes it (a script's RemoveItem from the player: a hand-in, a placing) on the server
//! (`story_took`): the record is spent, ledgered, and every game is told to give its copy up at once. A copy that vanishes from one
//! game in play (its own script ran the hand-in before the server's did) waits `gone_grace` s for the server's decision: with the
//! server's story running (`story_auth`) only the story's own RemoveItem spends it, and the copy is put back after the grace (a
//! modified client throwing its copy away can't take the party's); with no story on the server the vanish is the hand-in (the rule
//! before the story ran here) and spends it for everyone. Either way, a stage of one of the item's quests accepted within the grace
//! (`quest_advanced`) means the copy went into the story (placed, planted, handed in by that game's own script): spent for everyone.
//! A spent item in a loaded save or a late report is taken back.
//!
//! **Using one** (`use`): a personal use (reading a note, a key in a door) is open to every holder. A use with a shared one-time
//! story or world effect (`ONCE`: reading the Elder Scroll at the Time-Wound) is decided here once: the first valid request wins, is
//! ledgered (`qi-used`), and every game is told who used it; any later request (another copy, a modified client, a retry after a
//! restart) is refused, so no second effect. The story's own effect of it (a stage) is idempotent on the server besides.
//!
//! **Delivery kind: a fact** (docs/design/delivery.md): a `want` is idempotent ("hold exactly 0 or 1 of this"), replayed every
//! `RESEND` s while the game's report disagrees, and again on every join, resume and load. `used` is an event with the item's id,
//! re-sent to a game that asks again.
//!
//! **Only the server gives one** (r987, `SK_QITEM_SERVER_ONLY`). A copy a game says it holds that the record neither has nor has spent
//! is not adopted, whoever reports it: the item came in with that player's save, or from that game's engine alone. It is taken back, as
//! another campaign's is: at once from a loaded save, after `gone_grace` s in play (the server's own grant of the take the game has just
//! made may be a moment behind it). An item the server's story gave each player for their own (grants.rs' ledger: `given`) is left alone.
//! A server with no story gives no quest item, so there a copy is just an item, as in a realm: neither adopted nor taken.
//!
//! ModEvents in `shieldkin.qitem`, answered here and never relayed:
//!   game -> server  inv "<pid> <load|live> [<form>@<campaign tag|->@<aliases|->]..."   (server form ids; aliases as econ's meta)
//!                   use "<pid> <form>"                                a holder uses it (for a ONCE item: asks to be the one)
//!   server -> game  camp "<tag>"                                     the campaign a held quest item is tagged with in the game's save
//!                   want "<form> <0|1> <gen> <aliases|-> <why>"      why: party | spent | foreign | realm
//!                   used "<form> <pid|-> <ok|once|refused>"          ok: a personal use; once: <pid>'s is the party's one use
//!                                                                    (to every game); refused: not held, or already used (to the asker)
use std::collections::{BTreeMap, BTreeSet};
use std::io::Write;
use std::path::PathBuf;

pub const NS: &str = "shieldkin.qitem";
/// A copy gone from one game during play waits this long (s) for the server's own decision (the story's RemoveItem).
pub const GONE_GRACE: f64 = 10.0;
/// An unmatched `want` is sent again after this long (s).
pub const RESEND: f64 = 4.0;
const MAX_ENTRIES: usize = 64;
const MAX_RECORDS: usize = 4096;

/// Quest items whose use has a shared one-time story or world effect, decided once by the server (docs/design/campaigns.md §4a, the
/// usable-items table). Every other quest item's use is personal and open to every holder.
pub const ONCE: &[(u32, &str)] = &[
    (0x0002D513, "Elder Scroll (Dragon): read at the Time-Wound, MQ206 (ElderScrollScript.OnEquipped)"),
];

pub fn once_use(form: u32) -> bool {
    ONCE.iter().any(|&(f, _)| f == form)
}

#[derive(Debug, Clone, PartialEq)]
pub struct Out {
    pub to: u16,
    pub name: &'static str,
    pub payload: String,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Rec {
    pub gen: u64,
    pub meta: String,
    /// The pid whose use was the party's one use (ONCE items).
    pub used: Option<String>,
    /// A copy vanished from this pid's game in play at this time: waiting for the server's decision.
    missing: Option<(String, f64)>,
}

#[derive(Debug, Default)]
struct Pres {
    pid: String,
    held: BTreeSet<u32>,
    reported: bool,
}

pub struct QuestItems {
    /// `--no-quest-share` (old name `--no-quest-carry`): reports are ignored and nothing is sent.
    pub on: bool,
    /// The server runs the story (`--story`): only its RemoveItem spends an item; a copy vanishing from one game is put back.
    pub story_auth: bool,
    realm: bool,
    tag: String,
    recs: BTreeMap<u32, Rec>,
    gone: BTreeSet<u32>,
    present: BTreeMap<u16, Pres>,
    sent: BTreeMap<(u16, u32), (i32, u64, f64)>,
    file: Option<PathBuf>,
    pub gone_grace: f64,
    pub log: Vec<String>,
    /// Records made or spent since the last drain, for the story's VM count (form, 1 held | 0 spent).
    pub adopted: Vec<(u32, i32)>,
    pub strips: u64,
    pub refused: u64,
    census: String,
    /// (round 270) duplicate copies seen in a census and taken back
    pub dups: u64,
    /// (r551) items whose first source was a game's `inv` report, not the server's own decision (the class's shrinking count; r987: none
    /// with `server_only`)
    pub first_from_report: u64,
    /// (r987) `server_only()`, read once when the record is opened
    pub server_only: bool,
    /// (r987) the item bases the story gave each player for their own (grants.rs `item_bases`; main.rs keeps it): never taken back
    pub given: BTreeSet<u32>,
    /// (r987) copies in a game (session, form) that no record of the server's explains, and when each was first reported
    unrecorded: BTreeMap<(u16, u32), f64>,
    /// (r987) such copies refused, so far
    pub not_adopted: u64,
}

/// (r987, 12-23) `SK_QITEM_SERVER_ONLY` (default on): a quest item is the party's by the server's own decision alone (the story's
/// AddItem, a granted take, a loot off a body). 0: as before r987, a game's `inv` report of an item the record does not know made it
/// the whole party's (`first_from_report`): one player's save decided shared state.
pub fn server_only() -> bool {
    std::env::var("SK_QITEM_SERVER_ONLY").map_or(true, |v| v != "0")
}

/// (mq-run round 270) `SK_QITEM_COUNTS` (default on): a census's counts are read and a duplicate copy is taken back; 0: counts ignored.
pub fn counts_on() -> bool {
    std::env::var("SK_QITEM_COUNTS").map_or(true, |v| v != "0")
}

/// (r551) `SK_QITEM_SERVER_RECORDS` (default on): the server records a quest item the party gains by its own decision, at that moment:
/// the story's AddItem of a quest object on the player (DA04 20's sphere and lexicon, `story_gave`) and a granted take of a placed
/// quest item (the Elder Scroll in the Tower of Mzark, `story_take`). 0: as before r551, the record first learns those from a game's
/// `inv` report. A game's report that is still the first source is counted (`first_from_report`) and logged
/// `questitems: first learned from a game's report: <item>`.
pub fn server_records_on() -> bool {
    std::env::var("SK_QITEM_SERVER_RECORDS").map_or(true, |v| v != "0")
}

/// Whether an item the story gives the player (as its script names it: `item`, a base or a reference; `base`, its base) is a quest
/// item the party carries: the same test that keeps it out of the story grants (grants.rs `quest_object`), so no item falls between.
pub fn story_item(item: u32, base: u32) -> bool {
    crate::grants::quest_object(item) || crate::grants::quest_object(base)
}

/// (r551) The story's own AddItem / RemoveItem calls on the player (an outcome of the server's VM: story.rs `Outcome.calls`), read
/// into the record: a quest item taken is spent once (`story_took`), one given is the party's at once (`story_gave`). Returns whether
/// one was spent, and the `want`s for every present game.
pub fn story_calls(q: &mut QuestItems, st: &crate::story::Story, calls: &[crate::story::Call], now: f64) -> (bool, Vec<Out>) {
    let (mut took, mut o) = (false, Vec::new());
    for c in calls {
        if c.target != crate::papyrus::model::PLAYER_REF {
            continue;
        }
        let Some(crate::net::CmdArg::Form(item, _)) = c.args.first() else { continue };
        let base = st.base_of(*item);
        let m = c.native.rsplit('.').next().unwrap_or("").to_ascii_lowercase();
        if m == "removeitem" {
            took |= q.story_took(base) || (base != *item && q.story_took(*item));
        } else if m == "additem" {
            // (r966) a reward made from a leveled list (MQ104 160's Jarl's weapon, alias 59 from LVLI 000F8A49) is a gift, the grants'
            // (main.rs `reward_grants`): no inventory ever holds a list, so as a quest item every census found it missing and asked again
            if crate::grants::server_only() && st.base_type(*item) == Some("LVLI") {
                continue;
            }
            let meta = st.item_alias(*item).map(|(qu, a)| format!("q:{qu:08X}/{a}")).unwrap_or_default();
            o.extend(q.story_gave(*item, base, &meta, now).1);
        }
    }
    (took, o)
}

/// (r551) A granted take of the placed or created reference `item` by a party member (main.rs `send_arb`, after story.rs `taken`):
/// a quest item is the party's at that moment (`server_took`), whatever any game reports later.
pub fn story_take(q: &mut QuestItems, st: &crate::story::Story, item: u32, now: f64) -> Vec<Out> {
    let base = st.base_of(item);
    // (r987) ... or the item of a running quest's Quest Object alias, not only the main quest's table (`story_item`): before, the party
    // had such a take from the winner's report alone
    if !server_records_on() || !(story_item(item, base) || server_only() && st.quest_object_alias(item)) {
        return Vec::new();
    }
    let meta = st.item_alias(item).map(|(qu, a)| format!("q:{qu:08X}/{a}")).unwrap_or_default();
    q.server_took(base, &meta, now).1
}

fn hex(s: &str) -> Option<u32> {
    (s.len() == 8).then(|| u32::from_str_radix(s, 16).ok()).flatten()
}

fn valid_pid(p: &str) -> bool {
    (8..=64).contains(&p.len()) && p.bytes().all(|c| c.is_ascii_hexdigit())
}

/// The campaign's name as a tag that fits one word of a report (no spaces, no '@').
pub fn tag_of(name: &str) -> String {
    let t: String = name.chars().take(48).map(|c| if c.is_whitespace() || c == '@' || c.is_control() { '_' } else { c }).collect();
    if t.is_empty() {
        "-".into()
    } else {
        t
    }
}

fn short(p: &str) -> &str {
    &p[..p.len().min(8)]
}

impl QuestItems {
    /// The record from `path` (none: in memory only). `realm`: no story here; every campaign's quest item brought in is taken back.
    /// Round 89's lines (`qi <form> <gen> <carrier> <owed> <meta> <prev>`) are read as held by the party.
    pub fn open(campaign: &str, path: Option<PathBuf>, realm: bool) -> QuestItems {
        let mut q = QuestItems {
            on: true,
            story_auth: false,
            realm,
            tag: tag_of(campaign),
            recs: BTreeMap::new(),
            gone: BTreeSet::new(),
            present: BTreeMap::new(),
            sent: BTreeMap::new(),
            file: path.clone(),
            gone_grace: GONE_GRACE,
            log: Vec::new(),
            adopted: Vec::new(),
            strips: 0,
            refused: 0,
            census: String::new(),
            dups: 0,
            first_from_report: 0,
            server_only: server_only(),
            given: BTreeSet::new(),
            unrecorded: BTreeMap::new(),
            not_adopted: 0,
        };
        if let Some(text) = path.and_then(|p| std::fs::read_to_string(p).ok()) {
            for line in text.lines() {
                let t: Vec<&str> = line.split_whitespace().collect();
                let (form, gen, meta) = match t[..] {
                    ["qs", form, gen, meta] | ["qi", form, gen, _, _, meta, _] => (hex(form), gen.parse::<u64>().ok(), meta),
                    ["qi-gone", form, _gen] => {
                        if let Some(form) = hex(form) {
                            q.recs.remove(&form);
                            q.gone.insert(form);
                        }
                        continue;
                    }
                    ["qi-used", form, pid] => {
                        if let Some(r) = hex(form).and_then(|f| q.recs.get_mut(&f)) {
                            r.used = Some(pid.to_string());
                        }
                        continue;
                    }
                    _ => continue,
                };
                if let (Some(form), Some(gen)) = (form, gen) {
                    let meta = if meta == "-" { String::new() } else { meta.to_string() };
                    let used = q.recs.get(&form).and_then(|r| r.used.clone());
                    q.recs.insert(form, Rec { gen, meta, used, missing: None });
                    q.gone.remove(&form);
                }
            }
        }
        q
    }

    pub fn len(&self) -> usize {
        self.recs.len()
    }

    pub fn is_empty(&self) -> bool {
        self.recs.is_empty()
    }

    pub fn record(&self, form: u32) -> Option<&Rec> {
        self.recs.get(&form)
    }

    /// Every item the party holds (main.rs seeds the story's player count from these at a start: `set_party_item`).
    pub fn held(&self) -> Vec<u32> {
        self.recs.keys().copied().collect()
    }

    pub fn is_gone(&self, form: u32) -> bool {
        self.gone.contains(&form)
    }

    /// The party holds it (the count the story's GetItemCount on the player reads: 1 for the party, whatever the copies).
    pub fn party_count(&self, form: u32) -> i32 {
        self.recs.contains_key(&form) as i32
    }

    /// (round 270) Whether game `id`'s last census holds `form`.
    pub fn holds(&self, id: u16, form: u32) -> bool {
        self.present.get(&id).is_some_and(|p| p.reported && p.held.contains(&form))
    }

    /// How many present games' last reports hold `form` (the party's live copies: every member's, by design).
    pub fn copies(&self, form: u32) -> usize {
        self.present.values().filter(|p| p.reported && p.held.contains(&form)).count()
    }

    /// Per item, how many present games hold their copy, when that changed since the last call: `<form> holds <n>/<present>
    /// [used <pid8>]` per item, and `<form> spent, <n> copies left` for a spent item still in a game.
    pub fn census_changed(&mut self) -> Option<String> {
        let here = self.present.values().filter(|p| p.reported).count();
        let mut line: Vec<String> = self
            .recs
            .iter()
            .map(|(&f, r)| {
                let used = r.used.as_deref().map(|u| format!(" used {}", short(u))).unwrap_or_default();
                format!("{f:08X} holds {}/{here}{used}", self.copies(f))
            })
            .collect();
        for &f in &self.gone {
            let n = self.copies(f);
            if n > 0 {
                line.push(format!("{f:08X} spent, {n} copies left"));
            }
        }
        let line = line.join("; ");
        (line != self.census).then(|| {
            self.census = line.clone();
            line
        })
    }

    fn write(&self, line: &str) {
        if let Some(p) = &self.file {
            if let Ok(mut f) = std::fs::OpenOptions::new().create(true).append(true).open(p) {
                let _ = writeln!(f, "{line}");
                let _ = f.sync_data();
            }
        }
    }

    fn save(&mut self, form: u32) {
        if let Some(r) = self.recs.get(&form) {
            let meta = if r.meta.is_empty() { "-" } else { r.meta.as_str() };
            let line = format!("qs {form:08X} {} {meta}", r.gen);
            self.write(&line);
        }
    }

    fn adopt(&mut self, form: u32, meta: &str, why: &str) {
        if self.recs.contains_key(&form) || self.recs.len() >= MAX_RECORDS {
            return;
        }
        self.recs.insert(form, Rec { gen: 1, meta: meta.to_string(), used: None, missing: None });
        self.gone.remove(&form);
        self.save(form);
        self.adopted.push((form, 1));
        self.log.push(format!("qitem: {form:08X} is the party's ({why}): every member holds a copy"));
    }

    fn spend(&mut self, form: u32, why: &str) {
        if let Some(r) = self.recs.remove(&form) {
            self.gone.insert(form);
            self.write(&format!("qi-gone {form:08X} {}", r.gen + 1));
            self.adopted.push((form, 0));
            self.log.push(format!("qitem: {form:08X} spent ({why}): every copy goes"));
            // (every present game is asked at once, not on the next tick)
            for (_, (_, g, at)) in self.sent.iter_mut().filter(|((_, f), _)| *f == form) {
                *g = 0;
                *at = f64::NEG_INFINITY;
            }
        }
    }

    /// One `want` to `id`, unless the same (n, gen) went less than RESEND ago (`force`: always).
    fn want(&mut self, o: &mut Vec<Out>, id: u16, form: u32, n: i32, why: &str, now: f64, force: bool) {
        let (gen, meta) = self.recs.get(&form).map_or((0, String::new()), |r| (r.gen, r.meta.clone()));
        if !force && self.sent.get(&(id, form)).is_some_and(|&(sn, sg, at)| sn == n && sg == gen && now - at < RESEND) {
            return;
        }
        self.sent.insert((id, form), (n, gen, now));
        let meta = if meta.is_empty() { "-".to_string() } else { meta };
        o.push(Out { to: id, name: "want", payload: format!("{form:08X} {n} {gen} {meta} {why}") });
    }

    /// What `id`'s game must change to match the record, as `want`s: every held item it lacks (unless a copy is waiting on the
    /// server's decision), and every spent one it still has.
    fn reconcile(&mut self, id: u16, now: f64, force: bool, o: &mut Vec<Out>) {
        let Some(p) = self.present.get(&id).filter(|p| p.reported) else { return };
        let held = p.held.clone();
        let owed: Vec<u32> = self.recs.iter().filter(|(f, r)| !held.contains(f) && r.missing.is_none()).map(|(&f, _)| f).collect();
        for form in owed {
            self.want(o, id, form, 1, "party", now, force);
        }
        for form in held {
            if self.recs.contains_key(&form) {
                self.unrecorded.remove(&(id, form)); // (r987: the server's own decision came)
            } else if self.gone.contains(&form) {
                self.want(o, id, form, 0, "spent", now, force);
            } else if self.story_auth && !self.given.contains(&form) && self.unrecorded.get(&(id, form)).is_some_and(|&at| now - at >= self.gone_grace) {
                self.want(o, id, form, 0, "foreign", now, force);
            }
        }
    }

    /// A game's event at `now` (unix s).
    pub fn on_event(&mut self, id: u16, name: &str, payload: &str, now: f64) -> Vec<Out> {
        let mut o = Vec::new();
        if !self.on {
            return o;
        }
        match name {
            "inv" => self.on_inv(id, payload, now, &mut o),
            "use" => self.on_use(id, payload, &mut o),
            _ => {}
        }
        o
    }

    fn on_inv(&mut self, id: u16, payload: &str, now: f64, o: &mut Vec<Out>) {
        let t: Vec<&str> = payload.split_whitespace().collect();
        let (Some(&pid), Some(&mode)) = (t.first(), t.get(1)) else { return };
        if !valid_pid(pid) || !matches!(mode, "load" | "live") || t.len() - 2 > MAX_ENTRIES {
            return;
        }
        let load = mode == "load";
        // a game is known by its pid; a new session of the same pid replaces an old one
        self.present.retain(|&k, p| k == id || p.pid != pid);
        let first = !self.present.get(&id).is_some_and(|p| p.reported);
        let before: BTreeSet<u32> = self.present.get(&id).map(|p| p.held.clone()).unwrap_or_default();
        if first {
            o.push(Out { to: id, name: "camp", payload: if self.realm { "-".into() } else { self.tag.clone() } });
        }
        let mut held = BTreeSet::new();
        let mut dups: Vec<(u32, u32)> = Vec::new();
        for e in &t[2..] {
            let mut w = e.splitn(4, '@');
            let (Some(form), camp, meta) = (w.next().and_then(hex), w.next().unwrap_or("-"), w.next().unwrap_or("-")) else { continue };
            // (mq-run round 270) the count (`@<n>`, client QuestItemCounts); absent: an older game's report, one copy assumed
            let count: u32 = w.next().and_then(|n| n.parse().ok()).unwrap_or(1);
            if count > 1 {
                dups.push((form, count));
            }
            if form == 0 {
                continue;
            }
            held.insert(form);
            let tagged = camp != "-" && !camp.is_empty();
            if self.realm {
                // a realm has no story: a campaign's quest item can't be carried into it (an untagged one is just an item here)
                if tagged {
                    self.strips += 1;
                    self.log.push(format!("qitem: {form:08X} of campaign {camp} brought into the realm by {}: taken back", short(pid)));
                    self.want(o, id, form, 0, "realm", now, true);
                }
                continue;
            }
            if tagged && camp != self.tag {
                // another campaign's quest item: it stays with that campaign
                self.strips += 1;
                self.log.push(format!("qitem: {form:08X} of campaign {camp} brought into {} by {}: not this campaign's; taken back here", self.tag, short(pid)));
                self.want(o, id, form, 0, "foreign", now, true);
                continue;
            }
            let meta = if meta == "-" { "" } else { meta };
            if let Some(r) = self.recs.get_mut(&form) {
                if r.missing.as_ref().is_some_and(|(p, _)| p == pid) {
                    r.missing = None; // (its copy is back: a reload, or the vanish was a moment's)
                }
                if !meta.is_empty() && r.meta != meta {
                    r.meta = meta.to_string();
                    self.save(form);
                }
            } else if self.gone.contains(&form) {
                // the story took it: an old save's copy, or a game that has not applied the spend yet
                if load || !before.contains(&form) {
                    self.strips += 1;
                    self.log.push(format!("qitem: {form:08X} in {}'s game was already handed in: taken back", short(pid)));
                }
            } else if self.server_only {
                self.unrecorded_copy(id, pid, form, load, now);
            } else {
                self.first_from_report += 1;
                self.log.push(format!("questitems: first learned from a game's report: {form:08X}"));
                self.adopt(form, meta, &format!("first seen in {}'s game", short(pid)));
            }
        }
        // a copy this game had and lost in play: the server decides (the story's RemoveItem spends it; see `tick`)
        if !load {
            for &form in before.difference(&held) {
                if let Some(r) = self.recs.get_mut(&form) {
                    if r.missing.is_none() {
                        r.missing = Some((pid.to_string(), now));
                        self.log.push(format!("qitem: {form:08X} gone from {}'s game in play: waiting for the story's decision", short(pid)));
                    }
                }
            }
        }
        // (round 270) a member holding more than one copy of a party quest item: a divergence (every member holds exactly one); the
        // extra is taken back by the same `want` path (`want <form> 1 .. dup`: the game keeps one)
        if counts_on() {
            for (form, n) in dups {
                if self.recs.contains_key(&form) {
                    self.dups += 1;
                    self.log.push(format!("divergence: qitem {form:08X} held x{n} in {}'s game (the party's rule: one copy each): the extra taken back", short(pid)));
                    self.want(o, id, form, 1, "dup", now, true);
                }
            }
        }
        self.unrecorded.retain(|&(k, f), _| k != id || held.contains(&f)); // (gone from that game: nothing to take)
        let p = self.present.entry(id).or_default();
        p.pid = pid.to_string();
        p.held = held;
        p.reported = true;
        if load {
            self.sent.retain(|(k, _), _| *k != id);
        }
        self.reconcile(id, now, load || first, o);
    }

    /// (r987) Game `id` holds `form`, which the record neither has nor has spent. Never adopted; `reconcile` takes it back when its time
    /// is up (a loaded save's: now), unless the server's record has it by then.
    fn unrecorded_copy(&mut self, id: u16, pid: &str, form: u32, load: bool, now: f64) {
        let first = !self.unrecorded.contains_key(&(id, form));
        let mine = self.given.contains(&form);
        let at = self.unrecorded.entry((id, form)).or_insert(now);
        if load {
            *at = f64::NEG_INFINITY;
        }
        if first {
            let what = if mine {
                "the story gave it to each player: that player's own"
            } else if !self.story_auth {
                "no story here: just an item, that player's own"
            } else if load {
                "taken back"
            } else {
                "taken back unless the server's own take of it comes"
            };
            self.not_adopted += (!mine && self.story_auth) as u64;
            self.log.push(format!("questitems: {form:08X} in {}'s game is not the party's (no server record gave it): not adopted; {what} (SK_QITEM_SERVER_ONLY)", short(pid)));
        }
    }

    fn on_use(&mut self, id: u16, payload: &str, o: &mut Vec<Out>) {
        let t: Vec<&str> = payload.split_whitespace().collect();
        let (Some(&pid), Some(form)) = (t.first(), t.get(1).and_then(|f| hex(f))) else { return };
        // (only the game the pid is in may use its copy)
        if self.realm || !self.present.get(&id).is_some_and(|p| p.reported && p.pid == pid) {
            return;
        }
        let Some(r) = self.recs.get_mut(&form) else {
            self.refused += 1;
            self.log.push(format!("qitem: {form:08X} use by {} refused: the party does not hold it", short(pid)));
            o.push(Out { to: id, name: "used", payload: format!("{form:08X} - refused") });
            return;
        };
        if !once_use(form) {
            o.push(Out { to: id, name: "used", payload: format!("{form:08X} - ok") });
            return;
        }
        match r.used.clone() {
            Some(w) if w == pid => o.push(Out { to: id, name: "used", payload: format!("{form:08X} {w} once") }), // (a retry: the same answer)
            Some(w) => {
                self.refused += 1;
                self.log.push(format!("qitem: {form:08X} use by {} refused: {} used it for the party already", short(pid), short(&w)));
                o.push(Out { to: id, name: "used", payload: format!("{form:08X} {w} refused") });
            }
            None => {
                r.used = Some(pid.to_string());
                self.write(&format!("qi-used {form:08X} {pid}"));
                self.log.push(format!("qitem: {form:08X} used by {} for the party (first valid use: the one effect)", short(pid)));
                let ids: Vec<u16> = self.present.iter().filter(|(_, p)| p.reported).map(|(&k, _)| k).collect();
                for k in ids {
                    o.push(Out { to: k, name: "used", payload: format!("{form:08X} {pid} once") });
                }
            }
        }
    }

    /// A game left (a drop or a quit). Nothing moves: every member holds their own copy.
    pub fn on_leave(&mut self, id: u16, _now: f64) {
        self.present.remove(&id);
        self.sent.retain(|(k, _), _| *k != id);
        self.unrecorded.retain(|(k, _), _| *k != id);
    }

    /// The story's own AddItem to the player (the server's VM) of `item` as its script names it (a base, or a reference: DA04 20's
    /// created sphere FD......), whose base is `base`. A spent item given again is the party's again. (r551) A quest item
    /// (`story_item`) is the party's at that moment, by the server's own decision (`SK_QITEM_SERVER_RECORDS`): recorded once, and
    /// every present game told to hold a copy (`server_took`'s path); a late joiner on its first report. Before r551 the record learnt
    /// it from the first game's report. Returns whether it became the party's now.
    pub fn story_gave(&mut self, item: u32, base: u32, meta: &str, now: f64) -> (bool, Vec<Out>) {
        if !self.on || self.realm {
            return (false, Vec::new());
        }
        if self.gone.remove(&base) {
            self.log.push(format!("qitem: {base:08X} given again by the story"));
        }
        if !server_records_on() || !story_item(item, base) {
            return (false, Vec::new());
        }
        self.take_in(base, meta, "the story gave it (the server's VM)", now, false)
    }

    /// (mq-run round 131) The server granted a party member's take of a quest item the story made at run time (a created alias's item:
    /// MQ303's staff, `meta` `q:<quest>/<alias>`): the party's from now on, so every present game is told to hold a copy at once (the
    /// losers too, without waiting for the winner's report), and a late joiner or a rejoin on the next report. Once: an item already
    /// held, or spent, is left as it is (a second grant, a retry). Returns whether it became the party's.
    pub fn server_took(&mut self, form: u32, meta: &str, now: f64) -> (bool, Vec<Out>) {
        self.take_in(form, meta, "the server granted a member's take", now, true)
    }

    /// `all`: every present game is reconciled in full (`server_took`, as before r551); else only `form` is asked of the games that
    /// lack it (`story_gave`: one fragment gives several items, each asked once).
    fn take_in(&mut self, form: u32, meta: &str, why: &str, now: f64, all: bool) -> (bool, Vec<Out>) {
        let mut o = Vec::new();
        if !self.on || self.realm || form == 0 || self.recs.contains_key(&form) || self.gone.contains(&form) {
            return (false, o);
        }
        self.adopt(form, meta, why);
        let ids: Vec<u16> = self.present.iter().filter(|(_, p)| all || (p.reported && !p.held.contains(&form))).map(|(&k, _)| k).collect();
        for id in ids {
            if all {
                self.reconcile(id, now, true, &mut o);
            } else {
                self.want(&mut o, id, form, 1, "party", now, true);
            }
        }
        (self.recs.contains_key(&form), o)
    }

    /// The story's own RemoveItem of `form` from the player (a hand-in, a placing): spent, once, for every copy. Returns whether it
    /// was a quest item the party held.
    pub fn story_took(&mut self, form: u32) -> bool {
        if !self.on || self.realm || !self.recs.contains_key(&form) {
            return false;
        }
        self.spend(form, "the story took it");
        true
    }

    /// A stage of `quest` was accepted (ledgered): a copy of one of its quest items that vanished from a game in play within the grace
    /// went into the story (placed in a container, planted, handed in by that game's own script: TG00's ring in Brand-Shei's
    /// strongbox), so it is spent for everyone, once. Returns the items spent.
    pub fn quest_advanced(&mut self, quest: u32, now: f64) -> Vec<u32> {
        if !self.on || self.realm {
            return Vec::new();
        }
        let tag = format!("q:{quest:08X}/");
        let due: Vec<u32> = self.recs.iter().filter(|(_, r)| r.missing.is_some() && r.meta.contains(&tag)).map(|(&f, _)| f).collect();
        for &f in &due {
            let pid = self.recs[&f].missing.as_ref().map(|(p, _)| short(p).to_string()).unwrap_or_default();
            self.spend(f, &format!("gone from {pid}'s game as its quest {quest:08X} moved on: it went into the story"));
        }
        due
    }

    /// Every ~second: copies gone from a game wait for the server's decision; unmatched wants are resent.
    pub fn tick(&mut self, now: f64, _host: u16) -> Vec<Out> {
        let mut o = Vec::new();
        if !self.on || self.realm {
            return o;
        }
        let due: Vec<(u32, String)> = self
            .recs
            .iter()
            .filter_map(|(&f, r)| r.missing.as_ref().filter(|(_, at)| now - at >= self.gone_grace).map(|(p, _)| (f, p.clone())))
            .collect();
        for (f, pid) in due {
            if self.story_auth {
                // the story did not take it: the copy went some other way (a modified client, a console): put back, nobody loses it
                if let Some(r) = self.recs.get_mut(&f) {
                    r.missing = None;
                }
                self.log.push(format!("qitem: {f:08X} gone from {}'s game but the story did not take it: given back", short(&pid)));
            } else {
                self.spend(f, &format!("gone from {}'s game in play, no story on the server: handed in", short(&pid)));
            }
        }
        let ids: Vec<u16> = self.present.keys().copied().collect();
        for id in ids {
            self.reconcile(id, now, false, &mut o);
        }
        o
    }
}

/// (r984) How near a member must stand to the one whose pocket it puts a quest item in: the pickpocket's own reach.
pub const PLANT_REACH: f32 = crate::pickpocket::REACH;

/// Is the member (`me`) at the holder (`at`, the server's own place of it)? No place for either: no.
pub fn plant_in_reach(me: Option<(u32, [f32; 3])>, at: Option<(u32, [f32; 3])>) -> bool {
    let (Some((s, a)), Some((hs, b))) = (me, at) else { return false };
    s == hs && (0..3).map(|k| (a[k] - b[k]).powi(2)).sum::<f32>() <= PLANT_REACH * PLANT_REACH
}

#[cfg(test)]
mod plant_tests {
    use super::*;

    #[test]
    fn a_plant_is_taken_only_from_a_member_at_the_holder() {
        let at = Some((0x3C, [100.0, 0.0, 0.0]));
        assert!(plant_in_reach(Some((0x3C, [300.0, 0.0, 0.0])), at));
        assert!(!plant_in_reach(Some((0x3C, [600.0, 0.0, 0.0])), at), "across the square");
        assert!(!plant_in_reach(Some((0x1A26F, [100.0, 0.0, 0.0])), at), "another space");
        assert!(!plant_in_reach(None, at) && !plant_in_reach(at, None), "no place, no plant");
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const A: &str = "aaaaaaaaaaaaaaa1";
    const B: &str = "bbbbbbbbbbbbbbb2";
    const C: &str = "ccccccccccccccc3";
    const STONE: u32 = 0x0002BB2F; // (any quest object stands in)
    const SCROLL: u32 = 0x0002D513; // the Elder Scroll (Dragon): a ONCE item
    const META: &str = "q:000D0800/18";

    fn tmpfile(tag: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("sk-qitem-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        d.join("questitems.txt")
    }

    fn inv(q: &mut QuestItems, id: u16, pid: &str, mode: &str, items: &[&str], now: f64) -> Vec<Out> {
        q.on_event(id, "inv", &format!("{pid} {mode} {}", items.join(" ")), now)
    }

    fn it(form: u32, camp: &str) -> String {
        format!("{form:08X}@{camp}@{META}")
    }

    fn wants(o: &[Out]) -> Vec<(u16, i32, String)> {
        let mut v: Vec<(u16, i32, String)> = o
            .iter()
            .filter(|x| x.name == "want")
            .map(|x| {
                let w: Vec<&str> = x.payload.split_whitespace().collect();
                (x.to, w[1].parse().unwrap(), w[4].to_string())
            })
            .collect();
        v.sort();
        v
    }

    fn used(o: &[Out]) -> Vec<(u16, String)> {
        o.iter().filter(|x| x.name == "used").map(|x| (x.to, x.payload.clone())).collect()
    }

    /// (r987) The server makes `form` the party's (its grant of a member's take): what the tests' first report of it did before. Its
    /// `want`s are dropped, and the time is far enough back that the next one is not a resend.
    fn grants(q: &mut QuestItems, form: u32, now: f64) {
        assert!(q.server_took(form, META, now - RESEND).0);
    }

    /// Three games here, holding nothing.
    fn party(q: &mut QuestItems, now: f64) {
        inv(q, 1, A, "load", &[], now);
        inv(q, 2, B, "load", &[], now);
        inv(q, 3, C, "load", &[], now);
    }

    #[test]
    fn the_story_gives_one_and_every_member_holds_a_copy_the_count_is_once() {
        let mut q = QuestItems::open("c", None, false);
        party(&mut q, 0.0);
        // A picked it up (one winner; its game shows it before the server's grant came): then the party has it; B and C are owed their
        // copies at once, A nothing
        assert!(wants(&inv(&mut q, 1, A, "live", &[&it(STONE, "-")], 0.9)).is_empty() && q.adopted.is_empty(), "a report makes nothing the party's");
        grants(&mut q, STONE, 1.0);
        assert_eq!(q.adopted, vec![(STONE, 1)], "the story's count: once");
        let o = q.tick(1.5, 1);
        assert_eq!(wants(&o), vec![(2, 1, "party".into()), (3, 1, "party".into())]);
        assert!(o.iter().all(|x| x.payload.contains(META)), "the aliases go with every copy");
        inv(&mut q, 2, B, "live", &[&it(STONE, "c")], 2.0);
        inv(&mut q, 3, C, "live", &[&it(STONE, "c")], 2.0);
        assert_eq!(q.copies(STONE), 3);
        assert_eq!(q.party_count(STONE), 1, "GetItemCount for the party is 1, not 3");
        assert!(wants(&q.tick(100.0, 1)).is_empty());
        // the story's AddItem reached every game (Route::Everyone): three copies, nothing taken back
        let mut q = QuestItems::open("c", None, false);
        party(&mut q, 0.0);
        grants(&mut q, STONE, 1.0);
        for (id, p) in [(1, A), (2, B), (3, C)] {
            q.present.get_mut(&id).unwrap().held.insert(STONE);
            assert!(wants(&inv(&mut q, id, p, "live", &[&it(STONE, "-")], 1.0)).is_empty());
        }
        assert_eq!((q.copies(STONE), q.adopted.len(), q.strips), (3, 1, 0));
    }

    #[test]
    fn a_hand_in_by_the_story_takes_every_copy_once() {
        let mut q = QuestItems::open("c", None, false);
        q.story_auth = true;
        party(&mut q, 0.0);
        grants(&mut q, STONE, 1.0);
        for (id, p) in [(1, A), (2, B), (3, C)] {
            inv(&mut q, id, p, "live", &[&it(STONE, "c")], 1.0);
        }
        q.adopted.clear();
        assert!(q.story_took(STONE));
        assert!(!q.story_took(STONE), "a second hand-in (a lagging copy) is no second effect");
        assert_eq!(q.adopted, vec![(STONE, 0)]);
        let o = q.tick(2.0, 1);
        assert_eq!(wants(&o), vec![(1, 0, "spent".into()), (2, 0, "spent".into()), (3, 0, "spent".into())]);
        // a lagging live report still holding it is not adopted again
        assert!(wants(&inv(&mut q, 2, B, "live", &[&it(STONE, "c")], 2.5)).is_empty(), "(asked already, within RESEND)");
        assert!(q.record(STONE).is_none() && q.is_gone(STONE));
        for (id, p) in [(1, A), (2, B), (3, C)] {
            inv(&mut q, id, p, "live", &[], 3.0);
        }
        assert_eq!(q.copies(STONE), 0);
        assert!(q.tick(100.0, 1).is_empty());
        // an old save with it: taken back
        assert_eq!(wants(&inv(&mut q, 4, A, "load", &[&it(STONE, "c")], 200.0)), vec![(4, 0, "spent".into())]);
        // the story gives the same base again: the party's again
        q.story_gave(STONE, STONE, "", 300.0);
        grants(&mut q, STONE, 300.0); // (STONE is not in the main quest's table: its give is the grant's; before r987 B's report was)
        assert!(q.record(STONE).is_some());
    }

    /// (r551) The story's own AddItem of a quest object (DA04 20: the attunement sphere, a created alias's FD reference) is the
    /// party's at that moment, by the server: recorded once (no game report needed), every present game told to hold a copy, kept
    /// over a restart, given to a late joiner on its first report; a second give is nothing. An item a game reports first is counted.
    #[test]
    fn the_story_gives_a_quest_object_and_the_server_records_it_without_any_report() {
        const SPHERE: u32 = 0x0003_532C;
        let f = tmpfile("gave");
        let mut q = QuestItems::open("c", Some(f.clone()), false);
        q.story_auth = true;
        inv(&mut q, 1, A, "load", &[], 0.0);
        inv(&mut q, 2, B, "load", &[], 0.0);
        let (made, o) = q.story_gave(0xFD00_0000, SPHERE, "q:0002D512/21", 1.0);
        assert!(made && q.record(SPHERE).is_some(), "the server's record holds it with no game's report");
        assert_eq!(q.adopted, vec![(SPHERE, 1)], "the story's count: once");
        assert_eq!(wants(&o), vec![(1, 1, "party".into()), (2, 1, "party".into())], "every present game is told at once");
        assert_eq!(q.first_from_report, 0);
        // the games' engines then report it: nothing new, no second record
        inv(&mut q, 1, A, "live", &[&format!("{SPHERE:08X}@c@q:0002D512/21")], 2.0);
        let (again, o) = q.story_gave(0xFD00_0000, SPHERE, "q:0002D512/21", 3.0);
        assert!(!again && o.is_empty(), "a second give is nothing");
        assert_eq!((q.first_from_report, q.adopted.len()), (0, 1));
        // a restart: the record holds it; a late joiner's first report is told to hold it
        let mut r = QuestItems::open("c", Some(f.clone()), false);
        assert_eq!(r.held(), vec![SPHERE]);
        let o = inv(&mut r, 3, C, "load", &[], 10.0);
        assert_eq!(wants(&o), vec![(3, 1, "party".into())], "a late joiner holds it too");
        let (again, _) = r.story_gave(SPHERE, SPHERE, "-", 11.0);
        assert!(!again, "given again after the restart: still once");
        let lines = std::fs::read_to_string(&f).unwrap();
        assert_eq!(lines.lines().filter(|l| l.starts_with("qs 0003532C")).count(), 1, "one record line, exactly once:\n{lines}");
        // not a quest object (gold, a reward): no record here (it is a story grant, grants.rs)
        assert!(!r.story_gave(0xF, 0xF, "", 12.0).0 && r.record(0xF).is_none());
        // an item a game's report is the first source of: counted, the class's shrinking count (r987: with SK_QITEM_SERVER_ONLY=0 only)
        inv(&mut r, 3, C, "live", &[&it(STONE, "c")], 12.5);
        assert!(r.first_from_report == 0 && r.record(STONE).is_none());
        r.server_only = false;
        inv(&mut r, 3, C, "live", &[&it(STONE, "c")], 13.0);
        assert_eq!(r.first_from_report, 1);
        assert!(r.log.iter().any(|l| l == "questitems: first learned from a game's report: 0002BB2F"));
        let _ = std::fs::remove_dir_all(f.parent().unwrap());
    }

    #[test]
    fn a_copy_gone_from_one_game_waits_for_the_story_and_is_put_back_if_the_story_did_not_take_it() {
        let mut q = QuestItems::open("c", None, false);
        q.story_auth = true;
        party(&mut q, 0.0);
        grants(&mut q, STONE, 1.0);
        for (id, p) in [(1, A), (2, B), (3, C)] {
            inv(&mut q, id, p, "live", &[&it(STONE, "c")], 1.0);
        }
        // B's game loses it in play (a modified client throws it away): nobody else loses theirs, B is not re-given at once
        inv(&mut q, 2, B, "live", &[], 5.0);
        assert!(wants(&q.tick(5.0 + GONE_GRACE - 1.0, 1)).is_empty());
        let o = q.tick(5.0 + GONE_GRACE, 1);
        assert_eq!(wants(&o), vec![(2, 1, "party".into())], "put back, only for B");
        assert!(q.record(STONE).is_some());
        // within the grace the story's RemoveItem came: spent for everyone
        inv(&mut q, 2, B, "live", &[&it(STONE, "c")], 20.0);
        inv(&mut q, 1, A, "live", &[], 30.0); // (A's game ran the hand-in a moment before the server's)
        q.story_took(STONE);
        assert_eq!(wants(&q.tick(31.0, 1)), vec![(2, 0, "spent".into()), (3, 0, "spent".into())]);
    }

    #[test]
    fn with_no_story_on_the_server_a_copy_gone_in_play_is_the_hand_in_for_everyone() {
        let mut q = QuestItems::open("c", None, false);
        party(&mut q, 0.0);
        grants(&mut q, STONE, 1.0);
        for (id, p) in [(1, A), (2, B), (3, C)] {
            inv(&mut q, id, p, "live", &[&it(STONE, "c")], 1.0);
        }
        inv(&mut q, 1, A, "live", &[], 5.0);
        inv(&mut q, 3, C, "live", &[], 5.5); // (C handed it in too, at once: still one spend)
        assert!(q.record(STONE).is_some());
        let o = q.tick(5.0 + GONE_GRACE, 1);
        assert_eq!(wants(&o), vec![(2, 0, "spent".into())]);
        assert!(q.is_gone(STONE));
        assert_eq!(q.log.iter().filter(|l| l.contains("spent")).count(), 1, "one decision");
    }

    #[test]
    fn a_late_joiner_and_an_old_save_get_their_copy_nothing_moves_when_someone_leaves() {
        let f = tmpfile("late");
        {
            let mut q = QuestItems::open("c", Some(f.clone()), false);
            inv(&mut q, 1, A, "live", &[&it(STONE, "-")], 0.0);
            grants(&mut q, STONE, 0.1);
            inv(&mut q, 2, B, "load", &[], 0.5);
            q.on_leave(1, 10.0);
            assert_eq!(wants(&q.tick(1000.0, 2)), vec![(2, 1, "party".into())]);
        }
        // a restart: the record survives; C joins late and is owed a copy; A's old save lacking it is owed one too
        let mut q = QuestItems::open("c", Some(f.clone()), false);
        assert_eq!(q.party_count(STONE), 1);
        assert_eq!(wants(&inv(&mut q, 3, C, "load", &[], 2000.0)), vec![(3, 1, "party".into())]);
        assert_eq!(wants(&inv(&mut q, 1, A, "load", &[], 2001.0)), vec![(1, 1, "party".into())]);
        // a live report from C before it applied the want is not a hand-in (it never had it)
        inv(&mut q, 3, C, "live", &[], 2002.0);
        assert!(q.record(STONE).unwrap().missing.is_none());
        assert_eq!(wants(&q.tick(2001.0 + RESEND, 1)), vec![(1, 1, "party".into()), (3, 1, "party".into())]);
    }

    #[test]
    fn a_copy_placed_in_one_game_is_spent_for_everyone_when_its_quest_moves_on() {
        let mut q = QuestItems::open("c", None, false);
        q.story_auth = true;
        party(&mut q, 0.0);
        grants(&mut q, STONE, 1.0);
        for (id, p) in [(1, A), (2, B), (3, C)] {
            inv(&mut q, id, p, "live", &[&it(STONE, "c")], 1.0);
        }
        assert!(q.quest_advanced(0x000D0800, -100.0).is_empty(), "nothing vanished: a stage alone spends nothing");
        inv(&mut q, 3, C, "live", &[], 5.0); // C planted it
        assert!(q.quest_advanced(0x0002610C, 5.5).is_empty(), "another quest's stage");
        assert_eq!(q.quest_advanced(0x000D0800, 5.5), vec![STONE]);
        assert!(q.quest_advanced(0x000D0800, 5.6).is_empty(), "once");
        assert_eq!(wants(&q.tick(6.0, 1)), vec![(1, 0, "spent".into()), (2, 0, "spent".into())]);
    }

    /// (round 131) the server granted a member's take of a created quest item (MQ303's staff): every present game is told at once, a
    /// second grant is nothing, a late joiner is told on its first report.
    #[test]
    fn a_granted_take_of_a_created_item_is_the_partys_at_once_and_once() {
        let mut q = QuestItems::open("c", None, false);
        q.story_auth = true;
        inv(&mut q, 1, A, "load", &[], 0.0);
        inv(&mut q, 2, B, "load", &[], 0.0);
        let (made, o) = q.server_took(STONE, "q:00046EF0/5", 1.0);
        assert!(made);
        assert_eq!(wants(&o), vec![(1, 1, "party".into()), (2, 1, "party".into())]);
        assert_eq!(q.party_count(STONE), 1);
        assert_eq!(q.record(STONE).map(|r| r.meta.clone()), Some("q:00046EF0/5".into()));
        let (again, o) = q.server_took(STONE, "q:00046EF0/5", 1.5);
        assert!(!again && o.is_empty(), "once");
        assert_eq!(wants(&inv(&mut q, 3, C, "load", &[], 2.0)), vec![(3, 1, "party".into())], "the late joiner");
        assert!(q.story_took(STONE));
        let (after, _) = q.server_took(STONE, "q:00046EF0/5", 3.0);
        assert!(!after, "a spent one is not made the party's again by a late grant");
    }

    /// (round 132) MQ303 240: the server's own OpenPortal takes the staff (its RemoveItem from the player: `story_took`), so a game's
    /// copy that its own fragment of the stage took just after the server's stage waits for that decision, as any vanish (round 131's
    /// "gone just after a stage" spend is gone: it let one game's vanish spend the party's item).
    #[test]
    fn a_copy_gone_just_after_its_quest_moved_on_waits_for_the_storys_take() {
        let mut q = QuestItems::open("c", None, false);
        q.story_auth = true;
        party(&mut q, 0.0);
        grants(&mut q, STONE, 1.0);
        for (id, p) in [(1, A), (2, B), (3, C)] {
            inv(&mut q, id, p, "live", &[&it(STONE, "c")], 1.0);
        }
        assert!(q.quest_advanced(0x000D0800, 2.0).is_empty(), "nothing vanished yet");
        inv(&mut q, 2, B, "live", &[], 3.0); // B's own fragment took it
        assert!(!q.is_gone(STONE) && q.party_count(STONE) == 1, "a vanish alone spends nothing");
        assert!(q.story_took(STONE), "the server's own RemoveItem spends it");
        assert!(q.is_gone(STONE) && q.party_count(STONE) == 0);
        let mut w = wants(&q.tick(4.0, 1));
        w.sort();
        assert_eq!(w, vec![(1, 0, "spent".into()), (3, 0, "spent".into())], "every other copy is taken");
        assert!(!q.story_took(STONE), "once");
    }

    #[test]
    fn a_once_item_used_by_three_at_once_has_one_effect_through_a_restart() {
        let f = tmpfile("once");
        let mut q = QuestItems::open("c", Some(f.clone()), false);
        party(&mut q, 0.0);
        grants(&mut q, SCROLL, 1.0);
        for (id, p) in [(1, A), (2, B), (3, C)] {
            inv(&mut q, id, p, "live", &[&it(SCROLL, "c")], 1.0);
        }
        let first = q.on_event(2, "use", &format!("{B} {SCROLL:08X}"), 5.0);
        assert_eq!(used(&first).len(), 3, "every game is told B's is the party's one use");
        assert!(used(&first).iter().all(|(_, p)| p == &format!("{SCROLL:08X} {B} once")));
        assert_eq!(used(&q.on_event(1, "use", &format!("{A} {SCROLL:08X}"), 5.0)), vec![(1, format!("{SCROLL:08X} {B} refused"))]);
        assert_eq!(used(&q.on_event(3, "use", &format!("{C} {SCROLL:08X}"), 5.0)), vec![(3, format!("{SCROLL:08X} {B} refused"))]);
        assert_eq!(used(&q.on_event(2, "use", &format!("{B} {SCROLL:08X}"), 6.0)), vec![(2, format!("{SCROLL:08X} {B} once"))], "a retry: the same answer, to B only");
        // a game asking for another pid is ignored; a personal item's use is open to everyone
        assert!(q.on_event(1, "use", &format!("{C} {SCROLL:08X}"), 6.0).is_empty());
        grants(&mut q, STONE, 7.0);
        inv(&mut q, 1, A, "live", &[&it(SCROLL, "c"), &it(STONE, "c")], 7.0);
        assert_eq!(used(&q.on_event(1, "use", &format!("{A} {STONE:08X}"), 8.0)), vec![(1, format!("{STONE:08X} - ok"))]);
        assert_eq!(used(&q.on_event(2, "use", &format!("{B} {STONE:08X}"), 8.0)), vec![(2, format!("{STONE:08X} - ok"))], "personal: open to every member");
        drop(q);
        let mut q = QuestItems::open("c", Some(f.clone()), false);
        assert_eq!(q.record(SCROLL).unwrap().used.as_deref(), Some(B), "the one use survives a restart");
        inv(&mut q, 1, A, "load", &[&it(SCROLL, "c")], 100.0);
        assert_eq!(used(&q.on_event(1, "use", &format!("{A} {SCROLL:08X}"), 101.0)), vec![(1, format!("{SCROLL:08X} {B} refused"))]);
        assert!(q.refused >= 1);
    }

    #[test]
    fn a_use_of_an_item_the_party_does_not_hold_is_refused() {
        let mut q = QuestItems::open("c", None, false);
        party(&mut q, 0.0);
        assert_eq!(used(&q.on_event(1, "use", &format!("{A} {SCROLL:08X}"), 1.0)), vec![(1, format!("{SCROLL:08X} - refused"))]);
        assert_eq!(q.refused, 1);
    }

    #[test]
    fn round_89s_record_is_read_as_held_by_the_party() {
        let f = tmpfile("r89");
        std::fs::write(&f, format!("qi {STONE:08X} 3 {A} 0 {META} -\nqi 000E5DA3 1 {B} 1 - -\nqi-gone 000E5DA3 2\n")).unwrap();
        let mut q = QuestItems::open("c", Some(f), false);
        assert_eq!((q.len(), q.record(STONE).unwrap().meta.as_str()), (1, META));
        assert!(q.is_gone(0x000E5DA3));
        assert_eq!(wants(&inv(&mut q, 2, B, "load", &[], 0.0)), vec![(2, 1, "party".into())], "B was not the carrier: a copy anyway");
    }

    #[test]
    fn another_campaigns_item_is_never_adopted_and_a_realm_takes_campaign_items_back() {
        let mut q = QuestItems::open("Second Run", None, false);
        let o = inv(&mut q, 1, A, "load", &[&it(STONE, "First_Run")], 0.0);
        assert_eq!(o[0], Out { to: 1, name: "camp", payload: "Second_Run".into() });
        assert_eq!(wants(&o), vec![(1, 0, "foreign".into())]);
        assert!(q.record(STONE).is_none());
        let mut r = QuestItems::open("", None, true);
        assert_eq!(wants(&inv(&mut r, 1, A, "load", &[&it(STONE, "First_Run"), "0001397D@-@-"], 0.0)), vec![(1, 0, "realm".into())]);
        assert!(r.is_empty() && r.tick(1000.0, 1).is_empty());
        assert!(r.on_event(1, "use", &format!("{A} {STONE:08X}"), 1.0).is_empty());
    }

    #[test]
    fn r270_a_duplicate_copy_is_seen_by_its_count_and_taken_back_to_one() {
        let mut q = QuestItems::open("Camp", None, false);
        q.story_auth = true;
        let a = "aaaaaaaaaaaaaaaa";
        grants(&mut q, 0xB5178, 0.5); // (r987: the server's grant of the take, before r987 this census itself)
        let o = inv(&mut q, 1, a, "load", &["000B5178@-@-@1"], 1.0);
        assert!(wants(&o).is_empty(), "one copy: nothing to do");
        let o = inv(&mut q, 1, a, "live", &["000B5178@-@-@2"], 2.0);
        assert_eq!(wants(&o), vec![(1, 1, "dup".to_string())], "two copies: hold exactly one");
        assert!(q.log.iter().any(|l| l.starts_with("divergence: qitem 000B5178 held x2")));
        let o = inv(&mut q, 1, a, "live", &["000B5178@-@-@2"], 2.5);
        assert_eq!(wants(&o).len(), 1, "still two: asked again (a fact, resent until the report matches)");
        let o = inv(&mut q, 1, a, "live", &["000B5178@-@-@1"], 3.0);
        assert!(wants(&o).is_empty(), "back to one");
        assert_eq!(q.dups, 2);
        let o = inv(&mut q, 1, a, "live", &["000B5178@-@-"], 4.0);
        assert!(wants(&o).is_empty(), "an older game's report (no count) is one copy");
    }

    /// (r987, SK_QITEM_SERVER_ONLY) A plain save's quest item (no campaign's tag), or one that game made: never the party's. A loaded
    /// one is taken back at once; one in play waits the grace for the server's own grant, and is taken back when none comes. No other
    /// game is told anything, no count reaches the story, no line the record's file. Off (the case that shows the class): adopted.
    #[test]
    fn r987_a_copy_the_server_did_not_give_is_never_the_partys() {
        let f = tmpfile("r987");
        for tag in ["-", "c"] {
            // (its own game may have tagged it with this campaign since: the tag is that game's word too)
            let mut q = QuestItems::open("c", Some(f.clone()), false);
            assert!(q.server_only, "on by default");
            q.story_auth = true;
            inv(&mut q, 2, B, "load", &[], 0.0);
            let o = inv(&mut q, 1, A, "load", &[&it(STONE, tag)], 1.0);
            assert_eq!(wants(&o), vec![(1, 0, "foreign".into())], "taken back from the one game that has it, at once");
            // (a fact: asked again until that game's report agrees)
            assert_eq!(wants(&q.tick(1.0 + RESEND, 1)), vec![(1, 0, "foreign".into())]);
            inv(&mut q, 1, A, "live", &[], 6.0);
            assert!(q.tick(100.0, 1).is_empty());
            // in play: the grace, then taken back
            assert!(wants(&inv(&mut q, 2, B, "live", &[&it(STONE, tag)], 200.0)).is_empty());
            assert!(q.tick(200.0 + GONE_GRACE - 1.0, 1).is_empty());
            assert_eq!(wants(&q.tick(200.0 + GONE_GRACE, 1)), vec![(2, 0, "foreign".into())]);
            assert!(q.record(STONE).is_none() && q.adopted.is_empty() && q.party_count(STONE) == 0, "nothing is the party's");
            assert_eq!((q.first_from_report, q.not_adopted, f.exists()), (0, 2, false), "counted, and no line in the record's file");
            assert_eq!(used(&q.on_event(1, "use", &format!("{A} {STONE:08X}"), 201.0)), vec![(1, format!("{STONE:08X} - refused"))]);
        }
        // the server's grant comes within the grace: the party's, the winner keeps its copy, the other is given one
        let mut q = QuestItems::open("c", None, false);
        q.story_auth = true;
        inv(&mut q, 2, B, "load", &[], 0.0);
        inv(&mut q, 1, A, "live", &[&it(STONE, "-")], 1.0);
        let (made, o) = q.server_took(STONE, META, 3.0);
        assert!(made && wants(&o) == vec![(2, 1, "party".into())], "{o:?}");
        assert!(wants(&q.tick(100.0, 1)).iter().all(|w| w.0 == 2), "never taken from the winner");
        // off: one player's save decides for the whole party
        let mut q = QuestItems::open("c", None, false);
        (q.server_only, q.story_auth) = (false, true);
        inv(&mut q, 2, B, "load", &[], 0.0);
        inv(&mut q, 1, A, "load", &[&it(STONE, "-")], 1.0);
        assert_eq!((q.first_from_report, wants(&q.tick(1.5, 1))), (1, vec![(2, 1, "party".into())]));
        assert!(q.log.iter().any(|l| l == "questitems: first learned from a game's report: 0002BB2F"));
        let _ = std::fs::remove_dir_all(f.parent().unwrap());
    }

    /// (r987) What the story gave each player for their own (the grants' ledger) is theirs, though their game counts it a quest object;
    /// and a server with no story, which gives none, neither adopts nor takes a copy.
    #[test]
    fn r987_a_granted_item_and_a_storyless_servers_are_left_alone() {
        const KEY: u32 = 0x0009_90DF; // (MQ106's key: the script's AddItem, a grant)
        let mut q = QuestItems::open("c", None, false);
        q.story_auth = true;
        q.given.insert(KEY);
        assert!(wants(&inv(&mut q, 1, A, "load", &[&it(KEY, "-")], 1.0)).is_empty() && wants(&q.tick(500.0, 1)).is_empty());
        let mut q = QuestItems::open("c", None, false);
        assert!(wants(&inv(&mut q, 1, A, "load", &[&it(STONE, "-")], 1.0)).is_empty() && wants(&q.tick(500.0, 1)).is_empty());
        assert!(q.record(STONE).is_none() && q.not_adopted == 0);
    }

    #[test]
    fn off_it_does_nothing_and_junk_is_ignored() {
        let mut q = QuestItems::open("c", None, false);
        q.on = false;
        assert!(inv(&mut q, 1, A, "live", &[&it(STONE, "c")], 0.0).is_empty() && q.is_empty());
        assert!(!q.story_took(STONE));
        let mut q = QuestItems::open("c", None, false);
        assert!(q.on_event(1, "inv", "nothex live 0002BB2F@c@-", 0.0).is_empty());
        assert!(q.on_event(1, "inv", &format!("{A} sideways"), 0.0).is_empty());
        inv(&mut q, 1, A, "live", &["zz@c@-", "00000000@c@-"], 0.0);
        assert!(q.is_empty());
        assert!(q.on_event(1, "use", "junk", 0.0).is_empty());
    }
}
