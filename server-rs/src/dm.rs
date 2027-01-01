//! DM Lite on the server (PLAN §6.10a, docs/design/dm-lite.md): the God / Dungeon-Master seat's powers (summon allies and
//! enemies, kill and rise, portals, prefab camps) as an authority-checked, journalled, undoable list.
//!
//! - **One seat.** Only the DM may issue anything: `--dm <name>` (a configured DM player), else the campaign's owner,
//!   the first player ever to join it (kept in the ledger, so a restart keeps the seat). Everyone else is told
//!   "denied" and nothing happens; a prompt or a hacked client can't exceed that (docs/design/agentic-control.md: roles
//!   decide the toolset, the authority enforces it).
//! - **The journal is the truth.** Every accepted action gets a journal id and one `dm-*` line in the campaign ledger
//!   (hex-escaped, append-only), so it survives a restart. A game that joins late is replayed the active entries; undo
//!   marks one undone, tells every game to take it back, and despawns the actors it summoned.
//! - **Games carry it out.** The server doesn't place anything: it orders. The DM's game places summoned actors through the
//!   networked spawns (Spawns.cpp, kSpawn by NetId) and tells the server which NetIds belong to which entry (`bind`); the
//!   server keeps each one's kSpawn bytes in the ledger, so late joiners and a restarted server still know the actors.
//!   Portals, camps, kills and rises are applied by every game from the entry.
//!
//! ModEvents in `shieldkin.dm` (never relayed; every reply is built here):
//!   game -> server  do   "<req> summon <ally|enemy> <base hex> <count> <space hex> <x> <y> <z> <yaw>"
//!                        "<req> kill <target hex>" | "<req> rise <target hex>"          (target: a NetId or a form id)
//!                        "<req> portal <name> <oneway 0|1> <spaceA> <xa> <ya> <za> <spaceB> <xb> <yb> <zb>"
//!                        "<req> camp <kit> <space hex> <x> <y> <z> <yaw> <n> (<base hex> <x> <y> <z> <yaw>) x n"
//!                   bind "<jid> <netid hex>"   (an actor the entry summoned; the DM's game announced it as kSpawn first)
//!                   undo "[jid]"               (no id: the latest active entry)
//!   server -> game  ok "<req> <jid>" | denied "<req> <why>"                         (to the sender)
//!                   apply  "<jid> <by session> <fresh 0|1> <kind> <args...>"        (everyone; fresh=0 on a replay)
//!                   revert "<jid> <kind> <args...>"                                 (everyone)
//!                   seat   "<dm name or -> <you 0|1>"                               (at join)
//! `req` is the sender's request id: a retry of the same one gets the same answer and does nothing twice.

use std::collections::BTreeMap;
use std::fs::OpenOptions;
use std::io::Write;
use std::path::PathBuf;

pub const NS: &str = "shieldkin.dm";
pub const MAX_ACTIVE: usize = 500;
pub const MAX_SUMMON: u32 = 24;
pub const MAX_PIECES: usize = 128;
pub const MAX_PORTALS: usize = 16;

#[derive(Debug, Clone, PartialEq)]
pub struct Msg {
    /// None: everyone; Some(session id): that player.
    pub to: Option<u16>,
    pub name: &'static str,
    pub payload: String,
}

#[derive(Debug, Default, PartialEq)]
pub struct Out {
    pub msgs: Vec<Msg>,
    /// NetIds the server despawns itself (an undone summon), for everyone.
    pub despawn: Vec<u32>,
}

#[derive(Debug, Clone)]
#[allow(dead_code)] // (req and by are the ledger's record of who asked, for a reader of the ledger)
struct Entry {
    id: u32,
    req: String,
    by: String,
    kind: String,
    args: String,
    undone: bool,
    binds: Vec<(u32, Vec<u8>)>, // NetId -> its kSpawn message
}

#[derive(Default)]
pub struct Dm {
    entries: Vec<Entry>,
    next: u32,
    configured: Option<String>,
    owner: Option<String>,
    reqs: BTreeMap<String, u32>,
    path: Option<PathBuf>,
    pub accepted: u64,
    pub refused: u64,
}

fn hex(s: &[u8]) -> String {
    if s.is_empty() {
        return "-".into();
    }
    s.iter().map(|b| format!("{b:02x}")).collect()
}

fn unhex(s: &str) -> Vec<u8> {
    if s == "-" {
        return Vec::new();
    }
    (0..s.len() / 2).filter_map(|i| u8::from_str_radix(s.get(2 * i..2 * i + 2)?, 16).ok()).collect()
}

fn unhex_str(s: &str) -> String {
    String::from_utf8_lossy(&unhex(s)).into_owned()
}

fn hex_u32(t: &str) -> Option<u32> {
    u32::from_str_radix(t, 16).ok().filter(|&v| v != 0)
}

fn word(t: &str) -> bool {
    (1..=40).contains(&t.len()) && t.bytes().all(|c| c.is_ascii_alphanumeric() || c == b'-' || c == b'_')
}

fn coord(t: &str) -> Option<f32> {
    t.parse::<f32>().ok().filter(|v| v.is_finite() && v.abs() < 1.0e7)
}

/// Checks an action's arguments; the normalised arguments (single spaces) or why not.
fn validate(kind: &str, a: &[&str]) -> Result<String, &'static str> {
    let ok = |a: &[&str]| a.join(" ");
    match kind {
        "summon" => {
            if a.len() != 8 || !matches!(a[0], "ally" | "enemy") || hex_u32(a[1]).is_none() || u32::from_str_radix(a[3], 16).is_err() {
                return Err("bad summon");
            }
            let n: u32 = a[2].parse().map_err(|_| "bad count")?;
            if !(1..=MAX_SUMMON).contains(&n) {
                return Err("count out of range");
            }
            if a[4..8].iter().any(|t| coord(t).is_none()) {
                return Err("bad position");
            }
            Ok(ok(a))
        }
        "kill" | "rise" => {
            if a.len() != 1 || hex_u32(a[0]).is_none() {
                return Err("bad target");
            }
            Ok(ok(a))
        }
        "portal" => {
            if a.len() != 10 || !word(a[0]) || !matches!(a[1], "0" | "1") {
                return Err("bad portal");
            }
            if [a[2], a[6]].iter().any(|t| u32::from_str_radix(t, 16).is_err()) || [3, 4, 5, 7, 8, 9].iter().any(|&i| coord(a[i]).is_none()) {
                return Err("bad portal position");
            }
            Ok(ok(a))
        }
        "camp" => {
            if a.len() < 7 || !word(a[0]) || u32::from_str_radix(a[1], 16).is_err() || a[2..6].iter().any(|t| coord(t).is_none()) {
                return Err("bad camp");
            }
            let n: usize = a[6].parse().map_err(|_| "bad piece count")?;
            if !(1..=MAX_PIECES).contains(&n) {
                return Err("piece count out of range");
            }
            if a.len() != 7 + 5 * n {
                return Err("piece list does not match its count");
            }
            for p in a[7..].chunks(5) {
                if hex_u32(p[0]).is_none() || p[1..].iter().any(|t| coord(t).is_none()) {
                    return Err("bad piece");
                }
            }
            Ok(ok(a))
        }
        _ => Err("unknown action"),
    }
}

impl Dm {
    /// Restores the journal and the owner from the ledger's `dm-*` lines. `dm`: the configured DM player's name.
    pub fn open(ledger: Option<PathBuf>, dm: Option<String>) -> Dm {
        let mut d = Dm { path: ledger, configured: dm.filter(|n| !n.is_empty()), next: 1, ..Default::default() };
        let text = d.path.as_ref().and_then(|p| std::fs::read_to_string(p).ok()).unwrap_or_default();
        for line in text.lines() {
            let t: Vec<&str> = line.split_whitespace().collect();
            match t.first().copied() {
                Some("dm-owner") if t.len() >= 2 => d.owner = Some(unhex_str(t[1])),
                Some("dm-do") if t.len() >= 6 => {
                    // dm-do <jid> <req> <by> <kind> <args>
                    let Ok(id) = t[1].parse::<u32>() else { continue };
                    d.entries.push(Entry { id, req: t[2].into(), by: unhex_str(t[3]), kind: t[4].into(), args: unhex_str(t[5]), undone: false, binds: Vec::new() });
                    d.reqs.insert(t[2].into(), id);
                    d.next = d.next.max(id + 1);
                }
                Some("dm-bind") if t.len() >= 4 => {
                    // dm-bind <jid> <netid> <kSpawn bytes>
                    if let (Ok(id), Some(net)) = (t[1].parse::<u32>(), hex_u32(t[2])) {
                        if let Some(e) = d.entries.iter_mut().find(|e| e.id == id) {
                            e.binds.push((net, unhex(t[3])));
                        }
                    }
                }
                Some("dm-undo") if t.len() >= 2 => {
                    if let Some(e) = t[1].parse::<u32>().ok().and_then(|id| d.entries.iter_mut().find(|e| e.id == id)) {
                        e.undone = true;
                    }
                }
                _ => {}
            }
        }
        d
    }

    fn append(&self, line: &str) {
        if let Some(p) = self.path.as_ref() {
            if let Ok(mut f) = OpenOptions::new().create(true).append(true).open(p) {
                let _ = writeln!(f, "{line}");
            }
        }
    }

    /// Whose seat it is: the configured DM player, else the campaign's owner.
    pub fn seat(&self) -> Option<&str> {
        self.configured.as_deref().or(self.owner.as_deref())
    }

    pub fn is_dm(&self, name: &str) -> bool {
        self.seat() == Some(name)
    }

    /// A player (not an observer) joined: with no seat yet and none configured, the first one owns the campaign.
    pub fn on_join(&mut self, name: &str) {
        if self.configured.is_none() && self.owner.is_none() && !name.is_empty() {
            self.owner = Some(name.to_string());
            self.append(&format!("dm-owner {}", hex(name.as_bytes())));
        }
    }

    /// What a game is told at join: the seat, and whether it is theirs.
    pub fn seat_msg(&self, name: &str) -> Msg {
        Msg { to: None, name: "seat", payload: format!("{} {}", self.seat().map_or("-".to_string(), |s| s.replace(' ', "_")), self.is_dm(name) as u8) }
    }

    fn active(&self) -> impl Iterator<Item = &Entry> {
        self.entries.iter().filter(|e| !e.undone)
    }

    pub fn active_count(&self) -> usize {
        self.active().count()
    }

    pub fn len(&self) -> usize {
        self.entries.len()
    }

    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    /// kSpawn messages of every active summoned actor, to put back in the server's spawn table after a restart.
    pub fn restored_spawns(&self) -> Vec<(u32, Vec<u8>)> {
        self.active().flat_map(|e| e.binds.iter().cloned()).collect()
    }

    fn deny(req: &str, to: u16, why: &str) -> Out {
        Out { msgs: vec![Msg { to: Some(to), name: "denied", payload: format!("{req} {why}") }], despawn: Vec::new() }
    }

    /// A game's DM event. `spawn_of(netid)`: the kSpawn bytes of an actor that sender announced (for `bind`).
    pub fn request(&mut self, sender: u16, name: &str, event: &str, payload: &str, spawn_of: &dyn Fn(u32) -> Option<Vec<u8>>) -> Out {
        let t: Vec<&str> = payload.split_whitespace().collect();
        let req = match event {
            "do" => t.first().copied().unwrap_or(""),
            _ => event,
        };
        if !self.is_dm(name) {
            self.refused += 1;
            return Self::deny(req, sender, "not the DM");
        }
        match event {
            "do" => self.do_action(sender, name, &t),
            "bind" => {
                if let (Some(id), Some(net)) = (t.first().and_then(|s| s.parse::<u32>().ok()), t.get(1).and_then(|s| hex_u32(s))) {
                    let bound = self.entries.iter().any(|e| e.binds.iter().any(|b| b.0 == net));
                    let bytes = spawn_of(net);
                    if let (Some(e), Some(bytes), false) = (self.entries.iter_mut().find(|e| e.id == id && !e.undone && e.kind == "summon"), bytes, bound) {
                        let line = format!("dm-bind {id} {net:08X} {}", hex(&bytes));
                        e.binds.push((net, bytes));
                        self.append(&line);
                    }
                }
                Out::default()
            }
            "undo" => self.undo(sender, &t),
            _ => {
                self.refused += 1;
                Self::deny(req, sender, "unknown request")
            }
        }
    }

    fn do_action(&mut self, sender: u16, name: &str, t: &[&str]) -> Out {
        let Some(&req) = t.first().filter(|r| word(r)) else {
            self.refused += 1;
            return Self::deny("-", sender, "bad request id");
        };
        if let Some(&jid) = self.reqs.get(req) {
            // a retry: the same answer, nothing done twice
            return Out { msgs: vec![Msg { to: Some(sender), name: "ok", payload: format!("{req} {jid}") }], despawn: Vec::new() };
        }
        let Some(&kind) = t.get(1) else {
            self.refused += 1;
            return Self::deny(req, sender, "no action");
        };
        let args = match validate(kind, &t[2..]) {
            Ok(a) => a,
            Err(why) => {
                self.refused += 1;
                return Self::deny(req, sender, why);
            }
        };
        if self.active_count() >= MAX_ACTIVE {
            self.refused += 1;
            return Self::deny(req, sender, "journal full: undo something");
        }
        if kind == "portal" && self.active().filter(|e| e.kind == "portal").count() >= MAX_PORTALS {
            self.refused += 1;
            return Self::deny(req, sender, "too many portals");
        }
        let id = self.next;
        self.next += 1;
        self.append(&format!("dm-do {id} {req} {} {kind} {}", hex(name.as_bytes()), hex(args.as_bytes())));
        self.entries.push(Entry { id, req: req.into(), by: name.into(), kind: kind.into(), args: args.clone(), undone: false, binds: Vec::new() });
        self.reqs.insert(req.into(), id);
        self.accepted += 1;
        Out {
            msgs: vec![
                Msg { to: Some(sender), name: "ok", payload: format!("{req} {id}") },
                Msg { to: None, name: "apply", payload: format!("{id} {sender} 1 {kind} {args}") },
            ],
            despawn: Vec::new(),
        }
    }

    fn undo(&mut self, sender: u16, t: &[&str]) -> Out {
        let target = match t.first() {
            None | Some(&"last") => self.active().last().map(|e| e.id),
            Some(s) => s.parse::<u32>().ok(),
        };
        let Some(e) = target.and_then(|id| self.entries.iter_mut().find(|e| e.id == id)) else {
            self.refused += 1;
            return Self::deny("undo", sender, "nothing to undo");
        };
        if e.undone {
            self.refused += 1;
            return Self::deny("undo", sender, "already undone");
        }
        e.undone = true;
        let (id, kind, args) = (e.id, e.kind.clone(), e.args.clone());
        let despawn: Vec<u32> = e.binds.iter().map(|b| b.0).collect();
        self.append(&format!("dm-undo {id}"));
        Out {
            msgs: vec![
                Msg { to: Some(sender), name: "ok", payload: format!("undo {id}") },
                Msg { to: None, name: "revert", payload: format!("{id} {kind} {args}") },
            ],
            despawn,
        }
    }

    /// What a late joiner is told: the active entries in order (a kill or rise only if it is the latest word on its
    /// target), as non-fresh applies. The summoned actors themselves come from the server's spawn table.
    pub fn replay(&self) -> Vec<Msg> {
        let mut last: BTreeMap<&str, u32> = BTreeMap::new();
        for e in self.active().filter(|e| e.kind == "kill" || e.kind == "rise") {
            last.insert(e.args.as_str(), e.id);
        }
        self.active()
            .filter(|e| !(e.kind == "kill" || e.kind == "rise") || last.get(e.args.as_str()) == Some(&e.id))
            .map(|e| Msg { to: None, name: "apply", payload: format!("{} 0 0 {} {}", e.id, e.kind, e.args) })
            .collect()
    }

    /// One line per active entry (for a log or a dev listing).
    pub fn summary(&self) -> String {
        let kinds = ["summon", "kill", "rise", "portal", "camp"];
        let counts: Vec<String> = kinds.iter().map(|k| format!("{k} {}", self.active().filter(|e| e.kind == *k).count())).collect();
        format!("seat {}, {} active of {} ({}), {} refused", self.seat().unwrap_or("-"), self.active_count(), self.len(), counts.join(", "), self.refused)
    }
}

/// A ModEvent from the server in this namespace, as the games decode it (sk::net::Encode(ModEvent)).
pub fn encode(name: &str, payload: &str) -> Vec<u8> {
    let mut v = Vec::new();
    v.extend(20u16.to_le_bytes());
    v.extend(0u16.to_le_bytes()); // (the server)
    v.extend(0xFFFFu16.to_le_bytes());
    for s in [NS, name, payload] {
        v.extend((s.len() as u16).to_le_bytes());
        v.extend(s.as_bytes());
    }
    v
}

/// kDespawn for a NetId (sk::net::Encode(Despawn): the type, then the id).
pub fn despawn_bytes(net_id: u32) -> Vec<u8> {
    let mut v = 15u16.to_le_bytes().to_vec();
    v.extend(net_id.to_le_bytes());
    v
}

#[cfg(test)]
mod tests {
    use super::*;

    const NOBODY: &dyn Fn(u32) -> Option<Vec<u8>> = &|_| None;
    const SUMMON: &str = "r1 summon enemy 0003DE56 3 3C 100 200 300 1.5";
    const CAMP: &str = "c1 camp bandit 3C 0 0 0 0 2 000800E2 0 0 0 0 00035F4B 100 50 0 1.2";

    fn dm() -> Dm {
        let mut d = Dm::open(None, None);
        d.on_join("Clara");
        d
    }

    fn tmp(tag: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("sk-dm-test-{tag}-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let p = dir.join("ledger.txt");
        let _ = std::fs::remove_file(&p);
        p
    }

    fn names(o: &Out) -> Vec<(Option<u16>, &'static str)> {
        o.msgs.iter().map(|m| (m.to, m.name)).collect()
    }

    #[test]
    fn dm_only_the_seat_may_issue_anything() {
        let mut d = dm();
        let o = d.request(2, "Mallory", "do", SUMMON, NOBODY);
        assert_eq!(names(&o), vec![(Some(2), "denied")]);
        assert!(o.msgs[0].payload.contains("not the DM"));
        assert_eq!(d.len(), 0); // nothing was journalled
        for ev in ["undo", "bind"] {
            assert_eq!(names(&d.request(2, "Mallory", ev, "1 FE000001", NOBODY)), vec![(Some(2), "denied")]);
        }
        // the DM may
        let o = d.request(1, "Clara", "do", SUMMON, NOBODY);
        assert_eq!(names(&o), vec![(Some(1), "ok"), (None, "apply")]);
        assert_eq!(o.msgs[1].payload, "1 1 1 summon enemy 0003DE56 3 3C 100 200 300 1.5");
        assert_eq!((d.accepted, d.refused), (1, 3));
        // ... and a name that is not the DM's is refused even after the DM leaves
        assert!(!d.is_dm("Chri"));
    }

    #[test]
    fn dm_the_first_player_owns_the_campaign_unless_a_dm_is_configured() {
        let mut d = Dm::open(None, None);
        assert_eq!(d.seat(), None);
        assert_eq!(names(&d.request(1, "Anyone", "do", SUMMON, NOBODY)), vec![(Some(1), "denied")]); // no seat: nobody
        d.on_join("Clara");
        d.on_join("Bjorn");
        assert_eq!(d.seat(), Some("Clara"));
        assert_eq!(d.seat_msg("Clara").payload, "Clara 1");
        assert_eq!(d.seat_msg("Bjorn").payload, "Clara 0");
        let mut c = Dm::open(None, Some("Bjorn".into()));
        c.on_join("Clara"); // joining first gives nothing when a DM is configured
        assert_eq!(c.seat(), Some("Bjorn"));
        assert!(!names(&c.request(1, "Clara", "do", SUMMON, NOBODY)).contains(&(None, "apply")));
        assert!(names(&c.request(2, "Bjorn", "do", SUMMON, NOBODY)).contains(&(None, "apply")));
    }

    #[test]
    fn dm_the_seat_survives_a_restart() {
        let p = tmp("seat");
        {
            let mut d = Dm::open(Some(p.clone()), None);
            d.on_join("Clara");
            d.on_join("Mallory");
        }
        let mut d = Dm::open(Some(p.clone()), None);
        d.on_join("Mallory"); // after a restart, the first to join is not the owner: the ledger says who is
        assert_eq!(d.seat(), Some("Clara"));
        assert!(names(&d.request(5, "Mallory", "do", SUMMON, NOBODY)).contains(&(Some(5), "denied")));
        let _ = std::fs::remove_dir_all(p.parent().unwrap());
    }

    #[test]
    fn dm_actions_are_checked_before_they_are_journalled() {
        let mut d = dm();
        for bad in [
            "r1 summon enemy 0 3 3C 0 0 0 0",                // no base record
            "r1 summon enemy 0003DE56 0 3C 0 0 0 0",         // none
            "r1 summon enemy 0003DE56 25 3C 0 0 0 0",        // too many
            "r1 summon friend 0003DE56 1 3C 0 0 0 0",        // neither side
            "r1 summon enemy 0003DE56 1 3C nan 0 0 0",       // not a position
            "r1 kill 0",                                      // no target
            "r1 portal bad/name 0 3C 0 0 0 3C 1 1 1",         // name
            "r1 camp bandit 3C 0 0 0 0 2 000800E2 0 0 0 0",   // fewer pieces than it says
            "r1 camp bandit 3C 0 0 0 0 0",                    // empty
            "r1 explode 1",                                   // not an action
            "bad!id kill 5",                                  // request id
        ] {
            let o = d.request(1, "Clara", "do", bad, NOBODY);
            assert_eq!(names(&o), vec![(Some(1), "denied")], "{bad}");
        }
        assert_eq!(d.len(), 0);
        let many = format!("r2 camp big 3C 0 0 0 0 129 {}", "000800E2 0 0 0 0 ".repeat(129));
        assert!(d.request(1, "Clara", "do", &many, NOBODY).msgs[0].payload.contains("out of range"));
        for ok in ["r1 kill FE010001", "r2 rise 0001A2B3", "r3 portal gate 0 3C 0 0 0 3D 10 10 10", CAMP] {
            assert!(names(&d.request(1, "Clara", "do", ok, NOBODY)).contains(&(None, "apply")), "{ok}");
        }
    }

    #[test]
    fn dm_a_retried_request_does_nothing_twice() {
        let mut d = dm();
        let a = d.request(1, "Clara", "do", SUMMON, NOBODY);
        let b = d.request(1, "Clara", "do", SUMMON, NOBODY);
        assert_eq!(a.msgs[0].payload, "r1 1");
        assert_eq!(names(&b), vec![(Some(1), "ok")]); // the same answer, no second apply
        assert_eq!(b.msgs[0].payload, "r1 1");
        assert_eq!(d.len(), 1);
    }

    #[test]
    fn dm_undo_takes_back_the_latest_or_a_chosen_entry_and_the_summoned_actors() {
        let mut d = dm();
        d.request(1, "Clara", "do", SUMMON, NOBODY);
        d.request(1, "Clara", "do", "r2 kill FE010001", NOBODY);
        d.request(1, "Clara", "do", CAMP, NOBODY);
        let spawn = |n: u32| (n == 0xFE010001 || n == 0xFE010002).then(|| vec![14, 0, n as u8]);
        d.request(1, "Clara", "bind", "1 FE010001", &spawn);
        d.request(1, "Clara", "bind", "1 FE010002", &spawn);
        d.request(1, "Clara", "bind", "1 FE010001", &spawn); // twice: once
        d.request(1, "Clara", "bind", "1 FE010099", &spawn); // not an actor we announced: ignored
        assert_eq!(d.restored_spawns().len(), 2);
        let o = d.request(1, "Clara", "undo", "", NOBODY); // the camp, the latest
        assert_eq!(names(&o), vec![(Some(1), "ok"), (None, "revert")]);
        assert!(o.msgs[1].payload.starts_with("3 camp bandit"));
        assert!(o.despawn.is_empty());
        let o = d.request(1, "Clara", "undo", "1", NOBODY); // the summon by id: its two actors go
        assert_eq!(o.despawn, vec![0xFE010001, 0xFE010002]);
        assert!(d.restored_spawns().is_empty());
        assert!(d.request(1, "Clara", "undo", "1", NOBODY).msgs[0].payload.contains("already undone"));
        assert!(d.request(1, "Clara", "undo", "77", NOBODY).msgs[0].payload.contains("nothing to undo"));
        assert_eq!(d.request(1, "Clara", "undo", "last", NOBODY).msgs[1].payload, "2 kill FE010001"); // the kill
        assert!(d.request(1, "Clara", "undo", "", NOBODY).msgs[0].payload.contains("nothing to undo"));
        assert_eq!(d.active_count(), 0);
    }

    #[test]
    fn dm_a_late_joiner_is_replayed_the_active_entries_only() {
        let mut d = dm();
        d.request(1, "Clara", "do", SUMMON, NOBODY);
        d.request(1, "Clara", "do", "r2 portal gate 0 3C 0 0 0 3D 10 10 10", NOBODY);
        d.request(1, "Clara", "do", "r3 kill FE010001", NOBODY);
        d.request(1, "Clara", "do", "r4 rise FE010001", NOBODY); // the latest word on that target
        d.request(1, "Clara", "do", CAMP, NOBODY);
        d.request(1, "Clara", "undo", "2", NOBODY); // the portal is gone
        let r = d.replay();
        let got: Vec<&str> = r.iter().map(|m| m.payload.as_str()).collect();
        assert_eq!(got.len(), 3, "{got:?}"); // summon, rise, camp
        assert!(got[0].starts_with("1 0 0 summon enemy") && got[1] == "4 0 0 rise FE010001" && got[2].starts_with("5 0 0 camp bandit"));
        assert!(r.iter().all(|m| m.to.is_none() && m.name == "apply"));
    }

    #[test]
    fn dm_the_journal_survives_a_restart() {
        let p = tmp("journal");
        {
            let mut d = Dm::open(Some(p.clone()), None);
            d.on_join("Clara");
            d.request(1, "Clara", "do", SUMMON, NOBODY);
            d.request(1, "Clara", "do", "r2 portal gate 1 3C 0 0 0 3D 10 10 10", NOBODY);
            d.request(1, "Clara", "do", CAMP, NOBODY);
            d.request(1, "Clara", "bind", "1 FE010001", &|n| (n == 0xFE010001).then(|| vec![14, 0, 1, 2, 3]));
            d.request(1, "Clara", "undo", "2", NOBODY);
        }
        let mut d = Dm::open(Some(p.clone()), None);
        assert_eq!((d.len(), d.active_count()), (3, 2));
        assert_eq!(d.restored_spawns(), vec![(0xFE010001, vec![14, 0, 1, 2, 3])]);
        let r = d.replay();
        assert_eq!(r.len(), 2);
        assert!(r[1].payload.starts_with("3 0 0 camp bandit"));
        // ids go on from where they were, a retry of an old request is still answered, and undo works on old entries
        let o = d.request(9, "Clara", "do", "r9 kill 0001A2B3", NOBODY);
        assert_eq!(o.msgs[0].payload, "r9 4");
        assert_eq!(d.request(9, "Clara", "do", SUMMON, NOBODY).msgs[0].payload, "r1 1");
        assert_eq!(d.request(9, "Clara", "undo", "1", NOBODY).despawn, vec![0xFE010001]);
        let again = Dm::open(Some(p.clone()), None);
        assert_eq!(again.active_count(), 2); // (camp, kill)
        assert!(again.restored_spawns().is_empty());
        let _ = std::fs::remove_dir_all(p.parent().unwrap());
    }

    #[test]
    fn dm_limits_stop_a_runaway_journal() {
        let mut d = dm();
        for k in 0..MAX_PORTALS {
            assert!(names(&d.request(1, "Clara", "do", &format!("p{k} portal g{k} 0 3C 0 0 0 3D 1 1 1"), NOBODY)).contains(&(None, "apply")));
        }
        assert!(d.request(1, "Clara", "do", "px portal gx 0 3C 0 0 0 3D 1 1 1", NOBODY).msgs[0].payload.contains("too many portals"));
        for k in 0..(MAX_ACTIVE - MAX_PORTALS) {
            d.request(1, "Clara", "do", &format!("k{k} kill FE{:06X}", k + 1), NOBODY);
        }
        assert_eq!(d.active_count(), MAX_ACTIVE);
        assert!(d.request(1, "Clara", "do", "kx kill 0001A2B3", NOBODY).msgs[0].payload.contains("journal full"));
    }

    #[test]
    fn dm_messages_are_encoded_as_the_games_decode_them() {
        let e = encode("apply", "1 2 1 kill FE010001");
        assert_eq!(&e[..2], &20u16.to_le_bytes());
        let ev = crate::world::decode(&e).unwrap();
        assert_eq!((ev.ns.as_str(), ev.name.as_str(), ev.payload.as_str()), (NS, "apply", "1 2 1 kill FE010001"));
        assert_eq!(despawn_bytes(0xFE010001), vec![15, 0, 0x01, 0x00, 0x01, 0xFE]);
    }
}
