//! Gifts to NPCs (a player's GiftMenu: MQ201's "give Malborn the equipment", the "give X to Y" beats). The giver's game
//! is the only one whose player handed the item over; the NPC is shared, so every game must show it holding it
//! (the tenet: same on every screen). The giver's game tells the server `gave <npc> <base> <n> <before> <gid>` (server
//! form ids; `before` is how many the NPC held in the giver's game before the gift; `gid` is the giver's own id for this
//! gift, `<pid>:<seq>`, so a resend after a cut connection is the same gift). The server keeps the fact
//! "the NPC holds at least `v` of that base from players' gifts" and tells every game `held <npc> <base> <v> <sseq>`.
//!
//! Delivery kind: a **fact** (docs/design/delivery.md). Ledgered (`gifts.txt` in the campaign, an append log, the last
//! line of a key wins), replayed to every game that joins or comes back, re-applied by a game when the NPC loads.
//! A game applies it idempotently: it adds only what is missing (`v - held here`, never removes), so a replay, a
//! duplicate or a game that already mirrored it changes nothing.
//!
//! Exactly once: a `gid` is taken once (kept with the ledger, so a server restart doesn't take a resend twice). Two
//! players' gifts of the same base to the same NPC add up: the value is `max(ledger, before) + n`.
//!
//! Abuse: the server checks the shape (a real NPC reference, not a player body `FF......`; 1..=MAX_N items); what a game
//! can claim is only "this NPC holds this many": it creates nothing in any player's inventory.
use std::collections::{BTreeMap, BTreeSet};
use std::io::Write;
use std::path::PathBuf;

pub const NS: &str = "shieldkin.gift";
/// The most items one gift message may carry (a stack of arrows is ~100s; anything past this is junk).
pub const MAX_N: i32 = 10_000;
/// The most gift ids kept for duplicate checks (the oldest go first past it).
pub const GID_CAP: usize = 65_536;

#[derive(Debug, Clone, PartialEq)]
pub struct Out {
    pub to: Option<u16>, // None: every game
    pub name: &'static str,
    pub payload: String,
}

#[derive(Default)]
pub struct Gifts {
    held: BTreeMap<(u32, u32), (i32, u64)>, // (npc, base) -> (value, sseq)
    gids: BTreeSet<String>,
    gid_order: std::collections::VecDeque<String>,
    sseq: u64,
    file: Option<PathBuf>,
    pub taken: u64,
    pub duplicates: u64,
    pub refused: u64,
}

fn hex(s: &str) -> Option<u32> {
    u32::from_str_radix(s, 16).ok()
}

impl Gifts {
    /// The ledger from `path` (none: in memory only).
    pub fn open(path: Option<PathBuf>) -> Gifts {
        let mut g = Gifts { file: path.clone(), ..Default::default() };
        if let Some(text) = path.and_then(|p| std::fs::read_to_string(p).ok()) {
            for line in text.lines() {
                let t: Vec<&str> = line.split_whitespace().collect();
                if let ["held", npc, base, v, gid] = t[..] {
                    if let (Some(npc), Some(base), Ok(v)) = (hex(npc), hex(base), v.parse::<i32>()) {
                        if crate::servermade::of_this_run(npc) {
                            g.remember(gid.to_string()); // (r1015: its NetId is another character's in this run)
                            continue;
                        }
                        g.sseq += 1;
                        g.held.insert((npc, base), (v, g.sseq));
                        g.remember(gid.to_string());
                    }
                }
            }
        }
        g
    }

    fn remember(&mut self, gid: String) {
        if self.gids.insert(gid.clone()) {
            self.gid_order.push_back(gid);
            while self.gid_order.len() > GID_CAP {
                if let Some(old) = self.gid_order.pop_front() {
                    self.gids.remove(&old);
                }
            }
        }
    }

    fn held_payload(&self, npc: u32, base: u32) -> Option<String> {
        self.held.get(&(npc, base)).map(|&(v, s)| format!("{npc:08X} {base:08X} {v} {s}"))
    }

    /// A game's `gave <npc> <base> <n> <before> <gid>`. Returns what to tell (every game: `held`) and a line for the log.
    pub fn on_gave(&mut self, from: u16, payload: &str) -> (Vec<Out>, String) {
        let t: Vec<&str> = payload.split_whitespace().collect();
        let parsed = match t[..] {
            [npc, base, n, before, gid] => match (hex(npc), hex(base), n.parse::<i32>(), before.parse::<i32>()) {
                (Some(npc), Some(base), Ok(n), Ok(before)) => Some((npc, base, n, before.max(0), gid)),
                _ => None,
            },
            _ => None,
        };
        let Some((npc, base, n, before, gid)) = parsed else {
            self.refused += 1;
            return (Vec::new(), format!("gift: #{from} {payload:?} refused: malformed"));
        };
        if npc == 0 || base == 0 || npc >> 24 == 0xFF || npc == 0x14 || !(1..=MAX_N).contains(&n) || gid.is_empty() {
            self.refused += 1;
            return (Vec::new(), format!("gift: #{from} {payload} refused: not a gift to an NPC"));
        }
        let gid = gid.to_string(); // (the giver's own id names it, whatever connection it came on)
        if self.gids.contains(&gid) {
            self.duplicates += 1;
            // the giver's resend: tell it the ledger's word again, nothing changes
            let out = self.held_payload(npc, base).map(|p| vec![Out { to: Some(from), name: "held", payload: p }]).unwrap_or_default();
            return (out, format!("gift: #{from} {gid} again (a resend): the ledger stands"));
        }
        let had = self.held.get(&(npc, base)).map_or(before, |&(v, _)| v.max(before));
        let v = had.saturating_add(n);
        self.sseq += 1;
        self.held.insert((npc, base), (v, self.sseq));
        self.remember(gid.clone());
        self.taken += 1;
        if let Some(p) = &self.file {
            if let Ok(mut f) = std::fs::OpenOptions::new().create(true).append(true).open(p) {
                let _ = writeln!(f, "held {npc:08X} {base:08X} {v} {gid}");
            }
        }
        let p = self.held_payload(npc, base).unwrap_or_default();
        (vec![Out { to: None, name: "held", payload: p.clone() }], format!("gift: #{from} gave {n} of {base:08X} to {npc:08X} ({gid}): held {p}"))
    }

    /// Every fact, in the order they were set: for a game that joins or comes back.
    pub fn replay(&self) -> Vec<Out> {
        let mut v: Vec<(&(u32, u32), &(i32, u64))> = self.held.iter().collect();
        v.sort_by_key(|(_, &(_, s))| s);
        v.into_iter().map(|(&(npc, base), &(val, s))| Out { to: None, name: "held", payload: format!("{npc:08X} {base:08X} {val} {s}") }).collect()
    }

    /// (r1015) Is this `gave` a gift the server has already? (its answer is the ledger's word, wherever the NPC is now)
    pub fn knows(&self, payload: &str) -> bool {
        payload.split_whitespace().nth(4).is_some_and(|gid| self.gids.contains(gid))
    }

    /// (r1015) A gift the server refuses for what its own tables have on the NPC.
    pub fn refuse(&mut self, from: u16, payload: &str, why: &str) -> String {
        self.refused += 1;
        format!("gift: #{from} {payload} refused: {why}")
    }

    pub fn get(&self, npc: u32, base: u32) -> Option<i32> {
        self.held.get(&(npc, base)).map(|&(v, _)| v)
    }

    pub fn summary(&self) -> String {
        format!("gifts: {} facts, {} taken, {} duplicates, {} refused", self.held.len(), self.taken, self.duplicates, self.refused)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const DELPHINE: u32 = 0x13485;
    const SWORD: u32 = 0x12EB7;

    fn tmp(name: &str) -> PathBuf {
        let p = std::env::temp_dir().join(format!("sk-gifts-{name}-{}.txt", std::process::id()));
        let _ = std::fs::remove_file(&p);
        p
    }

    #[test]
    fn a_gift_is_one_fact_told_to_every_game() {
        let mut g = Gifts::open(None);
        let (o, _) = g.on_gave(2, "00013485 00012EB7 1 0 pidA:1");
        assert_eq!(o.len(), 1);
        assert_eq!(o[0].to, None);
        assert_eq!(o[0].name, "held");
        assert!(o[0].payload.starts_with("00013485 00012EB7 1 "));
        assert_eq!(g.get(DELPHINE, SWORD), Some(1));
    }

    #[test]
    fn a_resend_is_the_same_gift_exactly_once() {
        let mut g = Gifts::open(None);
        g.on_gave(2, "00013485 00012EB7 1 0 pidA:1");
        let (o, line) = g.on_gave(2, "00013485 00012EB7 1 0 pidA:1");
        assert_eq!(g.get(DELPHINE, SWORD), Some(1), "{line}");
        assert_eq!(o.len(), 1);
        assert_eq!(o[0].to, Some(2), "only the resender is told again");
        // the same gid from another connection (the giver reconnected with a new id) is still the same gift
        g.on_gave(5, "00013485 00012EB7 1 0 pidA:1");
        assert_eq!(g.get(DELPHINE, SWORD), Some(1));
        assert_eq!(g.duplicates, 2);
    }

    #[test]
    fn two_players_gifts_add_up_whatever_the_order_they_arrive_in() {
        // A and B each give one at nearly the same moment; B's game had not yet mirrored A's (before = 0) or had (before = 1)
        for b_before in [0, 1] {
            let mut g = Gifts::open(None);
            g.on_gave(1, "00013485 00012EB7 1 0 pidA:1");
            g.on_gave(2, &format!("00013485 00012EB7 1 {b_before} pidB:1"));
            assert_eq!(g.get(DELPHINE, SWORD), Some(2));
        }
    }

    #[test]
    fn what_the_npc_held_before_counts() {
        let mut g = Gifts::open(None);
        g.on_gave(1, "00013485 00012EB7 2 3 pidA:1");
        assert_eq!(g.get(DELPHINE, SWORD), Some(5));
    }

    #[test]
    fn junk_and_player_bodies_are_refused() {
        let mut g = Gifts::open(None);
        for bad in ["", "x y z", "FF000870 00012EB7 1 0 g:1", "00000014 00012EB7 1 0 g:2", "00013485 00012EB7 0 0 g:3", "00013485 00012EB7 -4 0 g:4",
                    "00013485 00012EB7 99999 0 g:5", "00000000 00012EB7 1 0 g:6"] {
            let (o, _) = g.on_gave(1, bad);
            assert!(o.is_empty(), "{bad:?}");
        }
        assert_eq!(g.refused, 8);
        assert!(g.replay().is_empty());
    }

    #[test]
    fn a_late_joiner_is_replayed_every_fact_in_order() {
        let mut g = Gifts::open(None);
        g.on_gave(1, "00013485 00012EB7 1 0 pidA:1");
        g.on_gave(1, "00013486 0001397E 1 0 pidA:2");
        let r = g.replay();
        assert_eq!(r.len(), 2);
        assert!(r[0].payload.starts_with("00013485 00012EB7 1"));
        assert!(r[1].payload.starts_with("00013486 0001397E 1"));
    }

    /// (r1015) a gift to a character the server made is a fact while the server runs; its number is another's after a restart
    #[test]
    fn r1015_a_gift_to_a_server_made_character_is_one_fact_of_this_run() {
        let p = tmp("made");
        let mut g = Gifts::open(Some(p.clone()));
        let gave = "FE000001 00012EB7 1 0 pidA:1";
        assert!(!g.knows(gave));
        assert_eq!(g.on_gave(1, gave).0.len(), 1);
        assert!(g.knows(gave) && g.get(0xFE00_0001, SWORD) == Some(1));
        let mut g = Gifts::open(Some(p.clone()));
        assert!(g.replay().is_empty(), "the next run's FE000001 is not given it");
        assert!(g.knows(gave), "and the resend is still the same gift");
        g.on_gave(1, gave);
        assert_eq!(g.get(0xFE00_0001, SWORD), None);
        let _ = std::fs::remove_file(&p);
    }

    #[test]
    fn the_ledger_survives_a_server_restart_and_a_resend_after_it_is_still_once() {
        let p = tmp("restart");
        {
            let mut g = Gifts::open(Some(p.clone()));
            g.on_gave(1, "00013485 00012EB7 1 0 pidA:1");
        }
        let mut g = Gifts::open(Some(p.clone()));
        assert_eq!(g.get(DELPHINE, SWORD), Some(1));
        g.on_gave(3, "00013485 00012EB7 1 0 pidA:1");
        assert_eq!(g.get(DELPHINE, SWORD), Some(1));
        assert_eq!(g.replay().len(), 1);
        let _ = std::fs::remove_file(&p);
    }
}
