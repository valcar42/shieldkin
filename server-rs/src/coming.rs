//! (mq-run round 316) An NPC walking across the world to greet the party, told to every game: `shieldkin.story coming`.
//!
//! A forced greet's far walk (forcegreet.rs: the generic ForceGreet's Travel to the player, the server's walk stand-in) can run for
//! minutes (round 314 leg 07: Delphine 632.8 s at MQ201 35). Nothing told the games, so the pilot read the quiet as a stall and walked
//! away. Now each game is told, per NPC whose walk runs (round 315's spec, tools/linux/wait_coming.py `parse_fact`):
//!
//!   `shieldkin.story coming` payload `<NPC> <to> <eta> <space|0> <cell|0> <x> <y> <z> <waits 0|1> <seq>`
//!   `shieldkin.story coming` payload `<NPC> 0`   (it arrived and greeted, or its walk ended: cleared)
//!
//! `to`: the player connection it walks to; `eta`: seconds of walk left (the walk's own time, `secs` less the time run, re-measured by
//! forcegreet each pass); the place is the server's place for the NPC (its owner's report, else where the story placed it). The walk
//! stand-in has no intermediate position: the server does not move the NPC along the walk (forcegreet.rs's module doc), so the place is
//! where the walk is measured from, re-read each pass. `cell`: the interior cell when the place is an interior (then also `space`),
//! else 0. `waits` is always 0: whether a party Wait moves the walk on is OPEN (docs/re/AI.md 22.1, round 315), so it is not claimed.
//! `seq` rises with every line sent (a game keeps the newest per NPC).
//!
//! **Delivery (docs/design/delivery.md): a fact stream.** Latest wins per NPC; sent when the walk starts, re-said every COMING_EVERY
//! (10 s) while it runs (with the ETA then), and cleared once when it ends; the current set is replayed to a game when it joins or resumes
//! (`snapshot`). A clear lost or missed while a game was away is mended by the client's age rule (Story.cpp/Eyes: an entry not re-said
//! for COMING_EVERY x 3 is dropped). Each line is logged `coming: NPC to #N eta S s from SPACE (x,y,z)` (the runner's ComingWatch,
//! tools/linux/gym/mqrun.py, reads it) and each clear `coming: NPC arrived|ended (...)`. An older client ignores the `shieldkin.story`
//! namespace: every client ModEvent handler compares its namespace exactly (Net.cpp dispatchMod) and none is `shieldkin.story`.
//! `SK_COMING_FACT=0`: off, nothing sent or logged.

use std::collections::{BTreeMap, BTreeSet};

/// Every walk's line again this often (seconds).
pub const COMING_EVERY: f64 = 10.0;

/// `SK_COMING_FACT` (default on; 0: no `shieldkin.story coming` line is sent).
pub fn on() -> bool {
    std::env::var("SK_COMING_FACT").map_or(true, |v| v != "0")
}

/// One NPC's walk to a player, as the server has it now.
#[derive(Clone, Debug, PartialEq)]
pub struct Coming {
    pub to: u16,
    /// seconds of walk left
    pub eta: f64,
    pub space: u32,
    /// the interior cell (== space) or 0
    pub cell: u32,
    pub pos: [f32; 3],
    pub waits: bool,
}

/// The fact's payload for one NPC (`None`: cleared).
pub fn payload(npc: u32, c: Option<&Coming>, seq: u32) -> String {
    match c {
        None => format!("{npc:08X} 0"),
        Some(c) => format!(
            "{npc:08X} {} {:.1} {:08X} {:08X} {:.0} {:.0} {:.0} {} {seq}",
            c.to,
            c.eta.max(0.0),
            c.space,
            c.cell,
            c.pos[0],
            c.pos[1],
            c.pos[2],
            u8::from(c.waits)
        ),
    }
}

/// The server log's line for a told walk (mqrun.py COMING_SAY_RE: `coming: ([0-9A-Fa-f]{8}) to #(\d+) eta ([\d.]+) s`).
pub fn log_line(npc: u32, c: &Coming) -> String {
    format!(
        "coming: {npc:08X} to #{} eta {:.1} s from {:08X} ({:.0},{:.0},{:.0})",
        c.to,
        c.eta.max(0.0),
        if c.cell != 0 { c.cell } else { c.space },
        c.pos[0],
        c.pos[1],
        c.pos[2]
    )
}

/// What every game was told.
#[derive(Default)]
pub struct ComingStream {
    /// NPC -> its walk now (updated each step) and when it was last said
    cur: BTreeMap<u32, (Coming, f64)>,
    seq: u32,
    /// the last step's log lines
    pub log: Vec<String>,
}

impl ComingStream {
    /// The payloads to send every joined game at `now` for the walks running `walks`: a new walk at once, each running one every
    /// COMING_EVERY, each one gone a clear (logged `arrived` when `greeted` has it, else `ended`). `on` false: nothing, nothing kept.
    pub fn step(&mut self, on: bool, now: f64, walks: BTreeMap<u32, Coming>, greeted: &BTreeSet<u32>) -> Vec<String> {
        self.log.clear();
        if !on {
            self.cur.clear();
            return Vec::new();
        }
        let mut out = Vec::new();
        for (&npc, _) in self.cur.iter().filter(|(n, _)| !walks.contains_key(n)) {
            out.push(payload(npc, None, 0));
            self.log.push(if greeted.contains(&npc) {
                format!("coming: {npc:08X} arrived (greeted): cleared")
            } else {
                format!("coming: {npc:08X} ended (its walk is no longer running): cleared")
            });
        }
        self.cur.retain(|n, _| walks.contains_key(n));
        for (npc, c) in walks {
            let due = match self.cur.get(&npc) {
                None => true,
                Some((old, at)) => now - at >= COMING_EVERY || old.to != c.to || old.space != c.space,
            };
            let at = if due {
                self.seq += 1;
                out.push(payload(npc, Some(&c), self.seq));
                self.log.push(log_line(npc, &c));
                now
            } else {
                self.cur[&npc].1
            };
            self.cur.insert(npc, (c, at));
        }
        out
    }

    /// The current set, for a game that joins or resumes (the ETAs as of the last step; cleared walks are not told).
    pub fn snapshot(&self) -> Vec<String> {
        self.cur.iter().map(|(&n, (c, _))| payload(n, Some(c), self.seq)).collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const DELPHINE: u32 = 0x13478;
    const TAMRIEL: u32 = 0x3C;

    fn walk(eta: f64) -> BTreeMap<u32, Coming> {
        BTreeMap::from([(DELPHINE, Coming { to: 2, eta, space: TAMRIEL, cell: 0, pos: [21000.0, -45000.0, 100.0], waits: false })])
    }

    #[test]
    fn sent_on_start_resaid_at_10s_with_a_falling_eta_then_cleared_on_arrival() {
        let mut s = ComingStream::default();
        let none = BTreeSet::new();
        // round 314 leg 07: Delphine's 632.8 s walk to player #2
        assert_eq!(s.step(true, 100.0, walk(632.8), &none), vec!["00013478 2 632.8 0000003C 00000000 21000 -45000 100 0 1"]);
        assert_eq!(s.log, vec!["coming: 00013478 to #2 eta 632.8 s from 0000003C (21000,-45000,100)"]);
        // not again inside 10 s
        assert!(s.step(true, 105.0, walk(627.8), &none).is_empty());
        assert!(s.log.is_empty());
        // re-said at 10 s with the ETA the walk has left then
        assert_eq!(s.step(true, 110.0, walk(622.8), &none), vec!["00013478 2 622.8 0000003C 00000000 21000 -45000 100 0 2"]);
        assert_eq!(s.log, vec!["coming: 00013478 to #2 eta 622.8 s from 0000003C (21000,-45000,100)"]);
        // the runner's regex reads it, and the pilot's parse_fact field order: npc to eta space cell x y z waits seq
        let snap = s.snapshot();
        let t: Vec<&str> = snap[0].split(' ').collect();
        assert_eq!(t.len(), 10);
        assert_eq!((t[1], t[2], t[8]), ("2", "622.8", "0"));
        // greeted: one clear, logged arrived
        let greeted = BTreeSet::from([DELPHINE]);
        assert_eq!(s.step(true, 733.0, BTreeMap::new(), &greeted), vec!["00013478 0"]);
        assert_eq!(s.log, vec!["coming: 00013478 arrived (greeted): cleared"]);
        assert!(s.step(true, 750.0, BTreeMap::new(), &none).is_empty());
        assert!(s.snapshot().is_empty());
    }

    #[test]
    fn a_cancelled_walk_is_cleared_and_logged_ended() {
        let mut s = ComingStream::default();
        s.step(true, 0.0, walk(300.0), &BTreeSet::new());
        assert_eq!(s.step(true, 3.0, BTreeMap::new(), &BTreeSet::new()), vec!["00013478 0"]);
        assert_eq!(s.log, vec!["coming: 00013478 ended (its walk is no longer running): cleared"]);
    }

    #[test]
    fn a_walk_to_another_player_is_said_at_once() {
        let mut s = ComingStream::default();
        s.step(true, 0.0, walk(300.0), &BTreeSet::new());
        let mut w = walk(250.0);
        w.get_mut(&DELPHINE).unwrap().to = 3;
        assert_eq!(s.step(true, 2.0, w, &BTreeSet::new()), vec!["00013478 3 250.0 0000003C 00000000 21000 -45000 100 0 2"]);
    }

    #[test]
    fn a_late_joiner_gets_the_current_set() {
        let mut s = ComingStream::default();
        let mut w = walk(632.8);
        w.insert(0x19DFD, Coming { to: 1, eta: 1314.0, space: 0x16BB4, cell: 0x16BB4, pos: [1.0, 2.0, 3.0], waits: false });
        s.step(true, 0.0, w.clone(), &BTreeSet::new());
        w.get_mut(&DELPHINE).unwrap().eta = 628.8;
        s.step(true, 4.0, w, &BTreeSet::new());
        assert_eq!(s.snapshot(), vec!["00013478 2 628.8 0000003C 00000000 21000 -45000 100 0 2", "00019DFD 1 1314.0 00016BB4 00016BB4 1 2 3 0 2"]);
    }

    #[test]
    fn off_sends_nothing() {
        let mut s = ComingStream::default();
        assert!(s.step(false, 0.0, walk(632.8), &BTreeSet::new()).is_empty());
        assert!(s.log.is_empty());
        assert!(s.snapshot().is_empty());
        assert!(s.step(false, 20.0, BTreeMap::new(), &BTreeSet::new()).is_empty());
    }
}
