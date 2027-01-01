//! The resume outbox (docs/design/delivery.md "The resume outbox"). ENet's reliable channel delivers in order within one
//! connection; what is queued to a peer when its connection dies is gone, and the server only notices 3-8 s later. A dropped
//! player who resumes within the grace period is sent again what went to it lately and what it missed while away, each copy
//! wrapped as `shieldkin.replay r <hex>`; the game skips copies whose twin already arrived (counted content hashes) and applies
//! the rest in their original order. The same works the other way: a resumed game sends what it sent lately, and the server
//! skips twins per player (`Twins`).
//!
//! Bounded: per peer the last `WINDOW` seconds, at most `MAX_MSGS` messages and `MAX_BYTES`; while away, the same caps. A broadcast is
//! stored once and shared by every ring (Rc), so a Realm's 500 peers cost the window's distinct messages, not 500 copies of each.

use std::collections::{BTreeMap, HashMap, VecDeque};
use std::rc::Rc;

use crate::world;

pub const NS: &str = "shieldkin.replay";
pub const WRAP: &str = "r";
/// Server -> a game after its Welcome: what this server does (`facts resume time`); a game wraps nothing for a server that didn't say.
pub const CAPS_NS: &str = "shieldkin.delivery";
pub const CAPS: &str = "caps";
pub const WINDOW: f64 = 45.0;
pub const MAX_MSGS: usize = 1024;
pub const MAX_BYTES: usize = 1 << 20;
/// A wrapped message is hex in a u16-length string: bigger ones are not kept (counted).
pub const MAX_ONE: usize = 32000;
/// How long a received message counts as a twin of a replayed copy.
pub const TWIN_WINDOW: f64 = 90.0;

pub fn fnv1a(d: &[u8]) -> u64 {
    let mut h: u64 = 1469598103934665603;
    for &b in d {
        h = (h ^ b as u64).wrapping_mul(1099511628211);
    }
    h
}

/// `bytes` wrapped for a replay (sender 0: the server).
pub fn wrap(bytes: &[u8]) -> Vec<u8> {
    world_encode(NS, WRAP, &bytes.iter().map(|b| format!("{b:02x}")).collect::<String>())
}

/// The caps announcement.
pub fn caps(what: &str) -> Vec<u8> {
    world_encode(CAPS_NS, CAPS, what)
}

fn world_encode(ns: &str, name: &str, payload: &str) -> Vec<u8> {
    let mut v = Vec::new();
    v.extend(20u16.to_le_bytes());
    v.extend(0u16.to_le_bytes());
    v.extend(0xFFFFu16.to_le_bytes());
    for s in [ns, name, payload] {
        v.extend((s.len() as u16).to_le_bytes());
        v.extend(s.as_bytes());
    }
    v
}

/// The message inside a `shieldkin.replay r` wrapper (None: not one, or malformed).
pub fn unwrap(bytes: &[u8]) -> Option<Vec<u8>> {
    let e = world::decode(bytes)?;
    if e.ns != NS || e.name != WRAP || e.payload.len() % 2 != 0 {
        return None;
    }
    (0..e.payload.len() / 2).map(|i| u8::from_str_radix(&e.payload[2 * i..2 * i + 2], 16).ok()).collect()
}

#[derive(Default)]
struct Ring {
    msgs: VecDeque<(f64, Rc<Vec<u8>>)>,
    bytes: usize,
    since: f64, // when it was parked (away)
}

impl Ring {
    fn push(&mut self, now: f64, d: &Rc<Vec<u8>>, trim_by_time: bool) -> bool {
        if d.len() > MAX_ONE {
            return false;
        }
        self.msgs.push_back((now, Rc::clone(d)));
        self.bytes += d.len();
        while self.msgs.len() > MAX_MSGS || self.bytes > MAX_BYTES || (trim_by_time && self.msgs.front().is_some_and(|m| now - m.0 > WINDOW)) {
            let Some((_, m)) = self.msgs.pop_front() else { break };
            self.bytes -= m.len();
        }
        true
    }
}

/// Per connected peer: what went to it lately; per away session: that, plus what it missed.
#[derive(Default)]
pub struct Outbox {
    live: HashMap<u32, Ring>,  // peer handle -> recent reliable sends
    away: BTreeMap<u64, Ring>, // session -> recent sends before the drop + broadcasts since
    pub recorded: u64,
    pub too_big: u64,
    pub resent: u64,
}

impl Outbox {
    pub fn connected(&mut self, peer: u32) {
        self.live.entry(peer).or_default();
    }

    /// A reliable message to one peer.
    pub fn sent(&mut self, peer: u32, d: &[u8], now: f64) {
        let rc = Rc::new(d.to_vec());
        self.sent_rc(peer, &rc, now);
    }

    fn sent_rc(&mut self, peer: u32, d: &Rc<Vec<u8>>, now: f64) {
        if let Some(r) = self.live.get_mut(&peer) {
            if r.push(now, d, true) {
                self.recorded += 1;
            } else {
                self.too_big += 1;
            }
        }
    }

    /// A reliable broadcast: to every connected peer but `except`, and to every away session (it would have gone to them).
    pub fn broadcast(&mut self, except: u32, d: &[u8], now: f64) {
        let rc = Rc::new(d.to_vec());
        // order-insensitive: each peer's ring is its own; the send order between peers changes no state
        let peers: Vec<u32> = self.live.keys().copied().filter(|&p| p != except).collect();
        for p in peers {
            self.sent_rc(p, &rc, now);
        }
        for r in self.away.values_mut() {
            if !r.push(now, &rc, false) {
                self.too_big += 1;
            }
        }
    }

    /// The peer's connection is gone. With a session (a grace period), its recent sends are kept for a resume.
    pub fn disconnected(&mut self, peer: u32, session: Option<u64>, now: f64) {
        if let (Some(mut r), Some(s)) = (self.live.remove(&peer), session) {
            r.since = now;
            self.away.insert(s, r);
        }
    }

    /// The session came back (or its grace ran out: `resumed` false): what to send it again, oldest first.
    pub fn take_away(&mut self, session: u64) -> Vec<Vec<u8>> {
        self.away.remove(&session).map(|r| r.msgs.into_iter().map(|m| m.1.to_vec()).collect()).unwrap_or_default()
    }

    /// A takeover (the old connection hadn't timed out): the old peer's recent sends.
    pub fn take_live(&mut self, peer: u32) -> Vec<Vec<u8>> {
        self.live.remove(&peer).map(|r| r.msgs.into_iter().map(|m| m.1.to_vec()).collect()).unwrap_or_default()
    }

    pub fn forget_session(&mut self, session: u64) {
        self.away.remove(&session);
    }

    pub fn away_len(&self, session: u64) -> usize {
        self.away.get(&session).map_or(0, |r| r.msgs.len())
    }
}

/// Counted content hashes of what arrived from one sender lately (`sk::net::delivery::Recent`): a replayed copy whose twin
/// already arrived is skipped; one without is news.
#[derive(Default)]
pub struct Twins {
    q: VecDeque<(u64, f64, u64)>,       // hash, when, serial
    live: HashMap<u64, VecDeque<u64>>, // hash -> serials not yet used up by a twin
    serial: u64,
}

impl Twins {
    pub fn note(&mut self, hash: u64, now: f64) {
        self.trim(now);
        self.serial += 1;
        self.q.push_back((hash, now, self.serial));
        self.live.entry(hash).or_default().push_back(self.serial);
        while self.q.len() > 8192 {
            self.pop();
        }
    }

    /// A replayed copy: true if its twin already arrived (skip it), false if it is news (apply it).
    pub fn twin(&mut self, hash: u64, now: f64) -> bool {
        self.trim(now);
        let Some(v) = self.live.get_mut(&hash) else { return false };
        v.pop_front();
        if v.is_empty() {
            self.live.remove(&hash);
        }
        true
    }

    fn trim(&mut self, now: f64) {
        while self.q.front().is_some_and(|m| now - m.1 > TWIN_WINDOW) {
            self.pop();
        }
    }

    fn pop(&mut self) {
        let Some((h, _, s)) = self.q.pop_front() else { return };
        if let Some(v) = self.live.get_mut(&h) {
            if v.front() == Some(&s) {
                v.pop_front();
                if v.is_empty() {
                    self.live.remove(&h);
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ev(name: &str, payload: &str) -> Vec<u8> {
        world_encode("shieldkin.test", name, payload)
    }

    #[test]
    fn outbox_wrap_round_trips_and_refuses_junk() {
        let m = ev("dead", "00043788");
        assert_eq!(unwrap(&wrap(&m)), Some(m.clone()));
        assert_eq!(unwrap(&m), None);
        assert_eq!(unwrap(&world_encode(NS, WRAP, "abc")), None);
        assert_eq!(world::decode(&caps("facts resume time")).unwrap().payload, "facts resume time");
    }

    #[test]
    fn outbox_keeps_the_last_window_per_peer_and_collects_while_away() {
        let mut o = Outbox::default();
        o.connected(1);
        o.connected(2);
        o.sent(1, &ev("a", "1"), 0.0);
        o.broadcast(2, &ev("b", "2"), 10.0); // to 1 only
        o.sent(1, &ev("c", "3"), 50.0); // "a" falls out of the 45 s window
        o.disconnected(1, Some(0xABC), 52.0);
        o.broadcast(2, &ev("d", "4"), 60.0); // while away: collected
        o.broadcast(2, &ev("e", "5"), 200.0); // ... however long it has been (the grace decides)
        o.sent(1, &ev("x", "9"), 61.0); // a dead handle: nothing
        let back: Vec<String> = o.take_away(0xABC).iter().map(|b| world::decode(b).unwrap().name).collect();
        assert_eq!(back, vec!["b", "c", "d", "e"]);
        assert!(o.take_away(0xABC).is_empty());
        // without a session (a goodbye, no grace) nothing is kept
        o.disconnected(2, None, 1.0);
        assert!(o.take_live(2).is_empty());
    }

    #[test]
    fn outbox_is_bounded() {
        let mut o = Outbox::default();
        o.connected(1);
        for i in 0..(MAX_MSGS + 50) {
            o.sent(1, &ev("m", &i.to_string()), 1.0);
        }
        o.sent(1, &vec![0u8; MAX_ONE + 1], 1.0);
        assert_eq!(o.too_big, 1);
        o.disconnected(1, Some(7), 2.0);
        for i in 0..(MAX_MSGS + 50) {
            o.broadcast(0, &ev("w", &i.to_string()), 3.0);
        }
        assert_eq!(o.away_len(7), MAX_MSGS);
        let first = world::decode(&o.take_away(7)[0]).unwrap();
        assert_eq!((first.name.as_str(), first.payload.as_str()), ("w", "50"));
    }

    #[test]
    fn twins_skip_only_what_already_arrived() {
        let mut t = Twins::default();
        let (a, b, c) = (fnv1a(b"door"), fnv1a(b"dead"), fnv1a(b"sound"));
        t.note(a, 1.0);
        t.note(c, 2.0);
        // replayed: a, b, c, c (c was sent twice, one copy lost)
        assert!(t.twin(a, 3.0));
        assert!(!t.twin(b, 3.0));
        assert!(t.twin(c, 3.0));
        assert!(!t.twin(c, 3.0));
        t.note(a, 10.0);
        assert!(!t.twin(a, 10.0 + TWIN_WINDOW + 1.0));
    }
}
