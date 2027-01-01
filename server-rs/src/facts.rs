//! The fact ledger (docs/design/delivery.md "Fact ledger"): the latest fact per subject for the fact kinds that had no server
//! record, replayed to every game that joins (resumed or not), persisted with the campaign, bounded.
//!
//! A fact arrives as the ModEvent a game already sends (restamped with its sender, maybe stamped with a tick), is kept as those
//! exact bytes and relayed as before; a replay is the same bytes, so a game applies it the way it applies the live one
//! (idempotently). Kinds (`KINDS`): (namespace, name that sets it, name that retracts it). The subject is the payload's first
//! hex token (a form id or a NetId).
//!
//!   shieldkin.death  dead "<wire id>"   an actor died, whoever or whatever killed it (DeathRelay.cpp)
//!                    alive "<wire id>"  ... and is alive again (resurrected, its cell reset): the fact is retracted
//!   shieldkin.seat   sit "<pid> <form>"  a player sits in a furniture (client/src/SeatRules.h): every other game seats that player's
//!                    body in the same furniture and in no other (avatar-interactions.md A15; sit-chair batch-1118-0937)
//!                    stand "<pid>"       ... and got up: retracted. Forgotten when the player leaves for good (`forget`).

use std::collections::{BTreeMap, VecDeque};
use std::path::PathBuf;

use crate::world;

/// (namespace, set, retract)
pub const KINDS: &[(&str, &str, &str)] = &[("shieldkin.death", "dead", "alive"), (SEAT_NS, "sit", "stand")];
/// A player's seat (the subject is its player id).
pub const SEAT_NS: &str = "shieldkin.seat";
/// The most subjects kept; past it the oldest fact goes (logged by the caller through `evicted`).
pub const CAP: usize = 65536;

#[derive(Debug, PartialEq)]
pub enum Verdict {
    /// Not a fact kind: the caller relays it as before.
    NotAFact,
    /// Kept (or retracted): relay it as before.
    Kept,
    /// Malformed (no subject): relay it as before, not kept.
    Unkept,
}

struct Fact {
    bytes: Vec<u8>,
    at: f64,    // server seconds when it was recorded (expiry)
    order: u64, // arrival order (replay order, eviction)
}

#[derive(Default)]
pub struct Facts {
    facts: BTreeMap<(String, u32), Fact>, // (namespace, subject) -> the latest set fact
    order: VecDeque<(u64, (String, u32))>, // arrival order, for eviction (stale entries skipped)
    next: u64,
    ttl: Option<f64>, // a realm forgets a death after this long (its NPCs respawn); a campaign keeps it
    path: Option<PathBuf>,
    pub kept: u64,
    pub retracted: u64,
    pub evicted: u64,
    pub replayed: u64,
}

/// The subject of a fact's payload (its first hex token: a form id or a NetId).
pub fn subject_of(payload: &str) -> Option<u32> {
    subject(payload)
}

fn subject(payload: &str) -> Option<u32> {
    u32::from_str_radix(payload.split_whitespace().next()?, 16).ok().filter(|&f| f != 0)
}

impl Facts {
    /// Kept in `path` (the campaign's facts.txt: one event per line, hex) and restored from it. `ttl`: forget a fact this many
    /// seconds after it was recorded (None: never).
    pub fn open(path: Option<PathBuf>, ttl: Option<f64>) -> Facts {
        let mut f = Facts { path, ttl, ..Default::default() };
        if let Some(text) = f.path.as_ref().and_then(|p| std::fs::read_to_string(p).ok()) {
            for line in text.lines() {
                let bytes: Option<Vec<u8>> = (0..line.len() / 2).map(|i| u8::from_str_radix(line.get(2 * i..2 * i + 2)?, 16).ok()).collect();
                if let Some(b) = bytes {
                    f.on_event(&b, 0.0);
                }
            }
            f.kept = 0;
        }
        f
    }

    pub fn len(&self) -> usize {
        self.facts.len()
    }

    pub fn is_empty(&self) -> bool {
        self.facts.is_empty()
    }

    /// A ModEvent (already restamped with its sender) at server time `now`.
    pub fn on_event(&mut self, bytes: &[u8], now: f64) -> Verdict {
        let Some(e) = world::decode(bytes) else { return Verdict::NotAFact };
        let Some(&(ns, set, retract)) = KINDS.iter().find(|k| k.0 == e.ns && (k.1 == e.name || k.2 == e.name)) else { return Verdict::NotAFact };
        let Some(subj) = subject(&e.payload) else { return Verdict::Unkept };
        // a game may only say its own seat: one naming another player is not kept (the games refuse it too, SeatRules.h Parse), or a
        // modified client could replace a mate's seat in the ledger and a joiner would never see that mate's body seated
        if ns == SEAT_NS && subj != u32::from(e.sender) {
            return Verdict::Unkept;
        }
        let key = (ns.to_string(), subj);
        if e.name == retract {
            if self.facts.remove(&key).is_some() {
                self.retracted += 1;
                self.save();
            }
            return Verdict::Kept;
        }
        debug_assert_eq!(e.name, set);
        self.next += 1;
        self.facts.insert(key.clone(), Fact { bytes: bytes.to_vec(), at: now, order: self.next });
        self.order.push_back((self.next, key));
        self.kept += 1;
        while self.facts.len() > CAP {
            let Some((ord, k)) = self.order.pop_front() else { break };
            if self.facts.get(&k).is_some_and(|f| f.order == ord) {
                self.facts.remove(&k);
                self.evicted += 1;
            }
        }
        if self.order.len() > CAP * 2 {
            let facts = &self.facts;
            self.order.retain(|(ord, k)| facts.get(k).is_some_and(|f| f.order == *ord));
        }
        self.save();
        Verdict::Kept
    }

    /// Whether the ledger holds a set fact of this kind about the subject (a death the server has).
    pub fn has(&self, ns: &str, subj: u32) -> bool {
        self.facts.contains_key(&(ns.to_string(), subj))
    }

    /// A runtime-spawned actor is gone: its facts go with it.
    pub fn forget_subject(&mut self, subj: u32) {
        let before = self.facts.len();
        self.facts.retain(|k, _| k.1 != subj);
        if self.facts.len() != before {
            self.save();
        }
    }

    /// One kind's fact about a subject goes (a player's seat when it leaves for good). Returns whether there was one.
    pub fn forget(&mut self, ns: &str, subj: u32) -> bool {
        let gone = self.facts.remove(&(ns.to_string(), subj)).is_some();
        if gone {
            self.save();
        }
        gone
    }

    /// Facts past their time (a realm's): forgotten. Returns how many.
    pub fn expire(&mut self, now: f64) -> usize {
        let Some(ttl) = self.ttl else { return 0 };
        let before = self.facts.len();
        self.facts.retain(|_, f| now - f.at <= ttl);
        let n = before - self.facts.len();
        if n > 0 {
            self.save();
        }
        n
    }

    /// What a joining game is told, in the order the facts happened.
    pub fn replay(&mut self) -> Vec<Vec<u8>> {
        let mut v: Vec<&Fact> = self.facts.values().collect();
        v.sort_by_key(|f| f.order);
        self.replayed += v.len() as u64;
        v.into_iter().map(|f| f.bytes.clone()).collect()
    }

    fn save(&self) {
        let Some(p) = self.path.as_ref() else { return };
        let mut v: Vec<&Fact> = self.facts.values().collect();
        v.sort_by_key(|f| f.order);
        let text: String = v.iter().map(|f| f.bytes.iter().map(|x| format!("{x:02x}")).collect::<String>() + "\n").collect();
        let tmp = p.with_extension("txt.new");
        if std::fs::write(&tmp, text).is_ok() {
            let _ = std::fs::rename(&tmp, p);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ev(sender: u16, ns: &str, name: &str, payload: &str) -> Vec<u8> {
        let mut v = Vec::new();
        v.extend(20u16.to_le_bytes());
        v.extend(sender.to_le_bytes());
        v.extend(0xFFFFu16.to_le_bytes());
        for s in [ns, name, payload] {
            v.extend((s.len() as u16).to_le_bytes());
            v.extend(s.as_bytes());
        }
        v
    }

    #[test]
    fn facts_latest_per_subject_replayed_in_order_and_retracted() {
        let mut f = Facts::open(None, None);
        assert_eq!(f.on_event(&ev(1, "shieldkin.party", "call", "x"), 1.0), Verdict::NotAFact);
        assert_eq!(f.on_event(&ev(1, "shieldkin.death", "dead", ""), 1.0), Verdict::Unkept);
        assert_eq!(f.on_event(&ev(1, "shieldkin.death", "dead", "00043788"), 2.0), Verdict::Kept);
        assert_eq!(f.on_event(&ev(2, "shieldkin.death", "dead", "000A2C94"), 3.0), Verdict::Kept);
        assert_eq!(f.on_event(&ev(3, "shieldkin.death", "dead", "00043788"), 4.0), Verdict::Kept); // again (a duplicate): still one
        assert_eq!(f.len(), 2);
        let r: Vec<String> = f.replay().iter().map(|b| world::decode(b).unwrap().payload).collect();
        assert_eq!(r, vec!["000A2C94", "00043788"]); // in the order they (last) happened
        assert!(f.has("shieldkin.death", 0x43788) && !f.has("shieldkin.death", 0x9B0DB)); // (the relay's death guard asks this)
        assert_eq!(f.on_event(&ev(1, "shieldkin.death", "alive", "00043788"), 5.0), Verdict::Kept);
        assert!(!f.has("shieldkin.death", 0x43788));
        assert_eq!(f.len(), 1);
        assert_eq!(f.retracted, 1);
        // a runtime spawn's facts go with its despawn
        f.on_event(&ev(1, "shieldkin.death", "dead", "FE010007"), 6.0);
        f.forget_subject(0xFE010007);
        assert_eq!(f.len(), 1);
    }

    #[test]
    fn a_players_seat_is_one_fact_per_player_retracted_by_standing_and_forgotten_on_leave() {
        let mut f = Facts::open(None, None);
        assert_eq!(f.on_event(&ev(3, SEAT_NS, "sit", "00000003 0009DCFA"), 1.0), Verdict::Kept);
        assert_eq!(f.on_event(&ev(2, SEAT_NS, "sit", "00000002 0009DCF8"), 1.5), Verdict::Kept);
        assert_eq!(f.on_event(&ev(3, SEAT_NS, "sit", "00000003 0001341E"), 2.0), Verdict::Kept); // moved seats: still one for #3
        assert_eq!(f.len(), 2);
        let r: Vec<String> = f.replay().iter().map(|b| world::decode(b).unwrap().payload).collect();
        assert_eq!(r, vec!["00000002 0009DCF8", "00000003 0001341E"]); // a late joiner seats both bodies where their owners are
        assert_eq!(f.on_event(&ev(3, SEAT_NS, "stand", "00000003"), 3.0), Verdict::Kept);
        assert_eq!(f.len(), 1);
        // a death fact about a form that happens to share the number is another kind: never touched by a seat
        f.on_event(&ev(1, "shieldkin.death", "dead", "00000002"), 4.0);
        assert!(f.forget(SEAT_NS, 2));
        assert!(!f.forget(SEAT_NS, 2));
        assert_eq!(f.len(), 1);
        assert_eq!(world::decode(&f.replay()[0]).unwrap().ns, "shieldkin.death");
    }

    #[test]
    fn a_game_may_only_say_its_own_seat() {
        let mut f = Facts::open(None, None);
        assert_eq!(f.on_event(&ev(2, SEAT_NS, "sit", "00000002 0009DCF8"), 1.0), Verdict::Kept);
        // #3 names #2's seat (a modified client): not kept, #2's real seat stays in the ledger
        assert_eq!(f.on_event(&ev(3, SEAT_NS, "sit", "00000002 0001341E"), 2.0), Verdict::Unkept);
        assert_eq!(f.on_event(&ev(3, SEAT_NS, "stand", "00000002"), 2.5), Verdict::Unkept);
        let r: Vec<String> = f.replay().iter().map(|b| world::decode(b).unwrap().payload).collect();
        assert_eq!(r, vec!["00000002 0009DCF8"]);
        assert_eq!(f.on_event(&ev(2, SEAT_NS, "stand", "00000002"), 3.0), Verdict::Kept);
        assert!(f.is_empty());
    }

    #[test]
    fn facts_keep_the_original_bytes_with_their_stamp() {
        let mut f = Facts::open(None, None);
        let mut b = ev(1, "shieldkin.death", "dead", "00043788");
        b.extend(4502u32.to_le_bytes());
        b.extend(7u32.to_le_bytes());
        f.on_event(&b, 1.0);
        assert_eq!(f.replay(), vec![b]);
    }

    #[test]
    fn facts_are_bounded_and_a_realm_forgets_them() {
        let mut f = Facts::open(None, None);
        for i in 0..(CAP as u32 + 10) {
            f.on_event(&ev(1, "shieldkin.death", "dead", &format!("{:08X}", i + 1)), 1.0);
        }
        assert_eq!(f.len(), CAP);
        assert_eq!(f.evicted, 10);
        let first = world::decode(&f.replay()[0]).unwrap().payload;
        assert_eq!(first, "0000000B"); // the oldest ten went
        let mut r = Facts::open(None, Some(600.0));
        r.on_event(&ev(1, "shieldkin.death", "dead", "00043788"), 10.0);
        r.on_event(&ev(1, "shieldkin.death", "dead", "000A2C94"), 500.0);
        assert_eq!(r.expire(700.0), 1);
        assert_eq!(r.len(), 1);
    }

    #[test]
    fn facts_survive_a_restart_on_the_campaign() {
        let dir = std::env::temp_dir().join(format!("sk-facts-test-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("facts.txt");
        let _ = std::fs::remove_file(&path);
        {
            let mut f = Facts::open(Some(path.clone()), None);
            f.on_event(&ev(1, "shieldkin.death", "dead", "00043788"), 1.0);
            f.on_event(&ev(1, "shieldkin.death", "dead", "000A2C94"), 2.0);
            f.on_event(&ev(1, "shieldkin.death", "alive", "000A2C94"), 3.0);
        }
        let mut f = Facts::open(Some(path.clone()), None);
        assert_eq!(f.len(), 1);
        assert_eq!(world::decode(&f.replay()[0]).unwrap().payload, "00043788");
        let _ = std::fs::remove_dir_all(&dir);
    }
}
