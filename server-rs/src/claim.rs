//! Claims: a semaphore the server grants for a single-use shared interaction (a quest object to take, a lever or a puzzle
//! pillar to turn, a claw door's rings, a quest NPC to talk to, a chest holding a quest item), so in a party exactly one
//! player does it and the others wait nearby. The story's stages are shared, so one pickup or one talk moves everyone on.
//!
//! - **First claimant wins.** `claim` on a free key (or one the sender already holds: a refresh) grants it and tells every
//!   game who holds it; a claim on a held key is refused to its sender with the holder's id.
//! - **Released** by the holder (`release`: taken, used, talked), when the holder leaves the session, or after `TIMEOUT` s
//!   with no refresh (a stuck bot can't hold it forever); then the next player may claim it.
//! - Keys are the games' own words for the thing, the same in every game (e.g. `<quest form>:<marker name>`: a quest-made
//!   object has another reference id in each game). Idempotent: a repeated claim or release changes nothing.
//!
//! ModEvents in `shieldkin.claim`, answered here and never relayed:
//!   game -> server  claim "<key>" | release "<key>"
//!   server -> games held "<key> <holder id>" (to all) | free "<key>" (to all) | refused "<key> <holder id>" (to the sender)

use std::collections::BTreeMap;

pub const NS: &str = "shieldkin.claim";
/// A claim not refreshed this long (s) is released.
pub const TIMEOUT: f64 = 90.0;
const MAX_KEY: usize = 120;

#[derive(Debug, Clone, PartialEq)]
pub struct Out {
    /// None: every game; Some(id): that game.
    pub to: Option<u16>,
    pub name: &'static str,
    pub payload: String,
}

/// What `lease` decided.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Lease {
    /// The key was free: now the sender's.
    Granted,
    /// The sender already held it: the clock restarts (idempotent).
    Refreshed,
    /// Another player holds it.
    Held(u16),
}

#[derive(Default)]
pub struct Claims {
    held: BTreeMap<String, (u16, f64, f64)>, // key -> (holder, last claim/refresh, ttl s)
    pub grants: u64,
    pub refusals: u64,
    pub releases: u64,
}

impl Claims {
    pub fn on_event(&mut self, sender: u16, name: &str, payload: &str, now: f64) -> Vec<Out> {
        let key = payload.trim();
        if key.is_empty() || key.len() > MAX_KEY || key.contains(char::is_whitespace) {
            return vec![];
        }
        match name {
            "claim" => match self.lease(sender, key, TIMEOUT, now) {
                Lease::Held(h) => vec![Out { to: Some(sender), name: "refused", payload: format!("{key} {h}") }],
                Lease::Refreshed | Lease::Granted => vec![Out { to: None, name: "held", payload: format!("{key} {sender}") }], // (a refresh: said again to all, harmless)
            },
            "release" => {
                if self.release(sender, key) {
                    vec![Out { to: None, name: "free", payload: key.to_string() }]
                } else {
                    vec![]
                }
            }
            _ => vec![],
        }
    }

    /// The first-come rule with its own time-to-live (`ttl` s since the last refresh): the arbiter's grants use short ones for
    /// single-use beats and long ones for a held conversation, a seat, a container. Counts grants and refusals.
    pub fn lease(&mut self, sender: u16, key: &str, ttl: f64, now: f64) -> Lease {
        match self.held.get(key) {
            Some(&(h, t, ttl0)) if h != sender && now - t < ttl0 => {
                self.refusals += 1;
                Lease::Held(h)
            }
            Some(&(h, _, _)) if h == sender => {
                self.held.insert(key.to_string(), (sender, now, ttl));
                Lease::Refreshed
            }
            _ => {
                self.held.insert(key.to_string(), (sender, now, ttl));
                self.grants += 1;
                Lease::Granted
            }
        }
    }

    /// Who holds `key` now (a lease past its time-to-live is nobody's).
    pub fn holder(&self, key: &str, now: f64) -> Option<u16> {
        self.held.get(key).filter(|&&(_, t, ttl)| now - t < ttl).map(|&(h, _, _)| h)
    }

    /// The holder lets go. False if `sender` did not hold it.
    pub fn release(&mut self, sender: u16, key: &str) -> bool {
        if self.held.get(key).is_some_and(|&(h, _, _)| h == sender) {
            self.held.remove(key);
            self.releases += 1;
            true
        } else {
            false
        }
    }

    /// The keys `id` holds (sorted).
    /// Every live lease as the `held` a joining game is told (docs/design/delivery.md: a claim is a fact; a late joiner or a resumed
    /// game learns who holds what, not only the changes after it came).
    pub fn snapshot(&self, now: f64) -> Vec<Out> {
        self.held.iter().filter(|(_, &(_, t, ttl))| now - t < ttl).map(|(k, &(h, _, _))| Out { to: None, name: "held", payload: format!("{k} {h}") }).collect()
    }

    pub fn held_by(&self, id: u16) -> Vec<String> {
        self.held.iter().filter(|(_, &(h, _, _))| h == id).map(|(k, _)| k.clone()).collect()
    }

    /// The holder left: its claims are free.
    pub fn on_leave(&mut self, id: u16) -> Vec<Out> {
        let keys = self.held_by(id);
        self.free(keys)
    }

    /// Claims not refreshed for TIMEOUT are released.
    pub fn tick(&mut self, now: f64) -> Vec<Out> {
        let keys: Vec<String> = self.held.iter().filter(|(_, &(_, t, ttl))| now - t >= ttl).map(|(k, _)| k.clone()).collect();
        self.free(keys)
    }

    fn free(&mut self, keys: Vec<String>) -> Vec<Out> {
        keys.into_iter()
            .map(|k| {
                self.held.remove(&k);
                self.releases += 1;
                Out { to: None, name: "free", payload: k }
            })
            .collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn first_claimant_wins_and_others_are_refused() {
        let mut c = Claims::default();
        assert_eq!(c.on_event(1, "claim", "MQ103:Dragonstone", 0.0)[0], Out { to: None, name: "held", payload: "MQ103:Dragonstone 1".into() });
        assert_eq!(c.on_event(2, "claim", "MQ103:Dragonstone", 1.0)[0], Out { to: Some(2), name: "refused", payload: "MQ103:Dragonstone 1".into() });
        assert_eq!(c.on_event(1, "claim", "MQ103:Dragonstone", 2.0)[0].name, "held"); // refresh
        assert_eq!(c.snapshot(2.5), vec![Out { to: None, name: "held", payload: "MQ103:Dragonstone 1".into() }]); // what a joiner is told
        assert_eq!(c.grants, 1);
        assert_eq!(c.refusals, 1);
    }

    #[test]
    fn release_leave_and_timeout_free_it() {
        let mut c = Claims::default();
        c.on_event(1, "claim", "k", 0.0);
        assert!(c.on_event(2, "release", "k", 1.0).is_empty()); // (only the holder releases)
        assert_eq!(c.on_event(1, "release", "k", 1.0)[0], Out { to: None, name: "free", payload: "k".into() });
        assert_eq!(c.on_event(2, "claim", "k", 2.0)[0].payload, "k 2");
        assert_eq!(c.on_leave(2)[0].name, "free");
        c.on_event(3, "claim", "k", 10.0);
        assert!(c.tick(50.0).is_empty());
        assert_eq!(c.tick(10.0 + TIMEOUT)[0].payload, "k");
        assert_eq!(c.on_event(1, "claim", "k", 200.0)[0].payload, "k 1");
    }

    #[test]
    fn bad_keys_are_ignored() {
        let mut c = Claims::default();
        assert!(c.on_event(1, "claim", "", 0.0).is_empty());
        assert!(c.on_event(1, "claim", "a b", 0.0).is_empty());
        assert!(c.on_event(1, "grab", "k", 0.0).is_empty());
    }
}
