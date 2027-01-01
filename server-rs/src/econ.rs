//! Co-op give/trade, a client of the economy service (docs/design/economy.md "The interface for co-op give/trade"). In
//! co-op each game owns its player's inventory; the server holds only what is in flight, in an escrow written to the
//! journal (`<campaign>/economy.journal`, realm/economy.rs `escrow_*`) before it is true.
//!
//! - **Exactly once** by operation id: the id is `<giver pid>/<request>`, the escrow's state is in the journal, a repeat
//!   of any step returns the state it left and changes nothing.
//! - **Custody.** `give` opens the escrow and asks the giver's game to `take` (remove) the item; `taken` puts it in custody;
//!   `deliver` is sent to the receiver and replayed (heartbeat, rejoin, restart) until `ack`. A give the giver's game never
//!   took is cancelled after `ASK_STALE` and nothing moved; one it did take is delivered however long that takes.
//! - **Saves.** Each game keeps in its save the ops it applied (`t:<op>` removed, `d:<op>` added, `r:<op>` returned) and
//!   tells the server on every load (`loaded`). What the record says should be applied and the save lacks is sent again, so
//!   loading a save from before a give can neither keep what the giver gave nor lose what the receiver was given.
//!
//! ModEvents in `shieldkin.econ` (every game -> server payload starts with the sender's pid, 16 hex digits their game keeps):
//!   game -> server  tick "<pid>"                        heartbeat: also replays what is owed
//!                   give "<pid> <req> <to pid> <asset> <qty>"   asset: gold | form:<8 hex>
//!                   taken "<pid> <op>" | ack "<pid> <op>" | refuse "<pid> <op> <why>"
//!                   loaded "<pid> <applied token>..."   the save just loaded has applied these
//!   server -> game  take "<op> <asset> <qty>" | deliver "<op> <asset> <qty> <from pid>" | return "<op> <asset> <qty>"
//!                   refused "<req or op> <why>" | done "<op>"

use crate::realm::economy::{DeliveryKind, Economy, EscrowState};
use crate::realm::journal::Journal;
use std::collections::{BTreeMap, BTreeSet};
use std::io;
use std::path::PathBuf;

pub const NS: &str = "shieldkin.econ";
/// An unanswered `take` / `deliver` / `return` is sent again after this many seconds.
pub const RESEND: f64 = 4.0;
/// A give whose giver's game never took the item is cancelled after this long (a late `taken` is still honoured).
pub const ASK_STALE: f64 = 120.0;
const MAX_OPEN_PER_GIVER: usize = 8;

#[derive(Debug, Clone, PartialEq)]
pub struct Out {
    pub to: u16,
    pub name: &'static str,
    pub payload: String,
}

pub struct Econ {
    eco: Economy,
    j: Journal,
    pids: BTreeMap<u16, String>,
    sent: BTreeMap<(String, u8), f64>,
    pub gives: u64,
    pub refused: u64,
    /// Off unless the server is run with `--quest-give`: a give that carries a quest-object claim (a 6th word) is then ignored, exactly
    /// as before the feature existed.
    pub quest_give: bool,
    pub refused_quest: u64, // quest-object gives refused (to nobody in the party, a bad claim)
    /// Quest objects that went into custody for a party member: (form, receiver pid), drained by the server into the campaign's
    /// quest-item record (questitems.rs `moved`): the receiver carries it now.
    pub quest_moves: Vec<(u32, String)>,
}

fn valid_pid(p: &str) -> bool {
    (8..=64).contains(&p.len()) && p.bytes().all(|c| c.is_ascii_hexdigit())
}

fn valid_req(r: &str) -> bool {
    (1..=40).contains(&r.len()) && r.bytes().all(|c| c.is_ascii_alphanumeric() || c == b'-' || c == b'_')
}

/// What must follow a quest object to the other game: `q:<quest 8 hex>/<alias id>` entries, comma-separated, at most 8.
pub fn valid_meta(m: &str) -> bool {
    let items: Vec<&str> = m.split(',').collect();
    (1..=8).contains(&items.len())
        && items.iter().all(|i| {
            i.strip_prefix("q:").and_then(|r| r.split_once('/')).is_some_and(|(q, a)| q.len() == 8 && q.bytes().all(|c| c.is_ascii_hexdigit()) && (1..=4).contains(&a.len()) && a.bytes().all(|c| c.is_ascii_digit()))
        })
}

fn meta_suffix(m: &str) -> String {
    if m.is_empty() {
        String::new()
    } else {
        format!(" {m}")
    }
}

fn party(pid: &str) -> String {
    format!("pid:{pid}")
}

impl Econ {
    /// Opens (or creates) the journal at `path`, replays it and checks the books; memory only with `None`.
    pub fn open(path: Option<PathBuf>) -> io::Result<Econ> {
        let (j, records) = match path {
            Some(p) => {
                let (j, rep) = Journal::open(&p)?;
                (j, rep.records)
            }
            None => (Journal::memory(), Vec::new()),
        };
        let mut eco = Economy::default();
        for r in &records {
            eco.apply(r);
        }
        eco.verify().map_err(|e| io::Error::new(io::ErrorKind::InvalidData, format!("economy: {e}")))?;
        Ok(Econ { eco, j, pids: BTreeMap::new(), sent: BTreeMap::new(), gives: 0, refused: 0, quest_give: false, refused_quest: 0, quest_moves: Vec::new() })
    }

    pub fn state(&self, op: &str) -> Option<EscrowState> {
        self.eco.escrow(op).map(|e| e.state)
    }

    /// Gives not finished (the record owes something to someone).
    pub fn open_escrows(&self) -> usize {
        self.eco.escrows().filter(|e| matches!(e.state, EscrowState::Open | EscrowState::Taken | EscrowState::Returning)).count()
    }

    pub fn delivered(&self) -> usize {
        self.eco.escrows().filter(|e| e.state == EscrowState::Delivered).count()
    }

    pub fn on_leave(&mut self, id: u16) {
        self.pids.remove(&id);
    }

    /// Is this form out of the player's hands for a loadout (loadout.rs)? It is if the player has it in a give not yet finished
    /// (the item is leaving, or owed back to them), or if it is a quest object (any give of it carried a quest claim: party-owned,
    /// never in a loadout).
    pub fn form_locked(&self, pid: &str, form: u32) -> bool {
        let asset = format!("form:{form:08X}");
        let me = party(pid);
        self.eco.escrows().any(|e| {
            e.asset.eq_ignore_ascii_case(&asset)
                && (!e.meta.is_empty() || (e.from == me && matches!(e.state, EscrowState::Open | EscrowState::Taken | EscrowState::Returning)))
        })
    }

    fn session_of(&self, pid: &str, joined: &[u16]) -> Option<u16> {
        joined.iter().copied().find(|id| self.pids.get(id).is_some_and(|p| p == pid))
    }

    fn pid_of_party(p: &str) -> &str {
        p.strip_prefix("pid:").unwrap_or(p)
    }

    /// One message about `op`, to `to`, unless the same was sent less than RESEND ago (`force`: always).
    fn say(&mut self, o: &mut Vec<Out>, to: u16, name: &'static str, payload: String, key: (&str, u8), now: f64, force: bool) {
        let k = (key.0.to_string(), key.1);
        if !force && self.sent.get(&k).is_some_and(|&t| now - t < RESEND) {
            return;
        }
        self.sent.insert(k, now);
        o.push(Out { to, name, payload });
    }

    /// What `pid` (session `id`) is owed, as messages.
    fn owed_to(&mut self, id: u16, pid: &str, applied: Option<&BTreeSet<String>>, now: f64, force: bool, o: &mut Vec<Out>) {
        let me = party(pid);
        let list = match applied {
            Some(a) => self.eco.owed_after_load(&me, a),
            None => self.eco.owed(&me),
        };
        for d in list {
            let (name, payload, tag) = match d.kind {
                DeliveryKind::Take => ("take", format!("{} {} {}", d.op, d.asset, d.qty), 0u8),
                DeliveryKind::Deliver => ("deliver", format!("{} {} {} {}{}", d.op, d.asset, d.qty, Self::pid_of_party(&d.other), meta_suffix(&d.meta)), 1),
                DeliveryKind::Return => ("return", format!("{} {} {}{}", d.op, d.asset, d.qty, meta_suffix(&d.meta)), 2),
            };
            self.say(o, id, name, payload, (&d.op, tag), now, force);
        }
    }

    /// A game's event at `now` (unix seconds); `joined` are the session ids in the party.
    pub fn on_event(&mut self, sender: u16, name: &str, payload: &str, now: f64, joined: &[u16]) -> Vec<Out> {
        let mut o = Vec::new();
        let t: Vec<&str> = payload.split_whitespace().collect();
        let Some(pid) = t.first().copied().filter(|p| valid_pid(p) && joined.contains(&sender)) else { return o };
        // a game is known by its pid; a new session of the same pid replaces the old
        self.pids.retain(|&id, p| id == sender || p != pid);
        self.pids.insert(sender, pid.to_string());
        let me = party(pid);
        let at = now as i64;
        match name {
            "tick" => self.owed_to(sender, pid, None, now, false, &mut o),
            "loaded" => {
                let applied: BTreeSet<String> = t[1..].iter().map(|s| s.to_string()).collect();
                self.sent.retain(|_, _| false);
                self.owed_to(sender, pid, Some(&applied), now, true, &mut o);
            }
            "give" => {
                let (req, to_pid, asset, qty, meta) = match t[..] {
                    [_, req, to_pid, asset, qty] => (req, to_pid, asset, qty, ""),
                    [_, req, to_pid, asset, qty, meta] if self.quest_give => (req, to_pid, asset, qty, meta),
                    _ => return o,
                };
                let Ok(qty) = qty.parse::<u64>() else { return o };
                let refuse = |why: &str| Out { to: sender, name: "refused", payload: format!("{req} {why}") };
                // the receiver by pid, or by session id as "#<id>" (a game knows who is in the party by session id, not by pid)
                let by_session = to_pid.strip_prefix('#').and_then(|n| n.parse::<u16>().ok()).and_then(|n| self.pids.get(&n).cloned());
                let to_pid: &str = match (&by_session, to_pid.starts_with('#')) {
                    (Some(p), _) => p.as_str(),
                    (None, true) => return vec![refuse("nobody")],
                    (None, false) => to_pid,
                };
                if !valid_req(req) || !valid_pid(to_pid) {
                    return o;
                }
                // a quest object (what its aliases are, carried so the receiving game's alias follows the item): not gold, a real claim
                if !meta.is_empty() && (!valid_meta(meta) || asset == "gold") {
                    self.refused += 1;
                    return vec![refuse("malformed")];
                }
                let op = format!("{pid}/{req}");
                let known = self.eco.escrow(&op).is_some();
                if !known {
                    if self.session_of(to_pid, joined).is_none() || to_pid == pid {
                        self.refused += 1;
                        if !meta.is_empty() {
                            // a quest object goes only between members of the party: never to anyone else
                            self.refused_quest += 1;
                            println!("econ: refused a quest-object give {pid}/{req} {asset} to {to_pid}: not a member of the party");
                        }
                        return vec![refuse("nobody")];
                    }
                    let open = self.eco.escrows().filter(|e| e.from == me && matches!(e.state, EscrowState::Open | EscrowState::Taken)).count();
                    if open >= MAX_OPEN_PER_GIVER {
                        self.refused += 1;
                        return vec![refuse("busy")];
                    }
                }
                match self.eco.escrow_open_meta(&mut self.j, &op, &me, &party(to_pid), asset, qty, meta, pid, at) {
                    Err(why) => {
                        self.refused += 1;
                        return vec![refuse(why)];
                    }
                    Ok((e, fresh)) => {
                        if fresh {
                            self.gives += 1;
                        }
                        match e.state {
                            EscrowState::Open => self.owed_to(sender, pid, None, now, fresh, &mut o),
                            EscrowState::Taken => {
                                if let Some(r) = self.session_of(to_pid, joined) {
                                    let to_pid = to_pid.to_string();
                                    self.owed_to(r, &to_pid, None, now, false, &mut o);
                                }
                            }
                            EscrowState::Delivered | EscrowState::Returned => o.push(Out { to: sender, name: "done", payload: op }),
                            EscrowState::Cancelled | EscrowState::Returning => o.push(refuse("cancelled")),
                        }
                    }
                }
            }
            "taken" => {
                let Some(op) = t.get(1) else { return o };
                let Some(e) = self.eco.escrow(op).cloned() else { return o };
                if e.from != me {
                    return o;
                }
                if self.eco.escrow_taken(&mut self.j, op, at).is_ok() {
                    if let Some(form) = e.asset.strip_prefix("form:").and_then(|f| u32::from_str_radix(f, 16).ok()).filter(|_| !e.meta.is_empty()) {
                        self.quest_moves.push((form, Self::pid_of_party(&e.to).to_string()));
                    }
                    if let Some(r) = self.session_of(Self::pid_of_party(&e.to), joined) {
                        let to = Self::pid_of_party(&e.to).to_string();
                        self.owed_to(r, &to, None, now, true, &mut o);
                    }
                }
            }
            "refuse" => {
                let Some(op) = t.get(1) else { return o };
                let Some(e) = self.eco.escrow(op).cloned() else { return o };
                if e.from == me && e.state == EscrowState::Open && self.eco.escrow_cancel(&mut self.j, op, t.get(2).unwrap_or(&"refused"), at).is_ok() {
                    o.push(Out { to: sender, name: "refused", payload: format!("{op} {}", t.get(2).unwrap_or(&"refused")) });
                }
            }
            "ack" => {
                let Some(op) = t.get(1) else { return o };
                let Some(e) = self.eco.escrow(op).cloned() else { return o };
                let mine = (e.to == me && e.state == EscrowState::Taken) || (e.from == me && e.state == EscrowState::Returning);
                if mine && matches!(self.eco.escrow_delivered(&mut self.j, op, at), Ok((_, true))) {
                    if let Some(g) = self.session_of(Self::pid_of_party(&e.from), joined) {
                        o.push(Out { to: g, name: "done", payload: op.to_string() });
                    }
                }
            }
            _ => {}
        }
        o
    }

    /// Every ~second: gives whose giver never took the item go stale.
    pub fn tick(&mut self, now: f64, joined: &[u16]) -> Vec<Out> {
        let mut o = Vec::new();
        let stale: Vec<(String, String)> = self.eco.escrows().filter(|e| e.state == EscrowState::Open && now - e.at as f64 > ASK_STALE).map(|e| (e.op.clone(), e.from.clone())).collect();
        for (op, from) in stale {
            if self.eco.escrow_cancel(&mut self.j, &op, "stale", now as i64).is_ok() {
                if let Some(g) = self.session_of(Self::pid_of_party(&from), joined) {
                    o.push(Out { to: g, name: "refused", payload: format!("{op} stale") });
                }
            }
        }
        o
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::realm::journal::tmp;

    const PA: &str = "aaaaaaaaaaaaaaaa";
    const PB: &str = "bbbbbbbbbbbbbbbb";
    const PC: &str = "cccccccccccccccc";
    const ITEM: &str = "form:0001397D";

    fn hello(e: &mut Econ, ids: &[(u16, &str)], now: f64) {
        let joined: Vec<u16> = ids.iter().map(|x| x.0).collect();
        for (id, pid) in ids {
            e.on_event(*id, "tick", pid, now, &joined);
        }
    }

    fn names(o: &[Out]) -> Vec<(u16, &'static str)> {
        o.iter().map(|x| (x.to, x.name)).collect()
    }

    #[test]
    fn a_form_in_a_give_in_flight_is_locked_for_a_loadout_until_it_is_delivered() {
        let mut e = Econ::open(None).unwrap();
        let j = [1u16, 2];
        hello(&mut e, &[(1, PA), (2, PB)], 0.0);
        assert!(!e.form_locked(PA, 0x1397D));
        e.on_event(1, "give", &format!("{PA} r1 {PB} {ITEM} 3"), 1.0, &j);
        assert!(e.form_locked(PA, 0x1397D), "asked: leaving the giver");
        assert!(!e.form_locked(PB, 0x1397D), "not the receiver's yet");
        assert!(!e.form_locked(PA, 0x12EB7), "another form");
        let op = format!("{PA}/r1");
        e.on_event(1, "taken", &format!("{PA} {op}"), 2.0, &j);
        assert!(e.form_locked(PA, 0x1397D));
        e.on_event(2, "ack", &format!("{PB} {op}"), 3.0, &j);
        assert!(!e.form_locked(PA, 0x1397D), "delivered: final");
    }

    #[test]
    fn a_give_that_carries_a_quest_claim_marks_the_form_a_quest_object() {
        let mut e = Econ::open(None).unwrap();
        e.quest_give = true;
        let j = [1u16, 2];
        hello(&mut e, &[(1, PA), (2, PB)], 0.0);
        e.on_event(1, "give", &format!("{PA} r1 {PB} {ITEM} 1 q:00012345/7"), 1.0, &j);
        let op = format!("{PA}/r1");
        e.on_event(1, "taken", &format!("{PA} {op}"), 2.0, &j);
        e.on_event(2, "ack", &format!("{PB} {op}"), 3.0, &j);
        assert!(e.form_locked(PB, 0x1397D), "delivered, but a quest object: party-owned, never in a loadout");
        assert!(e.form_locked(PA, 0x1397D));
    }

    #[test]
    fn a_give_goes_through_custody_and_every_step_is_idempotent() {
        let mut e = Econ::open(None).unwrap();
        let j = [1u16, 2];
        hello(&mut e, &[(1, PA), (2, PB)], 0.0);
        let o = e.on_event(1, "give", &format!("{PA} r1 {PB} {ITEM} 3"), 1.0, &j);
        assert_eq!(names(&o), [(1, "take")]);
        assert_eq!(o[0].payload, format!("{PA}/r1 {ITEM} 3"));
        assert_eq!(e.state(&format!("{PA}/r1")), Some(EscrowState::Open));
        // a retry of the ask within the resend gap says nothing new but is not an error; later it asks again
        assert!(e.on_event(1, "give", &format!("{PA} r1 {PB} {ITEM} 3"), 1.5, &j).iter().all(|x| x.name == "take"));
        // nothing is delivered before `taken`
        assert!(e.on_event(2, "tick", PB, 10.0, &j).is_empty());
        let op = format!("{PA}/r1");
        let o = e.on_event(1, "taken", &format!("{PA} {op}"), 11.0, &j);
        assert_eq!(names(&o), [(2, "deliver")]);
        assert_eq!(o[0].payload, format!("{op} {ITEM} 3 {PA}"));
        assert_eq!(e.state(&op), Some(EscrowState::Taken));
        // a repeated `taken` changes nothing; the deliver is replayed on the receiver's heartbeat until ack
        e.on_event(1, "taken", &format!("{PA} {op}"), 11.1, &j);
        assert_eq!(names(&e.on_event(2, "tick", PB, 20.0, &j)), [(2, "deliver")]);
        assert!(e.on_event(2, "tick", PB, 20.5, &j).is_empty(), "not again within the gap");
        // only the receiver's ack finishes it
        assert!(e.on_event(1, "ack", &format!("{PA} {op}"), 21.0, &j).is_empty());
        assert_eq!(e.state(&op), Some(EscrowState::Taken));
        let o = e.on_event(2, "ack", &format!("{PB} {op}"), 22.0, &j);
        assert_eq!(names(&o), [(1, "done")]);
        assert_eq!((e.state(&op), e.open_escrows(), e.delivered()), (Some(EscrowState::Delivered), 0, 1));
        assert!(e.on_event(2, "ack", &format!("{PB} {op}"), 23.0, &j).is_empty());
        assert!(e.on_event(2, "tick", PB, 40.0, &j).is_empty(), "nothing is replayed once acknowledged");
        // the ask repeated after it is done answers `done` and makes nothing
        let o = e.on_event(1, "give", &format!("{PA} r1 {PB} {ITEM} 3"), 50.0, &j);
        assert_eq!(names(&o), [(1, "done")]);
        assert_eq!(e.gives, 1);
    }

    #[test]
    fn a_give_is_validated_and_a_stranger_cannot_move_anyones_item() {
        let mut e = Econ::open(None).unwrap();
        let j = [1u16, 2, 3];
        hello(&mut e, &[(1, PA), (2, PB), (3, PC)], 0.0);
        let why = |o: Vec<Out>| o.first().map(|x| (x.name, x.payload.clone()));
        assert_eq!(why(e.on_event(1, "give", &format!("{PA} a {PA} {ITEM} 1"), 1.0, &j)), Some(("refused", "a nobody".into())));
        assert_eq!(why(e.on_event(1, "give", &format!("{PA} b dddddddddddddddd {ITEM} 1"), 1.0, &j)), Some(("refused", "b nobody".into())));
        assert_eq!(why(e.on_event(1, "give", &format!("{PA} c {PB} {ITEM} 0"), 1.0, &j)), Some(("refused", "c bad-amount".into())));
        assert_eq!(why(e.on_event(1, "give", &format!("{PA} d {PB} form:00000000 1"), 1.0, &j)), Some(("refused", "d malformed".into())));
        assert_eq!(why(e.on_event(1, "give", &format!("{PA} e {PB} sword 1"), 1.0, &j)), Some(("refused", "e malformed".into())));
        // the receiver by session id ("#2": what a game knows of the party) is the same escrow as by pid
        assert_eq!(why(e.on_event(1, "give", &format!("{PA} h #9 {ITEM} 1"), 1.0, &j)), Some(("refused", "h nobody".into())));
        assert_eq!(why(e.on_event(1, "give", &format!("{PA} g #2 {ITEM} 1"), 1.0, &j)), Some(("take", format!("{PA}/g {ITEM} 1"))));
        assert_eq!(e.eco.escrow(&format!("{PA}/g")).map(|x| x.to.clone()), Some(format!("pid:{PB}")));
        assert_ne!(why(e.on_event(1, "give", &format!("{PA} g {PB} {ITEM} 1"), 1.0, &j)).map(|x| x.0), Some("refused"), "the same ask by pid is the same escrow, not a conflict");
        // the same request id with other terms
        e.on_event(1, "give", &format!("{PA} f {PB} {ITEM} 1"), 1.0, &j);
        assert_eq!(why(e.on_event(1, "give", &format!("{PA} f {PB} {ITEM} 2"), 1.0, &j)), Some(("refused", "f conflict".into())));
        assert_eq!(why(e.on_event(1, "give", &format!("{PA} f {PC} {ITEM} 1"), 1.0, &j)), Some(("refused", "f conflict".into())));
        // a game cannot speak as another's pid (its session is bound to the pid it first used... the last session of a pid wins),
        // and cannot take, ack or refuse an op that isn't its own
        let op = format!("{PA}/f");
        assert!(e.on_event(3, "taken", &format!("{PC} {op}"), 2.0, &j).is_empty());
        assert_eq!(e.state(&op), Some(EscrowState::Open));
        e.on_event(1, "taken", &format!("{PA} {op}"), 3.0, &j);
        assert!(e.on_event(3, "ack", &format!("{PC} {op}"), 4.0, &j).is_empty());
        assert!(e.on_event(2, "refuse", &format!("{PB} {op} x"), 4.0, &j).is_empty());
        assert_eq!(e.state(&op), Some(EscrowState::Taken));
        // junk pids and a sender not in the party do nothing
        assert!(e.on_event(1, "give", &format!("zz r {PB} {ITEM} 1"), 5.0, &j).is_empty());
        assert!(e.on_event(9, "tick", PA, 5.0, &j).is_empty());
        // too many open at once
        for i in 0..8 {
            e.on_event(2, "give", &format!("{PB} m{i} {PA} {ITEM} 1"), 6.0, &j);
        }
        assert_eq!(why(e.on_event(2, "give", &format!("{PB} m9 {PA} {ITEM} 1"), 6.0, &j)), Some(("refused", "m9 busy".into())));
    }

    const QMETA: &str = "q:0001A2B3/5,q:0001A2B3/6";

    #[test]
    fn a_quest_object_goes_between_party_members_and_its_aliases_follow_it() {
        let mut e = Econ::open(None).unwrap();
        e.quest_give = true;
        let j = [1u16, 2];
        hello(&mut e, &[(1, PA), (2, PB)], 0.0);
        let op = format!("{PA}/qo");
        let o = e.on_event(1, "give", &format!("{PA} qo {PB} {ITEM} 1 {QMETA}"), 1.0, &j);
        assert_eq!(names(&o), [(1, "take")]);
        assert_eq!(o[0].payload, format!("{op} {ITEM} 1"), "the giver is only asked to take it");
        // the claim is kept with the escrow and comes with every delivery
        let o = e.on_event(1, "taken", &format!("{PA} {op}"), 2.0, &j);
        assert_eq!(o[0].payload, format!("{op} {ITEM} 1 {PA} {QMETA}"));
        assert_eq!(e.eco.escrow(&op).unwrap().meta, QMETA);
        assert_eq!(e.quest_moves, vec![(0x1397D, PB.to_string())], "the campaign's quest-item record is told the receiver carries it now");
        // replayed with it, and replayed after a load that lacks it
        assert_eq!(e.on_event(2, "tick", PB, 20.0, &j)[0].payload, format!("{op} {ITEM} 1 {PA} {QMETA}"));
        e.on_event(2, "ack", &format!("{PB} {op}"), 21.0, &j);
        let o = e.on_event(2, "loaded", PB, 22.0, &j);
        assert_eq!(o[0].payload, format!("{op} {ITEM} 1 {PA} {QMETA}"));
        // the same request with other claims is a conflict; a repeat with the same is the same escrow
        let why = |o: Vec<Out>| o.first().map(|x| (x.name, x.payload.clone()));
        assert_eq!(why(e.on_event(1, "give", &format!("{PA} qo {PB} {ITEM} 1 q:0001A2B3/9"), 30.0, &j)), Some(("refused", "qo conflict".into())));
        assert_ne!(why(e.on_event(1, "give", &format!("{PA} qo {PB} {ITEM} 1 {QMETA}"), 30.0, &j)).map(|x| x.0), Some("refused"));
        // a cancelled-after-taken give returns the item to the giver with the claim, so their alias follows it back
        e.on_event(1, "give", &format!("{PA} qp {PB} {ITEM} 1 q:0001A2B3/5"), 40.0, &j);
        let op2 = format!("{PA}/qp");
        e.on_event(1, "taken", &format!("{PA} {op2}"), 41.0, &j);
        e.eco.escrow_cancel(&mut e.j, &op2, "t", 42).unwrap();
        let o = e.on_event(1, "tick", PA, 50.0, &j);
        assert_eq!(names(&o), [(1, "return")]);
        assert_eq!(o[0].payload, format!("{op2} {ITEM} 1 q:0001A2B3/5"));
    }

    #[test]
    fn with_quest_give_off_a_give_with_a_claim_is_ignored_as_before() {
        let mut e = Econ::open(None).unwrap();
        let j = [1u16, 2];
        hello(&mut e, &[(1, PA), (2, PB)], 0.0);
        assert!(e.on_event(1, "give", &format!("{PA} qo {PB} {ITEM} 1 {QMETA}"), 1.0, &j).is_empty(), "the 6-word give is not understood: no reply, nothing opened");
        assert_eq!(e.open_escrows(), 0);
        assert_eq!((e.gives, e.refused, e.refused_quest), (0, 0, 0));
        // the 5-word give is untouched
        let o = e.on_event(1, "give", &format!("{PA} u {PB} {ITEM} 1"), 2.0, &j);
        assert_eq!(names(&o), [(1, "take")]);
        e.on_event(1, "taken", &format!("{PA} {PA}/u"), 3.0, &j);
        assert_eq!(e.on_event(2, "tick", PB, 10.0, &j)[0].payload, format!("{PA}/u {ITEM} 1 {PA}"));
    }

    #[test]
    fn a_quest_object_is_never_given_outside_the_party_and_a_bad_claim_is_refused() {
        let mut e = Econ::open(None).unwrap();
        e.quest_give = true;
        let j = [1u16, 2];
        hello(&mut e, &[(1, PA), (2, PB)], 0.0);
        let why = |o: Vec<Out>| o.first().map(|x| (x.name, x.payload.clone()));
        // to a player who is not here (not in the party), or to oneself
        assert_eq!(why(e.on_event(1, "give", &format!("{PA} a {PC} {ITEM} 1 {QMETA}"), 1.0, &j)), Some(("refused", "a nobody".into())));
        assert_eq!(why(e.on_event(1, "give", &format!("{PA} b {PA} {ITEM} 1 {QMETA}"), 1.0, &j)), Some(("refused", "b nobody".into())));
        assert_eq!(e.refused_quest, 2);
        // a claim that isn't one, or on gold
        for (i, m) in ["x:1", "q:0001A2B3", "q:0001A2B3/", "q:0001A2B/5", "q:0001A2B3/5x", "q:0001A2B3/5,", "q:ZZZZZZZZ/1"].iter().enumerate() {
            assert_eq!(why(e.on_event(1, "give", &format!("{PA} m{i} {PB} {ITEM} 1 {m}"), 2.0, &j)), Some(("refused", format!("m{i} malformed"))), "{m}");
        }
        assert_eq!(why(e.on_event(1, "give", &format!("{PA} g {PB} gold 5 {QMETA}"), 2.0, &j)), Some(("refused", "g malformed".into())));
        let nine = (0..9).map(|i| format!("q:0001A2B3/{i}")).collect::<Vec<_>>().join(",");
        assert_eq!(why(e.on_event(1, "give", &format!("{PA} n {PB} {ITEM} 1 {nine}"), 2.0, &j)), Some(("refused", "n malformed".into())));
        assert!(valid_meta(QMETA) && !valid_meta("") && !valid_meta(","));
        // nothing was opened by any of it
        assert_eq!(e.open_escrows(), 0);
        // an ordinary (unique, non-quest) item has no claim and is given exactly as before
        let o = e.on_event(1, "give", &format!("{PA} u {PB} {ITEM} 1"), 3.0, &j);
        assert_eq!(names(&o), [(1, "take")]);
        e.on_event(1, "taken", &format!("{PA} {PA}/u"), 4.0, &j);
        assert_eq!(e.on_event(2, "tick", PB, 10.0, &j)[0].payload, format!("{PA}/u {ITEM} 1 {PA}"), "no claim: nothing follows it");
    }

    #[test]
    fn the_claim_survives_a_restart_in_the_journal() {
        let p = tmp("econ-meta-restart");
        let j = [1u16, 2];
        let op = format!("{PA}/qr");
        {
            let mut e = Econ::open(Some(p.clone())).unwrap();
            e.quest_give = true;
            hello(&mut e, &[(1, PA), (2, PB)], 0.0);
            e.on_event(1, "give", &format!("{PA} qr {PB} {ITEM} 1 {QMETA}"), 1.0, &j);
            e.on_event(1, "taken", &format!("{PA} {op}"), 2.0, &j);
        }
        let mut e = Econ::open(Some(p.clone())).unwrap();
        e.quest_give = true;
        hello(&mut e, &[(1, PA), (2, PB)], 100.0);
        let o = e.on_event(2, "tick", PB, 105.0, &j);
        assert_eq!(o[0].payload, format!("{op} {ITEM} 1 {PA} {QMETA}"));
        let _ = std::fs::remove_dir_all(p.parent().unwrap());
    }

    #[test]
    fn a_refusal_before_taken_moves_nothing_and_a_cancel_after_it_returns_the_item() {
        let mut e = Econ::open(None).unwrap();
        let j = [1u16, 2];
        hello(&mut e, &[(1, PA), (2, PB)], 0.0);
        e.on_event(1, "give", &format!("{PA} n {PB} {ITEM} 5"), 1.0, &j);
        let op = format!("{PA}/n");
        let o = e.on_event(1, "refuse", &format!("{PA} {op} lack"), 2.0, &j);
        assert_eq!(o[0].payload, format!("{op} lack"));
        assert_eq!((e.state(&op), e.open_escrows()), (Some(EscrowState::Cancelled), 0));
        assert!(e.on_event(1, "tick", PA, 20.0, &j).is_empty(), "no more takes");
        // a give taken, then cancelled by the server: owed back to the giver, replayed until the giver's ack
        e.on_event(1, "give", &format!("{PA} p {PB} {ITEM} 2"), 30.0, &j);
        let op2 = format!("{PA}/p");
        e.on_event(1, "taken", &format!("{PA} {op2}"), 31.0, &j);
        e.eco.escrow_cancel(&mut e.j, &op2, "test", 32).unwrap();
        assert_eq!(e.state(&op2), Some(EscrowState::Returning));
        let o = e.on_event(1, "tick", PA, 40.0, &j);
        assert_eq!(names(&o), [(1, "return")]);
        assert!(e.on_event(2, "tick", PB, 40.0, &j).is_empty(), "the receiver is owed nothing now");
        e.on_event(1, "ack", &format!("{PA} {op2}"), 41.0, &j);
        assert_eq!((e.state(&op2), e.open_escrows()), (Some(EscrowState::Returned), 0));
        // a delivered give can't be cancelled
        e.on_event(1, "give", &format!("{PA} q {PB} {ITEM} 1"), 50.0, &j);
        let op3 = format!("{PA}/q");
        e.on_event(1, "taken", &format!("{PA} {op3}"), 51.0, &j);
        e.on_event(2, "ack", &format!("{PB} {op3}"), 52.0, &j);
        assert_eq!(e.eco.escrow_cancel(&mut e.j, &op3, "late", 53).err(), Some("delivered"));
    }

    #[test]
    fn an_ask_nobody_answers_goes_stale_and_a_late_taken_is_still_honoured() {
        let mut e = Econ::open(None).unwrap();
        let j = [1u16, 2];
        hello(&mut e, &[(1, PA), (2, PB)], 0.0);
        e.on_event(1, "give", &format!("{PA} s {PB} {ITEM} 5"), 1.0, &j);
        let op = format!("{PA}/s");
        assert!(e.tick(60.0, &j).is_empty());
        let o = e.tick(1.0 + ASK_STALE + 1.0, &j);
        assert_eq!(o[0].payload, format!("{op} stale"));
        assert_eq!(e.state(&op), Some(EscrowState::Cancelled));
        // the giver's game had removed it after all: the item is gone from them, so it is in custody and delivered
        let o = e.on_event(1, "taken", &format!("{PA} {op}"), 200.0, &j);
        assert_eq!(names(&o), [(2, "deliver")]);
        assert_eq!(e.state(&op), Some(EscrowState::Taken));
    }

    #[test]
    fn the_record_survives_a_restart_and_a_torn_write_moves_the_item_once() {
        let p = tmp("econ-restart");
        let j = [1u16, 2];
        let op = format!("{PA}/w");
        {
            let mut e = Econ::open(Some(p.clone())).unwrap();
            e.quest_give = true;
            hello(&mut e, &[(1, PA), (2, PB)], 0.0);
            e.on_event(1, "give", &format!("{PA} w {PB} {ITEM} 4"), 1.0, &j);
            e.on_event(1, "taken", &format!("{PA} {op}"), 2.0, &j);
        }
        {
            let mut e = Econ::open(Some(p.clone())).unwrap();
            assert_eq!(e.state(&op), Some(EscrowState::Taken));
            // the server was down; the receiver comes back as another session and is owed the delivery
            let j2 = [1u16, 7];
            hello(&mut e, &[(1, PA), (7, PB)], 100.0);
            let o = e.on_event(7, "tick", PB, 105.0, &j2);
            assert_eq!(names(&o), [(7, "deliver")]);
            // a write that fails half way: nothing was answered, the retry after the restart does it once
            e.j.fail_after = Some(10);
            assert!(e.on_event(7, "ack", &format!("{PB} {op}"), 106.0, &j2).is_empty());
            assert_eq!(e.state(&op), Some(EscrowState::Taken));
        }
        let mut e = Econ::open(Some(p.clone())).unwrap();
        assert_eq!(e.state(&op), Some(EscrowState::Taken));
        let j3 = [1u16, 8];
        hello(&mut e, &[(1, PA), (8, PB)], 200.0);
        e.on_event(8, "ack", &format!("{PB} {op}"), 201.0, &j3);
        e.on_event(8, "ack", &format!("{PB} {op}"), 202.0, &j3);
        assert_eq!((e.state(&op), e.delivered()), (Some(EscrowState::Delivered), 1));
        let _ = std::fs::remove_dir_all(p.parent().unwrap());
    }

    #[test]
    fn loading_an_older_save_replays_the_removal_and_the_delivery_it_lacks() {
        let mut e = Econ::open(None).unwrap();
        let j = [1u16, 2];
        hello(&mut e, &[(1, PA), (2, PB)], 0.0);
        let op = format!("{PA}/o");
        e.on_event(1, "give", &format!("{PA} o {PB} {ITEM} 3"), 1.0, &j);
        e.on_event(1, "taken", &format!("{PA} {op}"), 2.0, &j);
        e.on_event(2, "ack", &format!("{PB} {op}"), 3.0, &j);
        assert_eq!(e.state(&op), Some(EscrowState::Delivered));
        // the giver reloads a save from before the give: it lacks t:op, so the removal is owed again (at once, ignoring the gap)
        let o = e.on_event(1, "loaded", PA, 3.5, &j);
        assert_eq!(names(&o), [(1, "take")]);
        // ... and a save that has applied it is owed nothing
        assert!(e.on_event(1, "loaded", &format!("{PA} t:{op}"), 3.6, &j).is_empty());
        // the receiver reloads an older save: the delivery it was given is replayed
        let o = e.on_event(2, "loaded", PB, 4.0, &j);
        assert_eq!(names(&o), [(2, "deliver")]);
        assert!(e.on_event(2, "loaded", &format!("{PB} d:{op}"), 4.1, &j).is_empty());
        // a give returned: an old save needs the removal then the return, in that order
        let op2 = format!("{PA}/x");
        e.on_event(1, "give", &format!("{PA} x {PB} {ITEM} 1"), 5.0, &j);
        e.on_event(1, "taken", &format!("{PA} {op2}"), 6.0, &j);
        e.eco.escrow_cancel(&mut e.j, &op2, "t", 7).unwrap();
        e.on_event(1, "ack", &format!("{PA} {op2}"), 8.0, &j);
        assert_eq!(e.state(&op2), Some(EscrowState::Returned));
        let o = e.on_event(1, "loaded", &format!("{PA} t:{op}"), 9.0, &j);
        assert_eq!(names(&o), [(1, "take"), (1, "return")]);
        assert!(o[0].payload.starts_with(&op2) && o[1].payload.starts_with(&op2));
        let o = e.on_event(1, "loaded", &format!("{PA} t:{op} t:{op2}"), 9.5, &j);
        assert_eq!(names(&o), [(1, "return")]);
    }

    /// A game as it keeps its side: an inventory and the ops its save has applied, with saves and loads.
    #[derive(Clone, Default)]
    struct Game {
        id: u16,
        pid: String,
        items: i64,
        applied: BTreeSet<String>,
        saved: Option<(i64, BTreeSet<String>)>,
    }

    impl Game {
        fn handle(&mut self, m: &Out) -> Vec<(&'static str, String)> {
            let t: Vec<&str> = m.payload.split_whitespace().collect();
            let pid = self.pid.clone();
            match m.name {
                "take" => {
                    let (op, qty) = (t[0], t[2].parse::<i64>().unwrap());
                    if self.applied.contains(&format!("t:{op}")) {
                        vec![("taken", format!("{pid} {op}"))]
                    } else if self.items < qty {
                        vec![("refuse", format!("{pid} {op} lack"))]
                    } else {
                        self.items -= qty;
                        self.applied.insert(format!("t:{op}"));
                        vec![("taken", format!("{pid} {op}"))]
                    }
                }
                "deliver" | "return" => {
                    let (op, qty) = (t[0], t[2].parse::<i64>().unwrap());
                    let key = format!("{}:{op}", if m.name == "deliver" { "d" } else { "r" });
                    if self.applied.insert(key) {
                        self.items += qty;
                    }
                    vec![("ack", format!("{pid} {op}"))]
                }
                _ => vec![],
            }
        }
        fn loaded(&self) -> (&'static str, String) {
            let mut s = self.pid.clone();
            for a in &self.applied {
                s.push(' ');
                s.push_str(a);
            }
            ("loaded", s)
        }
    }

    /// Two games and the server through lost, repeated and delayed messages, crashes of either and of the server, and
    /// saves loaded from before a give: after things settle every item is in exactly one place and each give was applied
    /// once to each side's final state.
    #[test]
    fn nothing_is_duplicated_or_lost_through_loss_crashes_restarts_and_old_saves() {
        let mut seed = 0x9E3779B97F4A7C15u64;
        let mut rnd = move || {
            seed ^= seed << 13;
            seed ^= seed >> 7;
            seed ^= seed << 17;
            (seed >> 11) as f64 / (1u64 << 53) as f64
        };
        for round in 0..300 {
            let p = tmp(&format!("econ-sim-{round}"));
            let mut e = Econ::open(Some(p.clone())).unwrap();
            let mut g = [Game { id: 1, pid: PA.into(), items: 10, ..Default::default() }, Game { id: 2, pid: PB.into(), items: 0, ..Default::default() }];
            let mut online = [true, true];
            let asks = [("q1", 3i64), ("q2", 4), ("q3", 20), ("q4", 2)];
            let mut next_ask = 0usize;
            let mut up: Vec<(f64, usize, &'static str, String)> = vec![];
            let mut down: Vec<(f64, Out)> = vec![];
            let mut now = 0.0;
            let joined = |online: &[bool; 2], g: &[Game; 2]| -> Vec<u16> { (0..2).filter(|&i| online[i]).map(|i| g[i].id).collect() };
            for step in 0..1500 {
                now += 0.25;
                if step % 8 == 0 {
                    for i in 0..2 {
                        if online[i] {
                            up.push((now + 0.1, i, "tick", g[i].pid.clone()));
                        }
                    }
                }
                if step % 12 == 5 && next_ask < asks.len() * 2 && online[0] {
                    let (req, n) = asks[next_ask % asks.len()];
                    up.push((now + 0.1, 0, "give", format!("{PA} {req} {PB} {ITEM} {n}")));
                    next_ask += 1;
                }
                // troubles
                if rnd() < 0.004 {
                    let i = (rnd() * 2.0) as usize;
                    if online[i] {
                        online[i] = false;
                        e.on_leave(g[i].id);
                    }
                }
                if rnd() < 0.05 {
                    let i = (rnd() * 2.0) as usize;
                    if !online[i] {
                        online[i] = true;
                        g[i].id += 10;
                        let l = g[i].loaded();
                        up.push((now + 0.1, i, l.0, l.1));
                    }
                }
                if rnd() < 0.01 {
                    let i = (rnd() * 2.0) as usize;
                    g[i].saved = Some((g[i].items, g[i].applied.clone()));
                }
                if rnd() < 0.006 {
                    // load a save (the older one, if there is one): the inventory and the applied set go back
                    let i = (rnd() * 2.0) as usize;
                    if let Some((items, applied)) = g[i].saved.clone() {
                        g[i].items = items;
                        g[i].applied = applied;
                        if online[i] {
                            let l = g[i].loaded();
                            up.push((now + 0.1, i, l.0, l.1));
                        }
                    }
                }
                if rnd() < 0.003 {
                    e = Econ::open(Some(p.clone())).unwrap();
                    for i in 0..2 {
                        if online[i] {
                            e.pids.insert(g[i].id, g[i].pid.clone());
                        }
                    }
                }
                let mut arrived = vec![];
                up.retain(|m| {
                    if m.0 <= now {
                        arrived.push(m.clone());
                        false
                    } else {
                        true
                    }
                });
                for (_, i, name, payload) in arrived {
                    if !online[i] || rnd() < 0.15 {
                        continue;
                    }
                    let reps = if rnd() < 0.15 { 2 } else { 1 };
                    for _ in 0..reps {
                        let j = joined(&online, &g);
                        for r in e.on_event(g[i].id, name, &payload, now + 1000.0, &j) {
                            down.push((now + 0.1 + rnd() * 0.5, r));
                        }
                    }
                }
                let j = joined(&online, &g);
                for r in e.tick(now + 1000.0, &j) {
                    down.push((now + 0.1, r));
                }
                let mut due = vec![];
                down.retain(|m| {
                    if m.0 <= now {
                        due.push(m.1.clone());
                        false
                    } else {
                        true
                    }
                });
                for m in due {
                    for i in 0..2 {
                        if m.to != g[i].id || !online[i] || rnd() < 0.15 {
                            continue;
                        }
                        let reps = if rnd() < 0.15 { 2 } else { 1 };
                        for _ in 0..reps {
                            for (name, payload) in g[i].handle(&m) {
                                up.push((now + 0.1 + rnd() * 0.3, i, name, payload));
                            }
                        }
                    }
                }
            }
            // settle: no more trouble, every game loads (its current state) and heartbeats
            online = [true, true];
            let mut msgs: Vec<Out> = vec![];
            for _ in 0..600 {
                now += 0.5;
                let j = joined(&online, &g);
                let mut ups: Vec<(usize, &'static str, String)> = vec![];
                for i in 0..2 {
                    ups.push((i, "tick", g[i].pid.clone()));
                }
                if now < 3.0 {
                    for i in 0..2 {
                        let l = g[i].loaded();
                        ups.push((i, l.0, l.1));
                    }
                }
                for m in std::mem::take(&mut msgs) {
                    for i in 0..2 {
                        if m.to == g[i].id {
                            for (name, payload) in g[i].handle(&m) {
                                ups.push((i, name, payload));
                            }
                        }
                    }
                }
                for (i, name, payload) in ups {
                    msgs.extend(e.on_event(g[i].id, name, &payload, now + 5000.0, &j));
                }
                msgs.extend(e.tick(now + 5000.0, &j));
            }
            assert_eq!(g[0].items + g[1].items, 10, "round {round}: every item is in one place");
            let mut moved = 0;
            for esc in e.eco.escrows() {
                let (t, d) = (g[0].applied.contains(&format!("t:{}", esc.op)), g[1].applied.contains(&format!("d:{}", esc.op)));
                match esc.state {
                    EscrowState::Delivered => {
                        assert!(t && d, "round {round}: {} delivered but applied removal {t} addition {d}", esc.op);
                        moved += esc.qty as i64;
                    }
                    EscrowState::Cancelled | EscrowState::Open => assert!(!d, "round {round}: {} was never taken yet was added", esc.op),
                    _ => {}
                }
            }
            assert_eq!(g[1].items, moved, "round {round}: the receiver has exactly what was delivered");
            assert_eq!(e.open_escrows(), 0, "round {round}: everything ended");
            let _ = std::fs::remove_dir_all(p.parent().unwrap());
        }
    }
}
