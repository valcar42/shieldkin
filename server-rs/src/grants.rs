//! Story grants (docs/design/campaigns.md, slices 1 and 2): what a story quest gives "the player" is given to every player
//! of the campaign, exactly once, including the ones who weren't there.
//!
//! - **Capture.** The story authority (today the host's game; later the server's Papyrus runtime, which will call
//!   [`Grants::capture`] itself) reports each effect a running story quest had on its player: items and gold (a removal is a
//!   negative count), shout words, dragon souls, spells, perks, faction ranks, map markers. Only the authority may; each
//!   grant is keyed by (quest, stage, gseq), so a retry is the same grant and never a second one. A grant gets the campaign's
//!   next number `n` (ledger order) and is written to the campaign ledger (`grant ...`) before it is acknowledged.
//! - **Delivery** follows the economy's and Errand Skip's pattern: a per-player record (`grant-paid <pid> <n>`) says which
//!   grants a player's game has applied. What is owed is replayed on the player's heartbeat (every 10 s) until `ack`, and
//!   after a rejoin or a server restart (it is in the ledger). The authority's own game already applied what it captured, so
//!   that is recorded as paid for its pid.
//! - **Catch-up.** When a game says `ready` (it is in the world), it is sent every grant it has not been paid, in ledger
//!   order (a newcomer too: full catch-up), then the recap. Catch-up is a seam for rejoin travel: it runs on `ready`, which
//!   the game sends before the party moves it.
//! - **Old saves.** A game's applied grants live in its co-save, with the inventory they went into. On every load it reports
//!   them (`loaded`); a grant the ledger counted as paid but the save lacks is owed again (the item went away with the save),
//!   and one the save has but the ledger doesn't (a crash between applying and acknowledging) is recorded as paid.
//!
//! ModEvents in `shieldkin.grants`, answered here and never relayed (every payload starts with the sender's `pid`):
//!   game -> server  hello     "<pid>"                    which campaign is this? (a game keys the grants it holds by it)
//!                   capture   "<pid> <gseq> <quest> <stage> <kind> <scope> <args...>"   (authority only)
//!                   ready     "<pid>"                    in the world: catch up
//!                   tick      "<pid>"                    heartbeat: replays what is owed
//!                   ack       "<pid> <ranges>"           grants applied here ("3-5,8"): (r994) seen in the player's hands a frame later;
//!                                                      one that did not land is left out, stays owed and is replayed
//!                   loaded    "<pid> <campaign> <ranges|->"   a save was loaded: the grants it holds
//!                   reconciled "<pid> <checked> <fixed> <detail>"   the check after catch-up (logged)
//!   server -> game  grant     "<campaign> <n> <quest> <stage> <kind> <scope> <args...>"
//!                   recap     "<campaign> <count> <quests> <kinds>"   (quests: names, comma-separated; kinds: kind:count,...)
//!                   caught-up "<campaign> <count>"          the catch-up is over
//!                   captured  "<gseq> <n> <campaign>" | refused "<gseq> <why>"
//!                   campaign  "<campaign>"                  the answer to `hello`
//!
//! Kinds and their args (form ids are the server's numbering; the games map them):
//!   item <form> <±count> (gold is 0000000F)   word <form> <teach|unlock>   shout <form>   souls <±n>   spell <form>
//!   perk <form>   faction <form> <rank, -1 removes>   map <form>
//! Scope: shouts, souls, spells, perks, items and gold are the character's (kept in every campaign); factions and map markers
//! belong to the campaign (campaigns.md §2). The server fixes the scope by kind.

use crate::errands::{dec, enc};
use std::collections::{BTreeMap, BTreeSet};
use std::fs::OpenOptions;
use std::io::Write;
use std::path::PathBuf;

pub const NS: &str = "shieldkin.grants";
/// The `stage` of a server grant keyed by a victim (`give`): a dragon's soul. Never a story stage.
pub const SOUL_STAGE: u16 = 0xFFFF;
/// An owed grant is sent again after this long without an `ack`.
const REPLAY_GAP: f64 = 10.0;

#[derive(Debug, PartialEq, Eq, Clone)]
pub struct Reply {
    pub to: u16, // a session id
    pub name: &'static str,
    pub payload: String,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Grant {
    pub n: u64,
    pub quest: u32,
    pub stage: u16,
    pub gseq: u64,
    pub kind: String,
    pub scope: &'static str,
    pub args: String,
    /// for one player only (its pid): a server's grant that is not the story's (a random dragon's soul belongs to whoever was there,
    /// campaigns.md section 4); None: every player of the campaign
    pub to: Option<String>,
}

#[derive(Default)]
pub struct Grants {
    campaign: String,
    path: Option<PathBuf>,
    list: Vec<Grant>,                    // ledger order; list[i].n == i + 1
    keys: BTreeMap<(u32, u16, u64), u64>, // (quest, stage, gseq) -> n
    paid: BTreeMap<String, BTreeSet<u64>>, // pid -> grants its game has applied
    sent_at: BTreeMap<(u16, u64), f64>,  // (session, n) -> when we last sent it
    pids: BTreeMap<u16, String>,         // session -> pid
    live: BTreeSet<u16>,                 // sessions whose game is in the world (said `ready` or `tick`): pushed grants as they are captured
    pub log: Vec<String>,                // lines for the server's log, drained by the caller
    pub captured: u64,
    pub delivered: u64,
    pub refused: u64,
    held: Option<String>, // (r1132) the lines of the message being handled, not yet on disk (`on_event`); None: each line is written at once
    syncs: u64,           // (r1132) flushes to the disk so far: counted work, for the tests
}

/// (r1132, 12-29) `SK_GRANTS_ONE_SYNC` (default on; `0`: off, a write and a disk flush for every grant, as before): what one `loaded` or `ack` says
/// is written to the ledger together and flushed once, before `on_event` returns its replies. Origin: a game that loads a save older than its
/// grants has them all owed again, 15 in batch-1229's runs, each its own open, write and flush in the one pass (`msg 0x14` 203-315 ms on the
/// clock, 11-56 ms of work).
/// As safe as a flush a line: (1) nobody is told anything between those lines, so no reply ever rested on one of them alone: the first
/// thing that does is sent after the flush; (2) the lines only mark grants the ledger already has, each a different one, so a crash that keeps
/// some of them leaves what a crash between two flushes left, and the game's next `loaded` puts the rest right. A `capture` is not held: its
/// `grant` line must be on disk before the `grant-paid` that names it, or a lost number could be given to another grant and count as paid.
pub fn one_sync_on() -> bool {
    static ENV: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    ONE_SYNC.get().unwrap_or_else(|| *ENV.get_or_init(|| std::env::var("SK_GRANTS_ONE_SYNC").map_or(true, |v| v.trim() != "0"))) // (r1132, 12-29) default on; 0: off
}
thread_local! {
    static ONE_SYNC: std::cell::Cell<Option<bool>> = const { std::cell::Cell::new(None) };
}
/// (r1132) Tests: `SK_GRANTS_ONE_SYNC` for this thread alone (None: the environment's).
pub fn set_one_sync(v: Option<bool>) {
    ONE_SYNC.set(v);
}

/// A form id as the games write it: 8 hex digits.
fn hex8(s: &str) -> bool {
    s.len() == 8 && s.bytes().all(|c| c.is_ascii_hexdigit())
}

fn valid_pid(p: &str) -> bool {
    (8..=64).contains(&p.len()) && p.bytes().all(|c| c.is_ascii_hexdigit())
}

fn int_in(s: &str, lo: i64, hi: i64) -> Option<i64> {
    s.parse::<i64>().ok().filter(|v| (lo..=hi).contains(v))
}

/// The scope a kind has (campaigns.md §2), or None for a kind that isn't a grant.
pub fn scope_of(kind: &str) -> Option<&'static str> {
    match kind {
        "item" | "word" | "shout" | "souls" | "spell" | "perk" => Some("character"),
        "faction" | "map" => Some("campaign"),
        _ => None,
    }
}

/// Whether `args` are well formed for `kind`. Returns the canonical text.
fn check_args(kind: &str, args: &str) -> Option<String> {
    let t: Vec<&str> = args.split_whitespace().collect();
    let ok = match (kind, t.as_slice()) {
        ("item", [f, n]) => hex8(f) && int_in(n, -1_000_000, 1_000_000).is_some_and(|v| v != 0),
        ("word", [f, how]) => hex8(f) && matches!(*how, "teach" | "unlock"),
        ("shout" | "spell" | "perk" | "map", [f]) => hex8(f),
        ("souls", [n]) => int_in(n, -1000, 1000).is_some_and(|v| v != 0),
        ("faction", [f, r]) => hex8(f) && int_in(r, -1, 127).is_some(),
        _ => false,
    };
    ok.then(|| t.join(" "))
}

/// "3-5,8" -> {3,4,5,8}; "-" is none. None if malformed.
pub fn parse_ranges(s: &str) -> Option<BTreeSet<u64>> {
    let mut out = BTreeSet::new();
    if s == "-" || s.is_empty() {
        return Some(out);
    }
    for part in s.split(',') {
        let (a, b) = match part.split_once('-') {
            Some((a, b)) => (a.parse::<u64>().ok()?, b.parse::<u64>().ok()?),
            None => {
                let v = part.parse::<u64>().ok()?;
                (v, v)
            }
        };
        if b < a || b - a > 1_000_000 {
            return None;
        }
        out.extend(a..=b);
    }
    Some(out)
}

pub fn format_ranges(set: &BTreeSet<u64>) -> String {
    let mut out: Vec<String> = Vec::new();
    let mut it = set.iter().copied().peekable();
    while let Some(a) = it.next() {
        let mut b = a;
        while it.peek() == Some(&(b + 1)) {
            b = it.next().unwrap();
        }
        out.push(if a == b { a.to_string() } else { format!("{a}-{b}") });
    }
    if out.is_empty() { "-".into() } else { out.join(",") }
}

impl Grants {
    /// Restores the grants and who has been paid from the campaign ledger's `grant*` lines.
    pub fn open(campaign: &str, ledger: Option<PathBuf>) -> Grants {
        let mut g = Grants { campaign: campaign.to_string(), path: ledger, ..Default::default() };
        let text = g.path.as_ref().and_then(|p| std::fs::read_to_string(p).ok()).unwrap_or_default();
        for line in text.lines() {
            let t: Vec<&str> = line.split_whitespace().collect();
            match t.first().copied() {
                // grant <n> quest <Q> stage <S> gseq <G> kind <K> scope <C> by <pid> at <unix> args <enc>
                Some("grant") if t.len() >= 18 => {
                    let (Ok(n), Ok(quest), Ok(stage), Ok(gseq)) = (t[1].parse::<u64>(), u32::from_str_radix(t[3], 16), t[5].parse::<u16>(), t[7].parse::<u64>()) else { continue };
                    let Some(scope) = scope_of(t[9]) else { continue };
                    if n != g.list.len() as u64 + 1 {
                        continue; // (a gap or a repeat: never renumber)
                    }
                    g.keys.insert((quest, stage, gseq), n);
                    // (`... args <enc> to <pid>`: one player's)
                    let to = (t.get(18) == Some(&"to")).then(|| t.get(19).map(|p| p.to_string())).flatten();
                    g.list.push(Grant { n, quest, stage, gseq, kind: t[9].to_string(), scope, args: dec(t[17]), to });
                }
                Some("grant-paid") if t.len() >= 3 => {
                    if let Ok(n) = t[2].parse::<u64>() {
                        g.paid.entry(t[1].to_string()).or_default().insert(n);
                    }
                }
                Some("grant-unpaid") if t.len() >= 3 => {
                    if let Ok(n) = t[2].parse::<u64>() {
                        g.paid.entry(t[1].to_string()).or_default().remove(&n);
                    }
                }
                _ => {}
            }
        }
        g
    }

    /// One line of the ledger: on disk when this returns, or (r1132, `held`) when the message's `flush` does.
    fn append(&mut self, line: &str) {
        match self.held.as_mut() {
            Some(h) => {
                h.push_str(line);
                h.push('\n');
            }
            None => self.write(&format!("{line}\n")),
        }
    }

    fn write(&mut self, text: &str) {
        if let Some(p) = self.path.as_ref() {
            if let Ok(mut f) = OpenOptions::new().create(true).append(true).open(p) {
                if f.write_all(text.as_bytes()).is_ok() {
                    let _ = f.sync_data(); // (a grant is acknowledged only after it is on disk)
                    self.syncs += 1;
                }
            }
        }
    }

    /// (r1132) The held lines, in their order, with one flush.
    fn flush(&mut self) {
        if let Some(text) = self.held.take().filter(|t| !t.is_empty()) {
            self.write(&text);
        }
    }

    pub fn len(&self) -> usize {
        self.list.len()
    }

    pub fn is_empty(&self) -> bool {
        self.list.is_empty()
    }

    pub fn get(&self, n: u64) -> Option<&Grant> {
        self.list.get((n as usize).checked_sub(1)?)
    }

    /// (r987) The bases of the items the ledger gave the players for their own (questitems.rs `given`), those from grant `from` + 1 on.
    pub fn item_bases(&self, from: usize) -> impl Iterator<Item = u32> + '_ {
        self.list.iter().skip(from).filter(|g| g.kind == "item").filter_map(|g| g.args.split_whitespace().next().and_then(|f| u32::from_str_radix(f, 16).ok()))
    }

    /// What `pid`'s game still has to apply, in ledger order.
    pub fn owed(&self, pid: &str) -> Vec<&Grant> {
        let paid = self.paid.get(pid);
        self.list.iter().filter(|g| g.to.as_ref().is_none_or(|t| t == pid) && !paid.is_some_and(|p| p.contains(&g.n))).collect()
    }

    /// (r897, trespass.rs) The factions the story gave the player of `session` (its `faction <f> <rank>` grants in ledger order; rank
    /// -1: removed), as the place test reads them. Grants for every player and those for this one.
    pub fn player_factions(&self, session: u16) -> BTreeMap<u32, i32> {
        let pid = self.pid_of(session);
        let mut out = BTreeMap::new();
        for g in self.list.iter().filter(|g| g.kind == "faction" && g.to.as_deref().is_none_or(|t| Some(t) == pid)) {
            let mut w = g.args.split_whitespace();
            if let (Some(f), Some(r)) = (w.next().and_then(|f| u32::from_str_radix(f, 16).ok()), w.next().and_then(|r| r.parse::<i32>().ok())) {
                out.insert(f, r);
            }
        }
        out
    }

    /// The pid the game on `session` named in its grants events (None: it has not spoken to the grants yet, or its gate is off).
    pub fn pid_of(&self, session: u16) -> Option<&str> {
        self.pids.get(&session).map(String::as_str)
    }

    /// The server's own grant to one player (`pid`), keyed by (`subject`, `what`): a dragon's soul for whoever was there (fights.rs).
    /// Written to the ledger once; sent to that player's game now if it is in the world, else on its `ready`, and replayed until its
    /// `ack` (a lost message, a reconnect, a server restart). The same key again is nothing. -> the replies to send.
    pub fn give(&mut self, pid: &str, subject: u32, what: u16, kind: &str, args: &str, now: f64) -> Vec<Reply> {
        let pid = pid.to_ascii_lowercase();
        let Some(args) = check_args(kind, args).filter(|_| valid_pid(&pid)) else { return Vec::new() };
        let Some(scope) = scope_of(kind) else { return Vec::new() };
        // (the key's gseq: the pid's hash, so one grant per player and subject; `what` keeps it apart from a story stage)
        let gseq = pid.bytes().fold(0xcbf2_9ce4_8422_2325u64, |h, b| (h ^ b as u64).wrapping_mul(0x100_0000_01b3));
        if self.keys.contains_key(&(subject, what, gseq)) {
            return Vec::new();
        }
        let n = self.list.len() as u64 + 1;
        self.append(&format!("grant {n} quest {subject:08X} stage {what} gseq {gseq} kind {kind} scope {scope} by - at {now:.0} args {} to {pid}", enc(&args)));
        self.keys.insert((subject, what, gseq), n);
        let g = Grant { n, quest: subject, stage: what, gseq, kind: kind.to_string(), scope, args, to: Some(pid.clone()) };
        self.list.push(g.clone());
        self.captured += 1;
        self.log.push(format!("grants: #{n} {} {} for {pid} ({subject:08X})", g.kind, g.args));
        let mut out = Vec::new();
        let live: Vec<u16> = self.pids.iter().filter(|(s, p)| **p == pid && self.live.contains(s)).map(|(s, _)| *s).collect();
        for s in live {
            self.sent_at.insert((s, n), now);
            out.push(self.grant_reply(s, &g));
        }
        out
    }

    pub fn paid_count(&self, pid: &str) -> usize {
        self.paid.get(pid).map_or(0, |p| p.len())
    }

    fn mark_paid(&mut self, pid: &str, n: u64) -> bool {
        let fresh = self.paid.entry(pid.to_string()).or_default().insert(n);
        if fresh {
            self.append(&format!("grant-paid {pid} {n}"));
        }
        fresh
    }

    /// Records a grant the authority (whose game has already applied it, if `author` is its pid) captured.
    /// -> (its number, whether it is new) or why not. The same key with the same content is the same grant.
    pub fn capture(&mut self, quest: u32, stage: u16, gseq: u64, kind: &str, scope: &str, args: &str, author: Option<&str>, now: f64) -> Result<(u64, bool), &'static str> {
        let Some(want) = scope_of(kind) else { return Err("kind") };
        if scope != want {
            return Err("scope");
        }
        let Some(args) = check_args(kind, args) else { return Err("args") };
        if let Some(&n) = self.keys.get(&(quest, stage, gseq)) {
            let g = &self.list[n as usize - 1];
            if g.kind == kind && g.args == args {
                if let Some(a) = author {
                    self.mark_paid(a, n);
                }
                return Ok((n, false));
            }
            return Err("conflict");
        }
        let n = self.list.len() as u64 + 1;
        self.append(&format!(
            "grant {n} quest {quest:08X} stage {stage} gseq {gseq} kind {kind} scope {want} by {} at {now:.0} args {}",
            author.unwrap_or("-"),
            enc(&args)
        ));
        self.keys.insert((quest, stage, gseq), n);
        self.list.push(Grant { n, quest, stage, gseq, kind: kind.to_string(), scope: want, args, to: None });
        if let Some(a) = author {
            self.mark_paid(a, n);
        }
        self.captured += 1;
        Ok((n, true))
    }

    fn grant_reply(&self, to: u16, g: &Grant) -> Reply {
        Reply { to, name: "grant", payload: format!("{} {} {:08X} {} {} {} {}", enc(&self.campaign), g.n, g.quest, g.stage, g.kind, g.scope, g.args) }
    }

    /// The recap line for the grants a player is being caught up on.
    fn recap(&self, to: u16, owed: &[&Grant], quest_name: &dyn Fn(u32) -> String) -> Reply {
        let mut quests: Vec<String> = Vec::new();
        let mut kinds: BTreeMap<&str, u32> = BTreeMap::new();
        for g in owed {
            let q = quest_name(g.quest);
            if !quests.contains(&q) {
                quests.push(q);
            }
            *kinds.entry(g.kind.as_str()).or_default() += 1;
        }
        let quests = quests.iter().map(|q| enc(q)).collect::<Vec<_>>().join(",");
        let kinds = kinds.iter().map(|(k, c)| format!("{k}:{c}")).collect::<Vec<_>>().join(",");
        Reply { to, name: "recap", payload: format!("{} {} {} {}", enc(&self.campaign), owed.len(), quests, kinds) }
    }

    /// Owed grants for a player whose game is in the world: sent at most every REPLAY_GAP s until acknowledged.
    fn replay(&mut self, pid: &str, session: u16, now: f64) -> Vec<Reply> {
        let owed: Vec<Grant> = self.owed(pid).into_iter().cloned().collect();
        let mut out = Vec::new();
        for g in owed {
            let at = self.sent_at.entry((session, g.n)).or_insert(-1e9);
            if now - *at >= REPLAY_GAP {
                *at = now;
                out.push(self.grant_reply(session, &g));
            }
        }
        out
    }

    pub fn on_leave(&mut self, session: u16) {
        self.pids.remove(&session);
        self.live.remove(&session);
        self.sent_at.retain(|(s, _), _| *s != session);
    }

    /// One event from the game on session `sender` at unix time `now`. `authority`: the sender is the story authority.
    /// `quest_name` names a quest for the recap. -> the replies to send (the caller drains `log` too).
    pub fn on_event(&mut self, sender: u16, authority: bool, event: &str, payload: &str, now: f64, quest_name: &dyn Fn(u32) -> String) -> Vec<Reply> {
        if one_sync_on() && matches!(event, "loaded" | "ack") {
            self.held = Some(String::new());
        }
        let out = self.event(sender, authority, event, payload, now, quest_name);
        self.flush(); // (r1132) on disk before a reply leaves
        out
    }

    fn event(&mut self, sender: u16, authority: bool, event: &str, payload: &str, now: f64, quest_name: &dyn Fn(u32) -> String) -> Vec<Reply> {
        let t: Vec<&str> = payload.split_whitespace().collect();
        let Some(&pid) = t.first().filter(|p| valid_pid(p)) else { return Vec::new() };
        let pid = pid.to_ascii_lowercase();
        self.pids.insert(sender, pid.clone());
        let mut out = Vec::new();
        match event {
            "capture" => {
                // <pid> <gseq> <quest> <stage> <kind> <scope> <args...>
                let (Some(gseq), Some(quest), Some(stage), Some(&kind), Some(&scope)) = (
                    t.get(1).and_then(|s| s.parse::<u64>().ok()),
                    t.get(2).filter(|q| hex8(q)).and_then(|q| u32::from_str_radix(q, 16).ok()),
                    t.get(3).and_then(|s| s.parse::<u16>().ok()),
                    t.get(4),
                    t.get(5),
                ) else {
                    self.refused += 1;
                    return out;
                };
                let reply = |name: &'static str, p: String| Reply { to: sender, name, payload: p };
                if !authority {
                    self.refused += 1;
                    self.log.push(format!("grants: #{sender}'s capture {gseq} refused: not the story authority"));
                    out.push(reply("refused", format!("{gseq} authority")));
                    return out;
                }
                match self.capture(quest, stage, gseq, kind, scope, &t[6.min(t.len())..].join(" "), Some(&pid), now) {
                    Ok((n, fresh)) => {
                        if fresh {
                            let g = self.list[n as usize - 1].clone();
                            self.log.push(format!("grants: #{n} {} {} ({}) from {} stage {}", g.kind, g.args, g.scope, quest_name(quest), stage));
                        }
                        out.push(reply("captured", format!("{gseq} {n} {}", enc(&self.campaign))));
                        if fresh {
                            // every other game in the world gets it now (the rest, on their `ready`); unacknowledged, it is replayed on their heartbeat
                            let g = self.list[n as usize - 1].clone();
                            let others: Vec<(u16, String)> = self.pids.iter().filter(|(s, _)| **s != sender && self.live.contains(s)).map(|(s, p)| (*s, p.clone())).collect();
                            for (s, p) in others {
                                if self.owed(&p).iter().any(|o| o.n == n) {
                                    self.sent_at.insert((s, n), now);
                                    out.push(self.grant_reply(s, &g));
                                }
                            }
                        }
                    }
                    Err(why) => {
                        self.refused += 1;
                        self.log.push(format!("grants: capture {gseq} ({kind}) refused: {why}"));
                        out.push(reply("refused", format!("{gseq} {why}")));
                    }
                }
            }
            "hello" => out.push(Reply { to: sender, name: "campaign", payload: enc(&self.campaign) }),
            "ready" => {
                self.live.insert(sender);
                let owed: Vec<Grant> = self.owed(&pid).into_iter().cloned().collect();
                for g in &owed {
                    self.sent_at.insert((sender, g.n), now);
                    out.push(self.grant_reply(sender, g));
                }
                let refs: Vec<&Grant> = owed.iter().collect();
                if !refs.is_empty() {
                    out.push(self.recap(sender, &refs, quest_name));
                }
                out.push(Reply { to: sender, name: "caught-up", payload: format!("{} {}", enc(&self.campaign), owed.len()) });
                self.log.push(format!("grants: {pid} in the world: {} of {} grants owed", owed.len(), self.list.len()));
            }
            "tick" => {
                self.live.insert(sender);
                out.extend(self.replay(&pid, sender, now));
            }
            "ack" => {
                if let Some(set) = t.get(1).and_then(|r| parse_ranges(r)) {
                    for n in set {
                        if self.get(n).is_some() && self.mark_paid(&pid, n) {
                            self.delivered += 1;
                        }
                        self.sent_at.remove(&(sender, n));
                    }
                }
            }
            "loaded" => {
                // <pid> <campaign> <ranges>: what this save has applied. Paid but missing from the save: owed again.
                let (Some(camp), Some(have)) = (t.get(1), t.get(2).and_then(|r| parse_ranges(r))) else { return out };
                if dec(camp) != self.campaign {
                    return out; // another campaign's grants: not ours to reconcile
                }
                let paid: Vec<u64> = self.paid.get(&pid).map(|p| p.iter().copied().collect()).unwrap_or_default();
                let (mut owed_again, mut found) = (0, 0);
                for n in paid {
                    if !have.contains(&n) {
                        self.paid.get_mut(&pid).unwrap().remove(&n);
                        self.append(&format!("grant-unpaid {pid} {n}"));
                        self.sent_at.remove(&(sender, n));
                        owed_again += 1;
                    }
                }
                for n in have {
                    if self.get(n).is_some() && self.mark_paid(&pid, n) {
                        found += 1;
                    }
                }
                self.log.push(format!("grants: {pid} loaded a save: {owed_again} owed again (the save predates them), {found} applied before the ack was heard"));
            }
            "reconciled" => {
                self.log.push(format!("grants: {pid} reconciled: {}", t[1..].join(" ")));
            }
            _ => {}
        }
        out
    }
}

/// The player's reference.
pub const PLAYER: u32 = 0x0000_0014;

/// The main quest's quest objects (docs/design/campaigns.md §4a, the round 107 table): the party's quest items path
/// (questitems.rs: every member holds one copy, a late joiner is told to hold it) carries them, so the story's AddItem or RemoveItem
/// of one is never a grant (a grant would be a second copy). An item the story gives as a reference (a quest alias's created
/// object, `FD......`) is a quest object too. The Dragonstone, the Horn, the Elder Scroll (Dragon), the attunement sphere, the
/// lexicon, the embassy invitation, the party outfit and boots.
pub const QUEST_OBJECTS: &[u32] = &[0x000D_F202, 0x0003_292F, 0x0002_D513, 0x0003_532C, 0x0003_A3D2, 0x0004_2396, 0x000E_40DF, 0x000E_40DE];

/// Whether an item the story gives or takes is a quest object (never a grant).
pub fn quest_object(item: u32) -> bool {
    item >= 0xFD00_0000 || QUEST_OBJECTS.contains(&item)
}

/// Kinds whose engine call is idempotent in the game (a known word taught again, a spell added again, a marker added again, a faction
/// rank set again: nothing). These are said again to every game that joins (`join_calls`), whether or not it speaks the grants.
pub fn idempotent(kind: &str) -> bool {
    matches!(kind, "word" | "shout" | "spell" | "perk" | "map" | "faction")
}

/// (mq-run round 328, SK_STORY_WORDS_PARTY, default on) What the story teaches "the player" to cast or shout (Game.TeachWord /
/// Game.UnlockWord, the player's AddShout / AddSpell) is the whole party's FROM THE SERVER: the world host's game is told like every
/// other game (`story_send`), never trusted to have run the fragment right in its own engine. Each is idempotent in the game
/// (`idempotent`), so a host whose engine also ran the fragment has it once.
pub fn party_kind(kind: &str) -> bool {
    matches!(kind, "word" | "shout" | "spell")
}

/// SK_STORY_WORDS_PARTY (sk-papyrus model.rs `words_party_on`: the same switch also keeps a taught word locked until UnlockWord).
pub fn words_party_on() -> bool {
    crate::papyrus::model::words_party_on()
}

/// Who a story grant of `kind` goes to when the server's story makes it (main.rs `reward_grants` and its send loop).
#[derive(Debug, PartialEq, Eq, Clone, Default)]
pub struct StorySend {
    /// the world host's game is told too (the outcome is the server's own event, or `party_kind` with the party rule on)
    pub host_too: bool,
    /// sessions counted as paid at the capture: the host when its own engine ran the fragment (not `host_too`), and every game that
    /// does not speak the grants (it is sent the engine call)
    pub paid: Vec<u16>,
    /// sessions sent the story's engine call now (they do not speak the grants); the rest get the grant from the ledger
    pub engine: Vec<u16>,
}

/// `host`: the world host's session; `to_host`: the outcome came from the server's own event (main.rs `outcome_to_host`); `slots`: the
/// joined games; `speaks`: `Grants::speaks`; `party`: `words_party_on()`.
pub fn story_send(kind: &str, host: u16, to_host: bool, slots: &[u16], speaks: &dyn Fn(u16) -> bool, party: bool) -> StorySend {
    let host_too = to_host || (party && party_kind(kind));
    let mut s = StorySend { host_too, ..Default::default() };
    if !host_too {
        s.paid.push(host); // (its own engine ran the fragment)
    }
    for &id in slots {
        if (id != host || host_too) && !speaks(id) {
            s.paid.push(id); // (sent the engine call)
            s.engine.push(id);
        }
    }
    s
}

/// (r966) What the story gives its player is the server's alone: no game's word makes a gift (a `capture` is refused, the host's too),
/// a game that speaks the grants is paid only by its own `ack` (never assumed to have run the fragment itself), and a gift no stage gave
/// (a line's fragment, an object's script) is keyed by the script that gave it. `0`: as before (the host's captures taken, the host
/// counted paid when its engine was thought to have run the fragment, every such gift under quest 0 stage 0).
pub fn server_only() -> bool {
    std::env::var("SK_GRANTS_SERVER_ONLY").map_or(true, |v| v != "0") // (r966, 12-22) roadmap row 21; `0` restores the host's captures
}

/// May the game on session `from` report a story gift (`capture`)? None, but with SK_GRANTS_SERVER_ONLY=0 the world host's.
pub fn may_capture(server_only: bool, from: u16, host: u16) -> bool {
    !server_only && from == host
}

/// The sessions counted as paid at a story gift's capture: `send.paid`, less every game that speaks the grants (`server_only`): it is
/// pushed the grant and pays by its ack.
pub fn paid_now(send: &StorySend, server_only: bool, speaks: &dyn Fn(u16) -> bool) -> Vec<u16> {
    send.paid.iter().copied().filter(|&id| !(server_only && speaks(id))).collect()
}

/// What gave a gift that no stage gave: the root script and its form (story.rs `Call::root`), and whether each run of it gives again (a
/// line's fragment: a player asked for it again; any other script gives once per campaign, whatever a restart runs again).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Giver {
    pub from: String,
    pub each_run: bool,
}

impl Giver {
    pub fn of(script: &str, form: u32) -> Giver {
        let s = script.to_ascii_lowercase();
        Giver { each_run: s.contains("tif__"), from: format!("{s} {form:08X}") }
    }
}

/// A story call (the server's Papyrus VM ran it: story.rs `Outcome.calls`) that gives "the player" something, as a grant's (kind,
/// args); None for anything else (mq-run round 129; campaigns.md build order 6: capture on the server runtime). The natives are the
/// ones the main quest's scripts use (the round 129 inventory, docs/design/mq-run.md): Game.TeachWord / Game.UnlockWord, the
/// player's AddItem / RemoveItem (not quest objects), AddShout, AddSpell, AddPerk, AddToFaction / SetFactionRank /
/// RemoveFromFaction, ModActorValue DragonSouls, and a map marker's AddToMap.
pub fn story_grant(native: &str, target: u32, args: &[crate::net::CmdArg]) -> Option<(&'static str, String)> {
    use crate::net::CmdArg;
    let (class, method) = native.rsplit_once('.').unwrap_or(("", native));
    let (class, method) = (class.to_ascii_lowercase(), method.to_ascii_lowercase());
    let form = |k: usize| match args.get(k) {
        Some(CmdArg::Form(f, _)) if *f != 0 => Some(*f),
        _ => None,
    };
    let num = |k: usize, default: i64| match args.get(k) {
        Some(CmdArg::Int(i)) => *i as i64,
        Some(CmdArg::Float(f)) => f.round() as i64,
        None => default,
        _ => 0,
    };
    let out = match (class.as_str(), method.as_str()) {
        ("game", "teachword") => ("word", format!("{:08X} teach", form(0)?)),
        ("game", "unlockword") => ("word", format!("{:08X} unlock", form(0)?)),
        ("objectreference", "addtomap") if target != 0 && target < 0xFD00_0000 => ("map", format!("{target:08X}")),
        _ if target != PLAYER => return None,
        (_, "additem" | "removeitem") => {
            let item = form(0)?;
            let n = num(1, 1);
            if quest_object(item) || n <= 0 {
                return None;
            }
            ("item", format!("{item:08X} {}", if method == "additem" { n } else { -n }))
        }
        (_, "addshout") => ("shout", format!("{:08X}", form(0)?)),
        (_, "addspell") => ("spell", format!("{:08X}", form(0)?)),
        (_, "addperk") => ("perk", format!("{:08X}", form(0)?)),
        (_, "addtofaction") => ("faction", format!("{:08X} 0", form(0)?)),
        (_, "setfactionrank") => ("faction", format!("{:08X} {}", form(0)?, num(1, 0))),
        (_, "removefromfaction") => ("faction", format!("{:08X} -1", form(0)?)),
        (_, "modactorvalue" | "modav") => {
            let av = matches!(args.first(), Some(CmdArg::Str(s)) if s.eq_ignore_ascii_case("dragonsouls"));
            let n = num(1, 0);
            if !av || n == 0 {
                return None;
            }
            ("souls", n.to_string())
        }
        _ => return None,
    };
    check_args(out.0, &out.1).map(|a| (out.0, a))
}

/// A gift of a story outcome: its grant's kind and args, and whether the story's call goes to the games at all (`told`; a game that does
/// not speak the grants is given it by that call).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Gift {
    pub kind: &'static str,
    pub args: String,
    pub told: bool,
}

/// What one of an outcome's calls gives (or takes from) the player, if it is a gift: `story_grant` on the item's base. An item the story
/// makes for a quest alias and gives as a created reference is its base (MQ104 160's reward from the leveled list 000F8A49); a quest
/// object's base (the Horn, the outfit) stays the quest items path's; a placed reference (DA04 40's 000BA50F) is that object itself,
/// never a copy per player. (r966, `server_only`) Two calls story.rs `route_of` sends to no game are gifts too, for no game's engine
/// runs a stage fragment any more, the host's neither: the AddItem of a reference made from a leveled list (no game has the server's
/// reference: before, nobody got the Jarl's weapon), and a stage fragment's RemoveItem from the player (MQ101 240's cuffs).
pub fn outcome_gift(st: &crate::story::Story, c: &crate::story::Call, server_only: bool) -> Option<Gift> {
    use crate::net::CmdArg;
    let told = matches!(c.route, crate::story::Route::Everyone);
    let native = c.native.to_ascii_lowercase();
    let item = native.ends_with("item") && c.target == PLAYER;
    let mut args = c.args.clone();
    if !told {
        let made = native.ends_with(".additem") && matches!(args.first(), Some(CmdArg::Form(f, _)) if st.base_type(*f) == Some("LVLI"));
        let taken = native.ends_with(".removeitem") && c.root.kind() == crate::papyrus::model::RootKind::Stage;
        if !(server_only && item && (made || taken)) {
            return None;
        }
    }
    if let (true, Some(CmdArg::Form(f, _))) = (item, args.first_mut()) {
        let b = st.base_of(*f);
        if b != *f && b != 0 {
            if *f < 0xFD00_0000 {
                return None;
            }
            *f = b;
        }
    }
    story_grant(&c.native, c.target, &args).map(|(kind, args)| Gift { kind, args, told })
}

/// A grant as the engine call that gives it (the client's generic Dispatch of an engine command, as the story's own call):
/// (native, target, args). Only the idempotent kinds (`idempotent`): the join path for a game that does not speak the grants.
pub fn engine_call(g: &Grant) -> Option<(&'static str, u32, Vec<crate::net::CmdArg>)> {
    use crate::net::CmdArg;
    let t: Vec<&str> = g.args.split_whitespace().collect();
    let f = |k: usize| t.get(k).and_then(|x| u32::from_str_radix(x, 16).ok());
    Some(match (g.kind.as_str(), t.as_slice()) {
        ("word", [_, "teach"]) => ("Game.TeachWord", 0, vec![CmdArg::Form(f(0)?, "WordOfPower".into())]),
        ("word", [_, "unlock"]) => ("Game.UnlockWord", 0, vec![CmdArg::Form(f(0)?, "WordOfPower".into())]),
        ("shout", [_]) => ("Actor.AddShout", PLAYER, vec![CmdArg::Form(f(0)?, "Shout".into())]),
        ("spell", [_]) => ("Actor.AddSpell", PLAYER, vec![CmdArg::Form(f(0)?, "Spell".into()), CmdArg::Bool(false)]),
        ("perk", [_]) => ("Actor.AddPerk", PLAYER, vec![CmdArg::Form(f(0)?, "Perk".into())]),
        ("map", [_]) => ("ObjectReference.AddToMap", f(0)?, vec![CmdArg::Bool(false)]),
        ("faction", [_, r]) if *r == "-1" => ("Actor.RemoveFromFaction", PLAYER, vec![CmdArg::Form(f(0)?, "Faction".into())]),
        ("faction", [_, r]) => ("Actor.SetFactionRank", PLAYER, vec![CmdArg::Form(f(0)?, "Faction".into()), CmdArg::Int(r.parse().ok()?)]),
        _ => return None,
    })
}

/// The key of a grant the server's story made: what it gives, hashed (so the same effect of the same stage is one grant, through a
/// re-run and a server restart). The top bit keeps it apart from a game's capture sequence and from `give`'s pid hashes.
fn story_gseq(kind: &str, args: &str) -> u64 {
    let h = format!("{kind} {args}").bytes().fold(0xcbf2_9ce4_8422_2325u64, |h, b| (h ^ b as u64).wrapping_mul(0x100_0000_01b3));
    h | (1 << 63)
}

impl Grants {
    /// A grant the server's own story made (its Papyrus VM ran the fragment; mq-run round 129). Ledgered once under (`quest`,
    /// `stage`, what it gives); `paid`: the pids whose game already has it (the world host's ran the fragment itself; a game that
    /// does not speak the grants was sent the engine call). Every game in the world that speaks the grants and owes it is sent it now
    /// (replayed on its heartbeat until its ack); the rest get it on their `ready`. -> (its number, whether it is new, the replies).
    pub fn story_capture(&mut self, quest: u32, stage: u16, kind: &str, args: &str, paid: &[String], now: f64) -> Option<(u64, bool, Vec<Reply>)> {
        self.story_capture_from(quest, stage, None, 0, kind, args, paid, now)
    }

    /// `story_capture`, with (r966) the script that gave it when no stage did (`giver`), and `nth`: how many equal gifts (kind, args) the
    /// same run gave before this one (a fragment that gives the same thing twice gives two). An idempotent kind (`idempotent`) is one
    /// grant however often it is given.
    #[allow(clippy::too_many_arguments)]
    pub fn story_capture_from(&mut self, quest: u32, stage: u16, giver: Option<&Giver>, nth: usize, kind: &str, args: &str, paid: &[String], now: f64) -> Option<(u64, bool, Vec<Reply>)> {
        let scope = scope_of(kind)?;
        let args = check_args(kind, args)?;
        let base = giver.map_or_else(|| args.clone(), |g| format!("{args} by {}", g.from));
        let key = |k: usize| story_gseq(kind, &if k == 0 { base.clone() } else { format!("{base} #{k}") });
        let mut k = if idempotent(kind) { 0 } else { nth };
        if giver.is_some_and(|g| g.each_run) && !idempotent(kind) {
            // (each run of a line is a new gift: the first key the ledger does not hold)
            k = (0..).find(|&k| !self.keys.contains_key(&(quest, stage, key(k)))).unwrap_or(0);
        }
        let gseq = key(k);
        let (n, fresh) = self.capture(quest, stage, gseq, kind, scope, &args, None, now).ok()?;
        for p in paid {
            let p = p.to_ascii_lowercase();
            if valid_pid(&p) {
                self.mark_paid(&p, n);
            }
        }
        if fresh {
            self.log.push(format!("grants: #{n} {kind} {args} ({scope}) from the server's story, {quest:08X} stage {stage}; {} games had it already", paid.len()));
        }
        let g = self.list[n as usize - 1].clone();
        let mut out = Vec::new();
        let live: Vec<(u16, String)> = self.pids.iter().filter(|(s, _)| self.live.contains(s)).map(|(s, p)| (*s, p.clone())).collect();
        for (s, p) in live {
            if self.owed(&p).iter().any(|o| o.n == n) && !self.sent_at.contains_key(&(s, n)) {
                self.sent_at.insert((s, n), now);
                out.push(self.grant_reply(s, &g));
            }
        }
        Some((n, fresh, out))
    }

    /// Whether the game on `session` speaks the grants (it said `hello`, `ready` or `tick`: its StoryGrants switch is on). A story
    /// grant reaches such a game through the ledger alone (applied once, acknowledged), never also as the story's engine call.
    pub fn speaks(&self, session: u16) -> bool {
        self.pids.contains_key(&session)
    }

    /// The party's idempotent grants (`idempotent`), in ledger order, as the engine calls that give them: said to every game that
    /// joins (the join snapshot), so a game whose StoryGrants switch is off still learns the words, shouts and markers the story gave
    /// before it came (round 114's hole: a game that joined after MQ206 70 never learned Dragonrend). Saying them again changes
    /// nothing in a game that has them. Items and souls are not here: they go only through the ledger (`ready`, `ack`), once.
    pub fn join_calls(&self) -> Vec<(&'static str, u32, Vec<crate::net::CmdArg>)> {
        let mut seen = BTreeSet::new();
        self.list
            .iter()
            .filter(|g| g.to.is_none() && idempotent(&g.kind) && seen.insert((g.kind.clone(), g.args.clone())))
            .filter_map(engine_call)
            .collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const FREYA: &str = "f00000000000000a";
    const BJORN: &str = "b00000000000000b";
    const SIGRID: &str = "5000000000000c0c";
    const MQ105: u32 = 0x0002610C;
    const SOUL: u16 = SOUL_STAGE;

    fn name(q: u32) -> String {
        if q == MQ105 { "MQ105".into() } else { format!("{q:08X}") }
    }

    fn tmp(tag: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("sk-grants-{tag}-{}", std::process::id()));
        std::fs::create_dir_all(&d).unwrap();
        let p = d.join("ledger.txt");
        let _ = std::fs::remove_file(&p);
        p
    }

    fn ev(g: &mut Grants, who: u16, authority: bool, event: &str, payload: &str, now: f64) -> Vec<Reply> {
        g.on_event(who, authority, event, payload, now, &name)
    }

    fn cap(g: &mut Grants, gseq: u64, kind: &str, args: &str, now: f64) -> Vec<Reply> {
        let scope = scope_of(kind).unwrap();
        ev(g, 1, true, "capture", &format!("{FREYA} {gseq} {MQ105:08X} 20 {kind} {scope} {args}"), now)
    }

    fn names(r: &[Reply], what: &str) -> usize {
        r.iter().filter(|r| r.name == what).count()
    }

    #[test]
    fn a_servers_grant_to_one_player_is_once_replayed_until_acked_and_survives_a_restart() {
        let path = tmp("give");
        let mut g = Grants::open("camp", Some(path.clone()));
        ev(&mut g, 1, false, "ready", FREYA, 1.0);
        ev(&mut g, 2, false, "ready", BJORN, 1.0);
        // Freya's soul: sent to her game now, never to Bjorn's
        let r = g.give(FREYA, 0xFE00_D001, SOUL, "souls", "1", 2.0);
        assert_eq!(r.len(), 1);
        assert_eq!(r[0].to, 1);
        assert!(r[0].payload.ends_with("souls character 1"), "{}", r[0].payload);
        assert!(g.give(FREYA, 0xFE00_D001, SOUL, "souls", "1", 2.5).is_empty(), "the same dragon again: nothing");
        assert!(g.owed(BJORN).is_empty());
        // lost: replayed on her heartbeat until the ack, then never again
        assert_eq!(names(&ev(&mut g, 1, false, "tick", FREYA, 20.0), "grant"), 1);
        ev(&mut g, 1, false, "ack", &format!("{FREYA} 1"), 21.0);
        assert_eq!(names(&ev(&mut g, 1, false, "tick", FREYA, 40.0), "grant"), 0);
        // Sigrid was not there: nothing for her; Bjorn's own soul of the same dragon is his, once
        assert!(g.owed(SIGRID).is_empty());
        assert_eq!(g.give(BJORN, 0xFE00_D001, SOUL, "souls", "1", 41.0).len(), 1);
        // a server restart: the ledger has both, Freya's paid, Bjorn's owed on his rejoin; the key still holds
        let mut g2 = Grants::open("camp", Some(path.clone()));
        assert!(g2.owed(FREYA).is_empty());
        assert_eq!(g2.owed(BJORN).len(), 1);
        assert!(g2.give(BJORN, 0xFE00_D001, SOUL, "souls", "1", 50.0).is_empty());
        let r = ev(&mut g2, 5, false, "ready", BJORN, 51.0);
        assert_eq!(names(&r, "grant"), 1);
        assert!(names(&ev(&mut g2, 6, false, "ready", SIGRID, 51.0), "grant") == 0);
        let _ = std::fs::remove_dir_all(path.parent().unwrap());
    }

    #[test]
    fn only_the_story_authority_may_capture_and_a_retry_is_the_same_grant() {
        let mut g = Grants::open("camp", None);
        let r = ev(&mut g, 2, false, "capture", &format!("{BJORN} 1 {MQ105:08X} 20 item character 0000000F 500"), 1.0);
        assert_eq!(r, vec![Reply { to: 2, name: "refused", payload: "1 authority".into() }]);
        assert!(g.is_empty());
        assert_eq!(cap(&mut g, 1, "item", "0000000F 500", 1.0), vec![Reply { to: 1, name: "captured", payload: "1 1 camp".into() }]);
        // a retry (a lost reply): the same answer, no second grant
        assert_eq!(cap(&mut g, 1, "item", "0000000F 500", 2.0), vec![Reply { to: 1, name: "captured", payload: "1 1 camp".into() }]);
        assert_eq!(g.len(), 1);
        // the same key with other terms is a conflict
        assert_eq!(cap(&mut g, 1, "item", "0000000F 900", 3.0)[0].payload, "1 conflict");
        assert_eq!(g.len(), 1);
    }

    #[test]
    fn grants_must_be_well_formed_and_scoped_by_kind() {
        let mut g = Grants::open("camp", None);
        for (kind, args) in [("item", "0000000F 0"), ("item", "zzzzzzzz 1"), ("word", "00000001 learn"), ("souls", "0"), ("faction", "00000001 500"), ("bogus", "x"), ("perk", "")] {
            let r = ev(&mut g, 1, true, "capture", &format!("{FREYA} 9 {MQ105:08X} 20 {kind} character {args}"), 1.0);
            assert_eq!(r[0].name, "refused", "{kind} {args}");
        }
        // a faction is the campaign's, whatever the game says
        assert_eq!(ev(&mut g, 1, true, "capture", &format!("{FREYA} 9 {MQ105:08X} 20 faction character 00000001 2"), 1.0)[0].payload, "9 scope");
        assert!(g.is_empty());
    }

    fn three(g: &mut Grants) {
        cap(g, 1, "word", "000EDDAE teach", 1.0);
        cap(g, 2, "word", "000EDDAE unlock", 1.0);
        cap(g, 3, "item", "0000000F 250", 1.0);
        cap(g, 4, "souls", "1", 1.0);
    }

    #[test]
    fn an_absent_player_is_caught_up_in_ledger_order_once_then_recapped() {
        let mut g = Grants::open("camp", None);
        three(&mut g);
        assert_eq!(g.paid_count(FREYA), 4, "the authority's own game applied what it captured");
        assert!(g.owed(FREYA).is_empty());
        // Bjorn was away: he comes into the world
        let r = ev(&mut g, 2, false, "ready", BJORN, 100.0);
        let grants: Vec<&Reply> = r.iter().filter(|x| x.name == "grant").collect();
        assert_eq!(grants.len(), 4);
        let ns: Vec<u64> = grants.iter().map(|x| x.payload.split(' ').nth(1).unwrap().parse().unwrap()).collect();
        assert_eq!(ns, vec![1, 2, 3, 4], "ledger order");
        assert!(grants[0].payload.starts_with("camp 1 0002610C 20 word character 000EDDAE teach"), "{}", grants[0].payload);
        let recap = r.iter().position(|x| x.name == "recap").unwrap();
        assert_eq!(recap, 4, "the recap comes after the grants");
        assert_eq!(r[recap].payload, "camp 4 MQ105 item:1,souls:1,word:2");
        assert_eq!(r.last().unwrap().name, "caught-up");
        // no ack yet: a heartbeat inside the gap sends nothing, after it replays all four
        assert_eq!(ev(&mut g, 2, false, "tick", BJORN, 105.0).len(), 0);
        assert_eq!(names(&ev(&mut g, 2, false, "tick", BJORN, 111.0), "grant"), 4);
        // he applies 1-3 and acks them; the fourth is replayed alone
        ev(&mut g, 2, false, "ack", &format!("{BJORN} 1-3"), 112.0);
        let again = ev(&mut g, 2, false, "tick", BJORN, 125.0);
        assert_eq!((names(&again, "grant"), again[0].payload.split(' ').nth(1)), (1, Some("4")));
        ev(&mut g, 2, false, "ack", &format!("{BJORN} 4"), 126.0);
        assert_eq!(ev(&mut g, 2, false, "tick", BJORN, 200.0).len(), 0);
        // a double ack counts nothing twice
        ev(&mut g, 2, false, "ack", &format!("{BJORN} 1-4"), 201.0);
        assert_eq!(g.delivered, 4);
        // rejoining later gets no grants, no recap, just the end of the catch-up
        g.on_leave(2);
        let r = ev(&mut g, 2, false, "ready", BJORN, 300.0);
        assert_eq!(r.iter().map(|x| x.name).collect::<Vec<_>>(), vec!["caught-up"]);
        assert_eq!(r[0].payload, "camp 0");
    }

    #[test]
    fn a_newcomer_gets_everything_the_campaign_has_granted() {
        let mut g = Grants::open("camp", None);
        three(&mut g);
        let r = ev(&mut g, 3, false, "ready", SIGRID, 50.0);
        assert_eq!(names(&r, "grant"), 4);
        assert_eq!(names(&r, "recap"), 1);
        // and what is granted later reaches them (and Bjorn, who is away) the same way
        cap(&mut g, 5, "perk", "000F6A2B", 60.0);
        assert_eq!(names(&ev(&mut g, 3, false, "ready", SIGRID, 61.0), "grant"), 5, "unacked ones come again with the new one");
        ev(&mut g, 3, false, "ack", &format!("{SIGRID} 1-5"), 62.0);
        assert_eq!(g.owed(SIGRID).len(), 0);
        assert_eq!(g.owed(BJORN).len(), 5);
    }

    #[test]
    fn delivery_survives_a_server_restart() {
        let p = tmp("restart");
        let mut g = Grants::open("camp", Some(p.clone()));
        three(&mut g);
        ev(&mut g, 2, false, "ready", BJORN, 10.0);
        ev(&mut g, 2, false, "ack", &format!("{BJORN} 1-2"), 11.0);
        drop(g);
        let mut g = Grants::open("camp", Some(p.clone()));
        assert_eq!(g.len(), 4);
        assert_eq!(g.paid_count(FREYA), 4);
        assert_eq!(g.get(3).unwrap().args, "0000000F 250");
        assert_eq!(g.owed(BJORN).iter().map(|x| x.n).collect::<Vec<_>>(), vec![3, 4], "only what was not acknowledged");
        let r = ev(&mut g, 2, false, "ready", BJORN, 500.0);
        assert_eq!(names(&r, "grant"), 2);
        // numbering continues, a retried capture is still the same grant
        assert_eq!(cap(&mut g, 4, "souls", "1", 501.0)[0].payload, "4 4 camp");
        assert_eq!(cap(&mut g, 5, "map", "00012345", 502.0)[0].payload, "5 5 camp");
        let _ = std::fs::remove_dir_all(p.parent().unwrap());
    }

    /// (r1132) A game loads a save older than its 15 grants, then says it has some of them: (the ledger's text before the `loaded`, after it and
    /// after the `ack`, flushes for each message).
    fn fifteen_owed_again(path: &std::path::Path, one: Option<bool>) -> (String, String, String, [u64; 2]) {
        set_one_sync(one);
        let _ = std::fs::remove_file(path);
        let mut g = Grants::open("camp", Some(path.to_path_buf()));
        for k in 1..=15 {
            cap(&mut g, k, "item", &format!("0000000F {k}"), k as f64);
        }
        ev(&mut g, 2, false, "ready", BJORN, 20.0);
        ev(&mut g, 2, false, "ack", &format!("{BJORN} 1-15"), 21.0);
        let read = || std::fs::read_to_string(path).unwrap();
        // crash order: whenever a reply is handed out, a server started again from the disk as it is then would send the same grants
        let on_disk = |g: &Grants, r: &[Reply]| {
            let d = Grants::open("camp", Some(path.to_path_buf()));
            assert_eq!((&d.list, &d.paid), (&g.list, &g.paid), "the disk has what the server knows when it answers");
            let owed: Vec<u64> = d.owed(BJORN).iter().map(|x| x.n).collect();
            for r in r.iter().filter(|r| r.name == "grant") {
                let n: u64 = r.payload.split(' ').nth(1).unwrap().parse().unwrap();
                assert!(owed.contains(&n), "grant {n} sent, but not owed on disk");
            }
        };
        let (before, s0) = (read(), g.syncs);
        let r = ev(&mut g, 2, false, "loaded", &format!("{BJORN} camp -"), 30.0);
        on_disk(&g, &r);
        let (loaded, s1) = (read(), g.syncs);
        let r = ev(&mut g, 2, false, "tick", BJORN, 31.0);
        assert_eq!(names(&r, "grant"), 15, "all owed again, all sent");
        on_disk(&g, &r);
        let s2 = g.syncs;
        let r = ev(&mut g, 2, false, "ack", &format!("{BJORN} 1-15"), 32.0);
        on_disk(&g, &r);
        let out = (before, loaded, read(), [s1 - s0, g.syncs - s2]);
        // a story gift is not held: its line is on disk by itself before the one that says who has it
        let s3 = g.syncs;
        let r = cap(&mut g, 16, "souls", "1", 33.0);
        on_disk(&g, &r);
        assert_eq!(g.syncs - s3, 2, "the grant, then its author's");
        set_one_sync(None);
        out
    }

    /// (r1132) One flush for all a message says, and it comes before any reply. SK_GRANTS_ONE_SYNC=0: 15 each, which fails this test.
    #[test]
    fn r1132_a_loaded_save_flushes_once_and_before_any_reply() {
        let p = tmp("r1132-one");
        let off = fifteen_owed_again(&p, Some(false));
        let on = fifteen_owed_again(&p, None);
        assert_eq!(off.3, [15, 15], "SK_GRANTS_ONE_SYNC=0: as before");
        assert_eq!(on.3, [1, 1]);
        assert_eq!((&on.0, &on.1, &on.2), (&off.0, &off.1, &off.2), "the same ledger, line for line");
        let _ = std::fs::remove_dir_all(p.parent().unwrap());
    }

    /// (r1132) The server dies while that one flush is under way, with any number of its lines on disk: the game says `loaded` again to the
    /// next server and is owed each of the 15 exactly once.
    #[test]
    fn r1132_a_crash_inside_the_one_flush_loses_and_doubles_nothing() {
        let p = tmp("r1132-crash");
        let (before, loaded, ..) = fifteen_owed_again(&p, Some(true));
        let lines: Vec<&str> = loaded.strip_prefix(before.as_str()).expect("only added to").lines().collect();
        assert_eq!(lines.len(), 15);
        // the first k lines, and only the k-th (a disk need not write them in order)
        for k in 0..=lines.len() {
            for kept in [lines[..k].to_vec(), lines.get(k).copied().into_iter().collect()] {
                std::fs::write(&p, format!("{before}{}", kept.iter().map(|l| format!("{l}\n")).collect::<String>())).unwrap();
                let mut g = Grants::open("camp", Some(p.clone()));
                ev(&mut g, 2, false, "loaded", &format!("{BJORN} camp -"), 40.0);
                let r = ev(&mut g, 2, false, "ready", BJORN, 41.0);
                let sent: Vec<u64> = r.iter().filter(|r| r.name == "grant").map(|r| r.payload.split(' ').nth(1).unwrap().parse().unwrap()).collect();
                assert_eq!(sent, (1..=15).collect::<Vec<u64>>(), "{k}: {kept:?}");
                ev(&mut g, 2, false, "ack", &format!("{BJORN} 1-15"), 42.0);
                assert!(Grants::open("camp", Some(p.clone())).owed(BJORN).is_empty());
            }
        }
        let _ = std::fs::remove_dir_all(p.parent().unwrap());
    }

    #[test]
    fn an_old_save_is_owed_what_it_lacks_and_nothing_twice() {
        let mut g = Grants::open("camp", None);
        three(&mut g);
        ev(&mut g, 2, false, "ready", BJORN, 10.0);
        ev(&mut g, 2, false, "ack", &format!("{BJORN} 1-4"), 11.0);
        // Bjorn loads a save that has only 1-2: 3 and 4 are owed again, 1 and 2 are not
        g.on_leave(2);
        ev(&mut g, 2, false, "loaded", &format!("{BJORN} camp 1-2"), 20.0);
        let r = ev(&mut g, 2, false, "ready", BJORN, 20.5);
        let ns: Vec<&str> = r.iter().filter(|x| x.name == "grant").map(|x| x.payload.split(' ').nth(1).unwrap()).collect();
        assert_eq!(ns, vec!["3", "4"]);
        ev(&mut g, 2, false, "ack", &format!("{BJORN} 3-4"), 21.0);
        // a reload of a save that holds everything: nothing is owed
        ev(&mut g, 2, false, "loaded", &format!("{BJORN} camp 1-4"), 30.0);
        assert_eq!(names(&ev(&mut g, 2, false, "ready", BJORN, 30.5), "grant"), 0);
        // a crash between applying and the ack: the save holds 5 which the ledger never heard of -> recorded, not sent
        cap(&mut g, 5, "perk", "000F6A2B", 31.0);
        ev(&mut g, 2, false, "loaded", &format!("{BJORN} camp 1-5"), 32.0);
        assert_eq!(names(&ev(&mut g, 2, false, "ready", BJORN, 32.5), "grant"), 0);
        // a new game (an empty save) is owed everything
        ev(&mut g, 2, false, "loaded", &format!("{BJORN} camp -"), 40.0);
        assert_eq!(names(&ev(&mut g, 2, false, "ready", BJORN, 40.5), "grant"), 5);
        // another campaign's report changes nothing
        ev(&mut g, 2, false, "ack", &format!("{BJORN} 1-5"), 41.0);
        ev(&mut g, 2, false, "loaded", &format!("{BJORN} other -"), 42.0);
        assert_eq!(g.owed(BJORN).len(), 0);
    }

    #[test]
    fn the_authority_with_an_old_save_gets_back_what_it_earned() {
        let p = tmp("host");
        let mut g = Grants::open("camp", Some(p.clone()));
        three(&mut g);
        drop(g);
        let mut g = Grants::open("camp", Some(p.clone()));
        ev(&mut g, 1, true, "loaded", &format!("{FREYA} camp 1"), 5.0);
        assert_eq!(g.owed(FREYA).iter().map(|x| x.n).collect::<Vec<_>>(), vec![2, 3, 4]);
        let _ = std::fs::remove_dir_all(p.parent().unwrap());
    }

    #[test]
    fn a_grant_captured_while_a_mate_is_in_the_world_reaches_them_at_once_and_a_mate_who_is_not_waits() {
        let mut g = Grants::open("camp", None);
        assert_eq!(ev(&mut g, 2, false, "hello", BJORN, 1.0), vec![Reply { to: 2, name: "campaign", payload: "camp".into() }]);
        ev(&mut g, 2, false, "ready", BJORN, 2.0); // Bjorn is in the world; Sigrid has only said hello
        ev(&mut g, 3, false, "hello", SIGRID, 2.0);
        let r = cap(&mut g, 1, "spell", "0001C789", 3.0);
        assert_eq!(r.iter().map(|x| (x.to, x.name)).collect::<Vec<_>>(), vec![(1, "captured"), (2, "grant")]);
        // not again at once on his next heartbeat (inside the gap), but replayed later if never acknowledged
        assert_eq!(ev(&mut g, 2, false, "tick", BJORN, 5.0).len(), 0);
        assert_eq!(ev(&mut g, 2, false, "tick", BJORN, 14.0).len(), 1);
        assert_eq!(names(&ev(&mut g, 3, false, "ready", SIGRID, 20.0), "grant"), 1);
    }

    // --- mq-run round 129: the server's story makes the grants --------------------------------------------------------------

    use crate::net::CmdArg;
    const MQ104: u32 = 0x0002_610C;
    const MQ105Q: u32 = 0x0002_42BA;
    const MQ204: u32 = 0x0002_D515;
    const MQ206: u32 = 0x0003_6193;
    const MQ302: u32 = 0x0004_5923;

    fn fm(f: u32) -> CmdArg {
        CmdArg::Form(f, "form".into())
    }

    #[test]
    fn story_calls_that_give_the_player_something_are_grants_and_quest_objects_are_not() {
        assert_eq!(story_grant("Game.TeachWord", 0, &[fm(0x44251)]), Some(("word", "00044251 teach".into())));
        assert_eq!(story_grant("game.UnlockWord", 0, &[fm(0x44251)]), Some(("word", "00044251 unlock".into())), "the script's own spelling");
        assert_eq!(story_grant("ObjectReference.AddItem", PLAYER, &[fm(0xF), CmdArg::Int(500), CmdArg::Bool(false)]), Some(("item", "0000000F 500".into())));
        assert_eq!(story_grant("ObjectReference.RemoveItem", PLAYER, &[fm(0x10E039), CmdArg::Int(99)]), Some(("item", "0010E039 -99".into())));
        assert_eq!(story_grant("ObjectReference.AddItem", PLAYER, &[fm(0x2D513), CmdArg::Int(1)]), None, "the Elder Scroll: the quest items path");
        assert_eq!(story_grant("ObjectReference.AddItem", PLAYER, &[fm(0xFD00_0009), CmdArg::Int(1)]), None, "a quest alias's created object");
        assert_eq!(story_grant("ObjectReference.AddItem", 0x13485, &[fm(0x990DF), CmdArg::Int(1)]), None, "to an NPC: not the player's");
        assert_eq!(story_grant("Actor.AddPerk", PLAYER, &[fm(0x79AF5)]), Some(("perk", "00079AF5".into())));
        assert_eq!(story_grant("Actor.AddPerk", 0x13485, &[fm(0x79AF5)]), None);
        assert_eq!(story_grant("Actor.AddShout", PLAYER, &[fm(0x13E07)]), Some(("shout", "00013E07".into())));
        assert_eq!(story_grant("Actor.AddSpell", PLAYER, &[fm(0x2DD2A), CmdArg::Bool(false)]), Some(("spell", "0002DD2A".into())));
        assert_eq!(story_grant("Actor.SetFactionRank", PLAYER, &[fm(0x72834), CmdArg::Int(2)]), Some(("faction", "00072834 2".into())));
        assert_eq!(story_grant("ObjectReference.AddToMap", 0x162A4, &[CmdArg::Bool(false)]), Some(("map", "000162A4".into())));
        assert_eq!(story_grant("Actor.ModActorValue", PLAYER, &[CmdArg::Str("dragonsouls".into()), CmdArg::Float(1.0)]), Some(("souls", "1".into())));
        assert_eq!(story_grant("Actor.ModActorValue", PLAYER, &[CmdArg::Str("Health".into()), CmdArg::Float(10.0)]), None);
        assert_eq!(story_grant("Actor.EquipItem", PLAYER, &[fm(0x3B562)]), None);
        assert_eq!(story_grant("ObjectReference.MoveTo", PLAYER, &[fm(0x162A4)]), None);
    }

    /// The main quest's story grants, as the round 129 inventory has them (docs/design/mq-run.md, "Round 129"): (quest, stage, kind,
    /// args), in story order. A subset that covers every kind the main quest gives.
    const MQ: &[(u32, u16, &str, &str)] = &[
        (MQ104, 40, "map", "000DB889"),
        (MQ104, 40, "item", "000FDA19 1"),
        (MQ104, 90, "word", "00013E22 teach"),
        (MQ104, 90, "word", "00013E22 unlock"),
        (MQ105Q, 70, "word", "00013E23 teach"),
        (MQ105Q, 76, "word", "00013E23 unlock"),
        (MQ105Q, 110, "word", "0002F7BB teach"),
        (MQ105Q, 120, "word", "0002F7BB unlock"),
        (MQ204, 80, "word", "0003CD31 teach"),
        (MQ204, 86, "word", "0003CD31 unlock"),
        (MQ206, 70, "word", "00044251 teach"),
        (MQ206, 70, "word", "00044252 teach"),
        (MQ206, 70, "word", "00044253 teach"),
        (MQ206, 70, "word", "00044251 unlock"),
        (MQ206, 70, "word", "00044252 unlock"),
        (MQ206, 70, "word", "00044253 unlock"),
        (MQ302, 310, "word", "00046B89 teach"),
        (MQ302, 310, "word", "00046B89 unlock"),
    ];

    /// The story runs `MQ` up to and including (quest, stage) with Freya (the host, ran it) and Bjorn (a game that does not speak the
    /// grants: sent the engine call) there.
    fn story_through(g: &mut Grants, upto: (u32, u16), from: usize) -> usize {
        let mut k = from;
        while k < MQ.len() {
            let (q, s, kind, args) = MQ[k];
            let r = g.story_capture(q, s, kind, args, &[FREYA.to_string(), BJORN.to_string()], 1.0 + k as f64).unwrap();
            assert!(r.1, "a new grant");
            k += 1;
            if (q, s) == upto && MQ.get(k).is_none_or(|n| (n.0, n.1) != upto) {
                break;
            }
        }
        k
    }

    fn owed_set(g: &Grants, pid: &str) -> Vec<(String, String)> {
        g.owed(pid).iter().map(|x| (x.kind.clone(), x.args.clone())).collect()
    }

    fn expect(upto: usize) -> Vec<(String, String)> {
        MQ[..upto].iter().map(|&(_, _, k, a)| (k.to_string(), a.to_string())).collect()
    }

    #[test]
    fn a_player_who_joins_after_mq104_mq206_70_or_mq301_is_owed_exactly_what_the_story_gave_once() {
        let path = tmp("story-join");
        let mut g = Grants::open("camp", Some(path.clone()));
        // after MQ104 (90: Fus)
        let n104 = story_through(&mut g, (MQ104, 90), 0);
        assert_eq!(owed_set(&g, SIGRID), expect(n104));
        assert!(g.owed(FREYA).is_empty() && g.owed(BJORN).is_empty(), "the games that were there have it: nothing twice");
        // after MQ206 70 (Dragonrend): the words the round 114 hole left out
        let n206 = story_through(&mut g, (MQ206, 70), n104);
        let owed = owed_set(&g, SIGRID);
        assert_eq!(owed, expect(n206));
        for w in ["00044251", "00044252", "00044253"] {
            assert!(owed.contains(&("word".into(), format!("{w} teach"))) && owed.contains(&("word".into(), format!("{w} unlock"))), "{w}");
        }
        // Sigrid joins now (her game speaks the grants): all of it in ledger order, once, then the recap
        let r = ev(&mut g, 7, false, "ready", SIGRID, 100.0);
        assert_eq!(names(&r, "grant"), n206);
        assert_eq!(names(&r, "recap"), 1);
        let ns: Vec<u64> = r.iter().filter(|x| x.name == "grant").map(|x| x.payload.split(' ').nth(1).unwrap().parse().unwrap()).collect();
        assert_eq!(ns, (1..=n206 as u64).collect::<Vec<_>>(), "ledger order");
        ev(&mut g, 7, false, "ack", &format!("{SIGRID} 1-{n206}"), 101.0);
        // after MQ301 (it gives nothing itself; MQ302 310's Call Dragon follows): a fourth player joining now is owed everything so
        // far; Sigrid, in the world and speaking the grants, is pushed the new ones as they are made, and owes nothing else
        let mut k = n206;
        let mut pushed = 0;
        while k < MQ.len() {
            let (q, s, kind, args) = MQ[k];
            let (_, fresh, r) = g.story_capture(q, s, kind, args, &[FREYA.to_string(), BJORN.to_string()], 200.0).unwrap();
            assert!(fresh);
            pushed += r.iter().filter(|x| x.to == 7 && x.name == "grant").count();
            k += 1;
        }
        assert_eq!(pushed, MQ.len() - n206, "pushed to Sigrid's game at once");
        const HALLA: &str = "4a11a00000000d0d";
        assert_eq!(owed_set(&g, HALLA), expect(MQ.len()));
        // the join path for a game that does not speak the grants: every idempotent grant as its engine call, once each
        let calls = g.join_calls();
        assert_eq!(calls.len(), MQ.len() - 1, "every word grant (the map marker included), the LVLI item not");
        assert!(calls.iter().any(|(n, _, a)| *n == "Game.TeachWord" && matches!(a[0], CmdArg::Form(0x44252, _))));
        assert!(calls.iter().all(|(n, _, _)| *n != "ObjectReference.AddItem"));
        let _ = std::fs::remove_dir_all(path.parent().unwrap());
    }

    #[test]
    fn a_reconnect_and_a_server_restart_give_nothing_twice_and_a_dropped_grant_is_replayed() {
        let path = tmp("story-restart");
        let mut g = Grants::open("camp", Some(path.clone()));
        let n = story_through(&mut g, (MQ206, 70), 0);
        // the same story run again (a re-run fragment, a retried outcome): the same grants, no new numbers
        let (num, fresh, r) = g.story_capture(MQ206, 70, "word", "00044251 teach", &[], 50.0).unwrap();
        assert!(!fresh && r.is_empty() && num <= n as u64);
        assert_eq!(g.len(), n);
        // Sigrid joins; every grant message to her is lost
        assert_eq!(names(&ev(&mut g, 7, false, "ready", SIGRID, 100.0), "grant"), n);
        assert_eq!(names(&ev(&mut g, 7, false, "tick", SIGRID, 105.0), "grant"), 0, "inside the replay gap");
        // replayed on her heartbeat until acknowledged
        assert_eq!(names(&ev(&mut g, 7, false, "tick", SIGRID, 111.0), "grant"), n, "the drop is replayed");
        ev(&mut g, 7, false, "ack", &format!("{SIGRID} 1-3"), 112.0);
        // a reconnect (a new session) before the rest were acknowledged: only what she lacks
        g.on_leave(7);
        assert_eq!(names(&ev(&mut g, 9, false, "ready", SIGRID, 120.0), "grant"), n - 3);
        ev(&mut g, 9, false, "ack", &format!("{SIGRID} 4-{n}"), 121.0);
        g.on_leave(9);
        assert_eq!(names(&ev(&mut g, 10, false, "ready", SIGRID, 130.0), "grant"), 0, "a rejoin: nothing twice");
        // a server restart: the ledger has every grant and who has it
        let mut g2 = Grants::open("camp", Some(path.clone()));
        assert_eq!(g2.len(), n);
        for p in [FREYA, BJORN, SIGRID] {
            assert_eq!(names(&ev(&mut g2, 3, false, "ready", p, 200.0), "grant"), 0, "{p} after the restart");
            g2.on_leave(3);
        }
        // the story's same grant after the restart is the same one
        assert!(!g2.story_capture(MQ206, 70, "word", "00044253 unlock", &[], 210.0).unwrap().1);
        assert_eq!(g2.len(), n);
        let _ = std::fs::remove_dir_all(path.parent().unwrap());
    }

    /// (r994) A game acknowledges only what it has seen reach its player (client GrantRules.h). A grant that did not land is a hole in its
    /// acknowledgements: it alone stays owed, through replays, a reconnect, a save load and a server restart, and is over at its one ack.
    #[test]
    fn a_grant_that_did_not_land_stays_owed_alone_through_a_reconnect_a_load_and_a_restart() {
        let path = tmp("not-landed");
        let mut g = Grants::open("camp", Some(path.clone()));
        for (i, item) in ["00063B45 2", "00039647 1", "00064B3D 2"].iter().enumerate() {
            g.story_capture(MQ206, i as u16, "item", item, &[], 1.0).unwrap();
        }
        let sent = |r: &[Reply]| -> Vec<String> { r.iter().filter(|r| r.name == "grant").map(|r| r.payload.split(' ').nth(1).unwrap().to_string()).collect() };
        assert_eq!(sent(&ev(&mut g, 7, false, "ready", SIGRID, 100.0)), ["1", "2", "3"]);
        ev(&mut g, 7, false, "ack", &format!("{SIGRID} 1,3"), 101.0);
        // replayed on the heartbeat, one at a time, for as long as it takes
        for k in 1..=5 {
            assert_eq!(sent(&ev(&mut g, 7, false, "tick", SIGRID, 100.0 + 10.5 * k as f64)), ["2"], "replay {k}");
        }
        // a reconnect, the game as it was: it reports what it holds, which the claw is not
        g.on_leave(7);
        ev(&mut g, 8, false, "loaded", &format!("{SIGRID} camp 1,3"), 200.0);
        assert_eq!(sent(&ev(&mut g, 8, false, "ready", SIGRID, 200.0)), ["2"]);
        // a save load, to before the third: that one is owed again with it
        ev(&mut g, 8, false, "loaded", &format!("{SIGRID} camp 1"), 210.0);
        assert_eq!(sent(&ev(&mut g, 8, false, "ready", SIGRID, 210.0)), ["2", "3"]);
        ev(&mut g, 8, false, "ack", &format!("{SIGRID} 3"), 211.0);
        // a server restart
        let mut g2 = Grants::open("camp", Some(path.clone()));
        assert_eq!(sent(&ev(&mut g2, 3, false, "ready", SIGRID, 300.0)), ["2"]);
        // it landed at last: over, and a second restart owes nothing
        ev(&mut g2, 3, false, "ack", &format!("{SIGRID} 2"), 301.0);
        assert_eq!(sent(&ev(&mut g2, 3, false, "tick", SIGRID, 320.0)), Vec::<String>::new());
        let mut g3 = Grants::open("camp", Some(path.clone()));
        assert_eq!(sent(&ev(&mut g3, 4, false, "ready", SIGRID, 400.0)), Vec::<String>::new());
        let _ = std::fs::remove_dir_all(path.parent().unwrap());
    }

    #[test]
    fn a_game_that_speaks_the_grants_gets_a_story_grant_from_the_ledger_and_one_that_does_not_is_counted_paid() {
        let mut g = Grants::open("camp", None);
        ev(&mut g, 2, false, "ready", BJORN, 1.0); // Bjorn's game speaks the grants
        assert!(g.speaks(2) && !g.speaks(3));
        // Freya (the host, ran it) and Sigrid's game (no StoryGrants: sent the engine call) are paid; Bjorn is pushed it
        let (n, _, r) = g.story_capture(MQ206, 70, "word", "00044251 teach", &[FREYA.to_string(), SIGRID.to_string()], 2.0).unwrap();
        assert_eq!(r.iter().map(|x| (x.to, x.name)).collect::<Vec<_>>(), vec![(2, "grant")]);
        assert!(g.owed(FREYA).is_empty() && g.owed(SIGRID).is_empty());
        assert_eq!(g.owed(BJORN).len(), 1);
        ev(&mut g, 2, false, "ack", &format!("{BJORN} {n}"), 3.0);
        assert!(g.owed(BJORN).is_empty());
        // items and souls never ride the join calls (not idempotent): only the ledger, once
        g.story_capture(MQ104, 40, "item", "000FDA19 1", &[], 4.0).unwrap();
        g.story_capture(0, 0, "souls", "1", &[], 4.0).unwrap();
        assert_eq!(g.join_calls().len(), 1);
    }

    /// Round 328: who is told a story grant. Words, shouts and spells go to the world host's game too (the party rule); items, souls,
    /// perks, factions and map markers as before (the host's own engine ran the fragment); the rule off: all as before.
    #[test]
    fn a_word_shout_or_spell_the_story_teaches_is_told_to_the_hosts_game_too() {
        let slots = [2u16, 1, 3]; // (#2 is the world host)
        let none = |_: u16| false;
        for kind in ["word", "shout", "spell"] {
            let s = story_send(kind, 2, false, &slots, &none, true);
            assert_eq!((s.host_too, s.engine.clone(), s.paid.clone()), (true, vec![2, 1, 3], vec![2, 1, 3]), "{kind}");
            let off = story_send(kind, 2, false, &slots, &none, false);
            assert_eq!((off.host_too, off.engine.clone(), off.paid.clone()), (false, vec![1, 3], vec![2, 1, 3]), "{kind}, the rule off");
            assert!(idempotent(kind), "{kind}: told to a host whose engine also ran the fragment, it changes nothing");
        }
        for kind in ["item", "souls", "perk", "faction", "map"] {
            let s = story_send(kind, 2, false, &slots, &none, true);
            assert_eq!((s.host_too, s.engine.clone(), s.paid.clone()), (false, vec![1, 3], vec![2, 1, 3]), "{kind}: as before");
        }
        // a game that speaks the grants is neither paid nor sent the engine call: the ledger gives it the grant (the host too)
        let s = story_send("word", 2, false, &slots, &|id| id != 3, true);
        assert_eq!((s.host_too, s.engine.clone(), s.paid.clone()), (true, vec![3], vec![3]));
        let off = story_send("word", 2, false, &slots, &|id| id != 3, false);
        assert_eq!((off.engine, off.paid), (vec![3], vec![2, 3]), "the rule off: the host is counted paid by its own engine");
        // the server's own event (a shout it decided): every game, whatever the kind, as before
        let s = story_send("item", 2, true, &slots, &none, false);
        assert_eq!((s.host_too, s.engine, s.paid), (true, vec![2, 1, 3], vec![2, 1, 3]));
    }

    #[test]
    fn ranges_round_trip() {
        let s = parse_ranges("1-3,5,7-8").unwrap();
        assert_eq!(format_ranges(&s), "1-3,5,7-8");
        assert_eq!(format_ranges(&BTreeSet::new()), "-");
        assert!(parse_ranges("5-3").is_none() && parse_ranges("x").is_none());
    }
}
