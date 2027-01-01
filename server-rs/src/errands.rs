//! Errand Skip on the server (docs/design/errand-skip.md, docs/errands/PLAYER.md): the party's skip cooldown, the record
//! of which errands were skipped, and the rewards the rest of the party is owed.
//!
//! - **One cooldown for the party.** After any skip nobody skips another errand until the time that errand would have
//!   taken has passed (`secs`, estimated statically by tools/re/errands.py x the player's `[Errands] Cooldown`). Rotating
//!   skips between players doesn't get around it. Playing an errand is never gated.
//! - **The cooldown counts game time that was played**, not wall-clock time: a game sends a heartbeat (`tick`) every few
//!   seconds while its player is in the world and the game is unpaused; the party clock advances by the gap between
//!   heartbeats (never more than `MAX_GAP`), so a closed game, a loading screen or a paused menu stops it.
//! - **Players are known by a stable id** their game keeps (`pid`, 16 hex digits), not by the name or the session number;
//!   ledger fields are escaped.
//! - **A skip is a request with an id.** A retry (same request id) gets the same answer and does nothing twice; a second
//!   skip of the same errand instance is refused ("already"); with no answer the game doesn't skip (fails closed).
//! - **Rewards are owed exactly once.** With `Reward=each` the server records what every other player of the campaign is
//!   owed; their game applies it once the player is in the world and acknowledges (`ack`); until then it is replayed on
//!   each heartbeat, and after a rejoin or a server restart (it is in the ledger).
//! - While a skip's walk runs the quest's server-run effects go to the skipper alone (until their game says `done`), so the
//!   party is paid only by the ledger: `Reward=each` pays everyone once, `one` only the skipper, `none` completes the errand
//!   and pays nobody.
//!
//! ModEvents in `shieldkin.errands`, answered here and never relayed (every payload starts with the sender's `pid`):
//!   game -> server  ask  "<pid>"                                  how long until the party may skip?
//!                   tick "<pid>"                                  heartbeat: in the world, unpaused (also replays what is owed)
//!                   skip "<pid> <req> <quest> <inst> <secs> <each|one|none>"
//!                   done "<pid> <req>"                            the walk finished (ends the skipper's exclusive effects)
//!                   cancel "<pid> <req>"                          the walk failed: the cooldown, the errand and the shares are given back
//!                   ack  "<pid> <req>"                            an owed reward was applied here
//!   server -> game  cooldown "<secs left>"
//!                   granted  "<req> <quest> <secs>" | denied "<req> <quest> <why> <secs left>" (why: cooldown | already)
//!                   reward   "<req> <quest> <skipper session id> <secs>"

use std::collections::{BTreeMap, BTreeSet};
use std::fs::OpenOptions;
use std::io::Write;
use std::path::PathBuf;

pub const NS: &str = "shieldkin.errands";
/// Heartbeats further apart than this don't advance the party clock by the whole gap (the game was closed or paused).
const MAX_GAP: f64 = 12.0;
/// A `Reward=one` skip keeps the quest's effects for the skipper at most this long if `done` never comes.
const EXCLUSIVE_FAILSAFE: f64 = 180.0;
/// The longest cooldown a request can ask for.
const MAX_SECS: u64 = 6 * 3600;

#[derive(Debug, PartialEq, Eq, Clone)]
pub struct Reply {
    pub to: u16, // a session id
    pub name: &'static str,
    pub payload: String,
}

#[derive(Clone, Debug, PartialEq)]
struct Owed {
    pid: String,
    req: String,
    quest: String,
    from: u16,
    secs: u64,
    sent_at: f64,
}

#[derive(Default)]
pub struct Cooldowns {
    clock: f64,                              // seconds of played game time the party has had
    until: f64,                              // the clock reading at which skipping is allowed again
    last_hb: Option<f64>,                    // wall time of the latest heartbeat from anyone
    pids: BTreeMap<u16, String>,             // session id -> pid (learned from each player's events)
    roster: BTreeMap<String, String>,        // pid -> name, everyone who has played this campaign
    verdicts: BTreeMap<String, Vec<(u16, &'static str, String)>>, // req -> the answer, for a retry
    skipped: BTreeSet<String>,               // "<pid>/<quest>/<inst>": errand instances already skipped
    undo: BTreeMap<String, (String, f64)>,   // req -> (its skipped key, the cooldown before it): what a cancelled walk gives back
    owed: Vec<Owed>,
    exclusive: BTreeMap<u32, (u16, String, f64)>, // quest -> (skipper session, req, wall time it lapses): Reward=one
    path: Option<PathBuf>,
    last_clock_saved: f64,
    pub skips: u64,
    pub denied: u64,
}

pub fn enc(s: &str) -> String {
    let mut o = String::new();
    for b in s.bytes() {
        if b.is_ascii_alphanumeric() || b == b'-' || b == b'_' || b == b'.' {
            o.push(b as char);
        } else {
            o.push_str(&format!("%{b:02X}"));
        }
    }
    if o.is_empty() {
        o.push('%');
    }
    o
}

pub fn dec(s: &str) -> String {
    if s == "%" {
        return String::new();
    }
    let b = s.as_bytes();
    let mut out = Vec::new();
    let mut i = 0;
    while i < b.len() {
        if b[i] == b'%' && i + 3 <= b.len() {
            if let Some(v) = std::str::from_utf8(&b[i + 1..i + 3]).ok().and_then(|h| u8::from_str_radix(h, 16).ok()) {
                out.push(v);
                i += 3;
                continue;
            }
        }
        out.push(b[i]);
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

fn valid_pid(p: &str) -> bool {
    (8..=64).contains(&p.len()) && p.bytes().all(|c| c.is_ascii_hexdigit())
}

fn valid_hex8(q: &str) -> bool {
    q.len() == 8 && q.bytes().all(|c| c.is_ascii_hexdigit())
}

fn valid_req(r: &str) -> bool {
    (1..=40).contains(&r.len()) && r.bytes().all(|c| c.is_ascii_alphanumeric() || c == b'-' || c == b'_')
}

impl Cooldowns {
    /// Restores everything from the campaign ledger's `errand-*` lines.
    pub fn open(ledger: Option<PathBuf>) -> Cooldowns {
        let mut c = Cooldowns { path: ledger, ..Default::default() };
        let text = c.path.as_ref().and_then(|p| std::fs::read_to_string(p).ok()).unwrap_or_default();
        for line in text.lines() {
            let t: Vec<&str> = line.split_whitespace().collect();
            match t.first().copied() {
                Some("errand-player") if t.len() >= 3 => {
                    c.roster.insert(t[1].to_string(), dec(t[2]));
                }
                Some("errand-clock") if t.len() >= 2 => {
                    if let Ok(v) = t[1].parse::<f64>() {
                        c.clock = c.clock.max(v);
                    }
                }
                Some("errand-skip") if t.len() >= 13 => {
                    // errand-skip <req> <pid> quest <q> inst <inst> at <unix> secs <S> until <clock>
                    let key = format!("{}/{}/{}", t[2], t[4], dec(t[6]));
                    c.undo.insert(t[1].to_string(), (key.clone(), c.until));
                    c.skipped.insert(key);
                    if let Ok(u) = t[12].parse::<f64>() {
                        c.until = c.until.max(u);
                    }
                }
                Some("errand-owed") if t.len() >= 9 => {
                    // errand-owed <pid> <req> quest <q> from <session> secs <S>
                    c.owed.push(Owed { pid: t[1].into(), req: t[2].into(), quest: t[4].into(), from: t[6].parse().unwrap_or(0), secs: t[8].parse().unwrap_or(0), sent_at: -1e9 });
                }
                Some("errand-paid") if t.len() >= 3 => {
                    c.owed.retain(|o| !((t[1] == "*" || o.pid == t[1]) && o.req == t[2]));
                }
                Some("errand-cancel") if t.len() >= 5 => {
                    // errand-cancel <pid> <req> until <clock>: the skip with that request id is undone
                    if let Some((key, _)) = c.undo.remove(t[2]) {
                        c.skipped.remove(&key);
                    }
                    if let Ok(u) = t[4].parse::<f64>() {
                        c.until = u;
                    }
                }
                _ => {}
            }
        }
        c.clock = c.clock.max(0.0);
        c.last_clock_saved = c.clock;
        c
    }

    fn append(&self, line: &str) {
        if let Some(p) = self.path.as_ref() {
            if let Ok(mut f) = OpenOptions::new().create(true).append(true).open(p) {
                let _ = writeln!(f, "{line}");
            }
        }
    }

    pub fn remaining(&self) -> u64 {
        (self.until - self.clock).max(0.0).ceil() as u64
    }

    /// The player a quest's server-run effects go to alone (`Reward=one`, until their walk is done), if any.
    pub fn exclusive_for(&self, quest: u32, now: f64) -> Option<u16> {
        self.exclusive.get(&quest).filter(|(_, _, until)| *until > now).map(|(id, _, _)| *id)
    }

    pub fn owed_to(&self, pid: &str) -> usize {
        self.owed.iter().filter(|o| o.pid == pid).count()
    }

    fn heartbeat(&mut self, now: f64) {
        if let Some(prev) = self.last_hb {
            let gap = now - prev;
            if gap > 0.0 && gap <= MAX_GAP {
                self.clock += gap;
            }
        }
        self.last_hb = Some(now);
        if self.clock - self.last_clock_saved >= 60.0 {
            self.last_clock_saved = self.clock;
            self.append(&format!("errand-clock {:.1}", self.clock));
        }
    }

    fn session_of(&self, pid: &str) -> Option<u16> {
        self.pids.iter().find(|(_, p)| p.as_str() == pid).map(|(&s, _)| s)
    }

    /// Owed rewards for a player whose game is in the world: (re)sent at most every 10 s until acknowledged.
    fn replay(&mut self, pid: &str, session: u16, now: f64) -> Vec<Reply> {
        let mut out = Vec::new();
        for o in self.owed.iter_mut().filter(|o| o.pid == pid) {
            if now - o.sent_at >= 10.0 {
                o.sent_at = now;
                out.push(Reply { to: session, name: "reward", payload: format!("{} {} {} {}", o.req, o.quest, o.from, o.secs) });
            }
        }
        out
    }

    /// One event from the game on session `sender` (named `name`) at wall time `now` (unix seconds). `joined` are the sessions in
    /// the party now. -> the replies to send. Events that aren't ours, or are malformed, produce nothing.
    pub fn on_event(&mut self, sender: u16, name: &str, _joined: &[u16], event: &str, payload: &str, now: f64) -> Vec<Reply> {
        let t: Vec<&str> = payload.split_whitespace().collect();
        let Some(&pid) = t.first().filter(|p| valid_pid(p)) else { return Vec::new() };
        let pid = pid.to_ascii_lowercase();
        self.pids.insert(sender, pid.clone());
        if self.roster.get(&pid).map(String::as_str) != Some(name) && !name.is_empty() {
            self.roster.insert(pid.clone(), name.to_string());
            self.append(&format!("errand-player {pid} {}", enc(name)));
        }
        let mut out = Vec::new();
        match event {
            "ask" => {
                out.push(Reply { to: sender, name: "cooldown", payload: self.remaining().to_string() });
            }
            "tick" => {
                self.heartbeat(now);
                out.extend(self.replay(&pid, sender, now));
            }
            "ack" => {
                if let Some(req) = t.get(1) {
                    if self.owed.iter().any(|o| o.pid == pid && o.req == *req) {
                        self.owed.retain(|o| !(o.pid == pid && o.req == *req));
                        self.append(&format!("errand-paid {pid} {req}"));
                    }
                }
            }
            "done" => {
                if let Some(req) = t.get(1) {
                    self.exclusive.retain(|_, (_, r, _)| r != req);
                    self.undo.remove(*req);
                }
            }
            "cancel" => {
                // The walk didn't finish (a stage never happened, the speaker wasn't there): nothing was paid, so the party gets its
                // cooldown back, the errand can be tried again, and nobody is owed a share.
                if let Some(req) = t.get(1) {
                    if let Some((key, before)) = self.undo.remove(*req) {
                        self.skipped.remove(&key);
                        self.until = before;
                        self.owed.retain(|o| o.req != *req);
                        self.verdicts.remove(*req);
                        self.append(&format!("errand-cancel {pid} {req} until {:.1}", self.until));
                        self.append(&format!("errand-paid * {req}"));
                    }
                    self.exclusive.retain(|_, (_, r, _)| r != req);
                }
            }
            "skip" => {
                let (Some(&req), Some(&quest), Some(&inst), Some(secs), mode) = (t.get(1), t.get(2), t.get(3), t.get(4).and_then(|s| s.parse::<u64>().ok()), t.get(5).copied().unwrap_or("each")) else {
                    return out;
                };
                if !valid_req(req) || !valid_hex8(quest) || inst.len() > 40 || !matches!(mode, "each" | "one" | "none") {
                    return out;
                }
                if let Some(v) = self.verdicts.get(req) {   // a retry: the same answer, nothing done twice
                    return v.iter().map(|(_, n, p)| Reply { to: sender, name: n, payload: p.clone() }).collect();
                }
                let key = format!("{pid}/{quest}/{inst}");
                let answer = if self.skipped.contains(&key) {
                    self.denied += 1;
                    ("denied", format!("{req} {quest} already 0"))
                } else if self.remaining() > 0 {
                    self.denied += 1;
                    ("denied", format!("{req} {quest} cooldown {}", self.remaining()))
                } else {
                    let secs = secs.min(MAX_SECS);
                    self.skips += 1;
                    self.undo.insert(req.to_string(), (key.clone(), self.until));
                    self.skipped.insert(key.clone());
                    if secs > 0 {
                        self.until = self.clock + secs as f64;
                    }
                    self.append(&format!("errand-skip {req} {pid} quest {quest} inst {} at {now:.0} secs {secs} until {:.1}", enc(inst), self.until));
                    // owed rewards: everyone else in the campaign (online or not), exactly once each
                    if mode == "each" {
                        let others: Vec<String> = self.roster.keys().filter(|p| **p != pid).cloned().collect();
                        for p in others {
                            let o = Owed { pid: p.clone(), req: req.to_string(), quest: quest.to_string(), from: sender, secs, sent_at: -1e9 };
                            self.append(&format!("errand-owed {p} {req} quest {quest} from {sender} secs {secs}"));
                            self.owed.push(o);
                        }
                    }
                    // Whatever the mode, the quest's server-run effects on "the player" go to the skipper alone until the walk is done:
                    // the others are paid from the ledger (`each`), exactly once, or not at all (`one`, `none`).
                    if let Ok(q) = u32::from_str_radix(quest, 16) {
                        self.exclusive.insert(q, (sender, req.to_string(), now + EXCLUSIVE_FAILSAFE));
                    }
                    ("granted", format!("{req} {quest} {secs}"))
                };
                self.verdicts.insert(req.to_string(), vec![(sender, answer.0, answer.1.clone())]);
                out.push(Reply { to: sender, name: answer.0, payload: answer.1 });
                // (the party members' games are told on their next heartbeat: only a game that is in the world applies a reward)
            }
            _ => {}
        }
        out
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

#[cfg(test)]
mod tests {
    use super::*;

    const FREYA: &str = "f00000000000000a";
    const BJORN: &str = "b00000000000000b";
    const SIGRID: &str = "5000000000000c0c";

    fn tmp(tag: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("sk-errands-{tag}-{}", std::process::id()));
        std::fs::create_dir_all(&d).unwrap();
        let p = d.join("ledger.txt");
        let _ = std::fs::remove_file(&p);
        p
    }

    /// Two games online (sessions 1 and 2) heartbeating once a second for `secs` seconds from `from`.
    fn play(c: &mut Cooldowns, from: f64, secs: u32) -> f64 {
        let mut t = from;
        for _ in 0..secs {
            t += 1.0;
            c.on_event(1, "Freya", &[1, 2], "tick", FREYA, t);
            c.on_event(2, "Bjorn", &[1, 2], "tick", BJORN, t + 0.01);
        }
        t
    }

    fn skip(c: &mut Cooldowns, who: u16, pid: &str, req: &str, quest: &str, inst: &str, secs: u32, mode: &str, now: f64) -> Vec<Reply> {
        c.on_event(who, if who == 1 { "Freya" } else { "Bjorn" }, &[1, 2], "skip", &format!("{pid} {req} {quest} {inst} {secs} {mode}"), now)
    }

    fn two_players() -> Cooldowns {
        let mut c = Cooldowns::open(None);
        play(&mut c, 1000.0, 5);
        c
    }

    fn near(a: u64, b: u64) -> bool {
        (a as i64 - b as i64).abs() <= 1
    }

    #[test]
    fn a_skip_cools_down_the_whole_party_so_rotating_players_gains_nothing() {
        let mut c = two_players();
        let r = skip(&mut c, 1, FREYA, "r1", "00095125", "i1", 300, "none", 1005.0);
        assert_eq!(r, vec![Reply { to: 1, name: "granted", payload: "r1 00095125 300".into() }]);
        let t = play(&mut c, 1005.0, 100);
        assert!(near(c.remaining(), 200), "{}", c.remaining());
        // Bjorn's errand is refused during Freya's cooldown
        let r = skip(&mut c, 2, BJORN, "r2", "000BD77F", "j1", 300, "none", t);
        assert_eq!(r[0].name, "denied");
        assert!(r[0].payload.starts_with("r2 000BD77F cooldown 20"), "{}", r[0].payload);
        // asking tells the same
        assert!(near(c.on_event(2, "Bjorn", &[1, 2], "ask", BJORN, t)[0].payload.parse().unwrap(), 200));
        let t = play(&mut c, t, 202);
        assert_eq!(c.on_event(2, "Bjorn", &[1, 2], "ask", BJORN, t)[0].payload, "0");
        assert_eq!(skip(&mut c, 2, BJORN, "r3", "000BD77F", "j1", 300, "none", t)[0].name, "granted");
    }

    #[test]
    fn the_cooldown_counts_played_game_time_not_wall_clock_time() {
        let mut c = two_players();
        skip(&mut c, 1, FREYA, "r1", "00095125", "i1", 300, "none", 1005.0);
        // an hour passes with every game closed or paused: no heartbeats, no progress
        let t = 1005.0 + 3600.0;
        c.on_event(1, "Freya", &[1], "tick", FREYA, t);
        assert_eq!(c.remaining(), 300);
        // 60 s of play (a heartbeat a second) takes 60 off
        let t = play(&mut c, t, 60);
        assert!(near(c.remaining(), 240), "{}", c.remaining());
        // a 30 s gap (a loading screen, a paused menu) counts for nothing
        c.on_event(1, "Freya", &[1], "tick", FREYA, t + 30.0);
        assert!(near(c.remaining(), 240), "{}", c.remaining());
    }

    #[test]
    fn a_retry_gets_the_same_answer_and_a_second_skip_of_the_same_errand_is_refused() {
        let mut c = two_players();
        let first = skip(&mut c, 1, FREYA, "r1", "00095125", "i1", 0, "each", 1005.0);
        let again = skip(&mut c, 1, FREYA, "r1", "00095125", "i1", 0, "each", 1006.0);   // the game never heard back and asked again
        assert_eq!(first, again);
        assert_eq!(c.skips, 1);
        assert_eq!(c.owed_to(BJORN), 1);                                                  // owed once, not twice
        let dup = skip(&mut c, 1, FREYA, "r9", "00095125", "i1", 0, "each", 1007.0);     // the same errand instance, a new request
        assert_eq!(dup[0].payload, "r9 00095125 already 0");
        assert_eq!(c.owed_to(BJORN), 1);
    }

    #[test]
    fn each_owes_every_other_player_once_replays_until_acknowledged_and_survives_a_rejoin_and_a_restart() {
        let p = tmp("owed");
        let mut c = Cooldowns::open(Some(p.clone()));
        play(&mut c, 1000.0, 1);
        c.on_event(3, "Sig rid", &[1, 2], "tick", SIGRID, 1000.5);       // a third player, who then leaves
        skip(&mut c, 1, FREYA, "r1", "00095125", "i1", 60, "each", 1005.0);
        assert_eq!((c.owed_to(BJORN), c.owed_to(SIGRID), c.owed_to(FREYA)), (1, 1, 0));
        // Bjorn's next heartbeat brings the reward; it comes again 10 s later if he never acknowledged
        let r = c.on_event(2, "Bjorn", &[1, 2], "tick", BJORN, 1006.0);
        assert_eq!(r, vec![Reply { to: 2, name: "reward", payload: "r1 00095125 1 60".into() }]);
        assert!(c.on_event(2, "Bjorn", &[1, 2], "tick", BJORN, 1008.0).is_empty());
        assert_eq!(c.on_event(2, "Bjorn", &[1, 2], "tick", BJORN, 1017.0).len(), 1);
        // he rejoins on another session (a restarted game) and still gets it, then acknowledges
        let r = c.on_event(7, "Bjorn", &[1, 7], "tick", BJORN, 1030.0);
        assert_eq!((r.len(), r[0].to), (1, 7));
        c.on_event(7, "Bjorn", &[1, 7], "ack", &format!("{BJORN} r1"), 1031.0);
        assert_eq!(c.owed_to(BJORN), 0);
        assert!(c.on_event(7, "Bjorn", &[1, 7], "tick", BJORN, 1100.0).is_empty());
        // the server restarts: Sig rid, who never came back, is still owed; Bjorn is not
        let c2 = Cooldowns::open(Some(p.clone()));
        assert_eq!((c2.owed_to(SIGRID), c2.owed_to(BJORN)), (1, 0));
        let mut c2 = c2;
        let r = c2.on_event(9, "Sig rid", &[9], "tick", SIGRID, 5000.0);
        assert_eq!(r[0].payload, "r1 00095125 1 60");
        let _ = std::fs::remove_dir_all(p.parent().unwrap());
    }

    #[test]
    fn reward_one_keeps_the_quests_server_effects_for_the_skipper_until_the_walk_is_done() {
        let mut c = two_players();
        skip(&mut c, 1, FREYA, "r1", "00095125", "i1", 0, "one", 1005.0);
        assert_eq!(c.owed_to(BJORN), 0);
        assert_eq!(c.exclusive_for(0x95125, 1005.0), Some(1));
        assert_eq!(c.exclusive_for(0x95125, 1100.0), Some(1));   // however long the walk takes
        c.on_event(1, "Freya", &[1, 2], "done", &format!("{FREYA} r1"), 1120.0);
        assert_eq!(c.exclusive_for(0x95125, 1121.0), None);
        // failsafe if `done` never comes
        skip(&mut c, 1, FREYA, "r2", "000BD77F", "i2", 0, "one", 2000.0);
        assert_eq!(c.exclusive_for(0xBD77F, 2000.0 + EXCLUSIVE_FAILSAFE + 1.0), None);
    }

    #[test]
    fn a_walk_that_fails_gives_the_cooldown_the_errand_and_the_shares_back() {
        let p = tmp("cancel");
        let mut c = Cooldowns::open(Some(p.clone()));
        play(&mut c, 1000.0, 5);
        c.on_event(2, "Bjorn", &[1, 2], "tick", BJORN, 1005.5);
        skip(&mut c, 1, FREYA, "r1", "00095125", "i1", 300, "each", 1005.0);
        assert!(c.remaining() > 0 && c.owed_to(BJORN) == 1);
        c.on_event(1, "Freya", &[1, 2], "cancel", &format!("{FREYA} r1"), 1006.0);
        assert_eq!((c.remaining(), c.owed_to(BJORN)), (0, 0));
        assert_eq!(c.exclusive_for(0x95125, 1006.0), None);
        // the same errand can be tried again (a new request), and the cancel survives a restart
        assert_eq!(skip(&mut c, 1, FREYA, "r2", "00095125", "i1", 300, "each", 1007.0)[0].name, "granted");
        let mut c2 = Cooldowns::open(Some(p.clone()));
        assert_eq!(c2.owed_to(BJORN), 1);   // (only r2's share)
        c2.on_event(1, "Freya", &[1], "cancel", &format!("{FREYA} r2"), 2000.0);
        let c3 = Cooldowns::open(Some(p.clone()));
        assert_eq!((c3.remaining(), c3.owed_to(BJORN)), (0, 0));
        let _ = std::fs::remove_dir_all(p.parent().unwrap());
    }

    #[test]
    fn reward_none_completes_the_errand_and_pays_nobody_but_still_cools_down() {
        let mut c = two_players();
        let r = skip(&mut c, 1, FREYA, "r1", "00095125", "i1", 120, "none", 1005.0);
        assert_eq!(r[0].name, "granted");
        assert_eq!(c.owed_to(BJORN), 0);
        assert_eq!(c.exclusive_for(0x95125, 1005.0), Some(1));   // (the skipper's own game is paid by the quest; the client takes it back)
        assert_eq!(c.remaining(), 120);
    }

    #[test]
    fn players_are_known_by_their_stable_id_not_their_name() {
        let mut c = two_players();
        skip(&mut c, 1, FREYA, "r1", "00095125", "i1", 60, "each", 1005.0);
        // Bjorn renames himself and reconnects on a new session: still the same player, still owed
        let r = c.on_event(5, "Björn the Bold", &[1, 5], "tick", BJORN, 1105.0);
        assert_eq!(r.len(), 1);
        // someone else with Bjorn's old name is a different player
        let r = c.on_event(6, "Bjorn", &[1, 6], "tick", "e000000000000e0e", 1106.0);
        assert!(r.is_empty());
    }

    #[test]
    fn ledger_fields_are_escaped_and_read_back() {
        assert_eq!(dec(&enc("Sig rid\n%x")), "Sig rid\n%x");
        assert_eq!(dec(&enc("")), "");
        assert!(!enc("a b\nc").contains(' ') && !enc("a b\nc").contains('\n'));
        let p = tmp("esc");
        {
            let mut c = Cooldowns::open(Some(p.clone()));
            c.on_event(1, "Evil name\nerrand-owed x y z", &[1], "tick", FREYA, 10.0);
        }
        let text = std::fs::read_to_string(&p).unwrap();
        assert_eq!(text.lines().count(), 1, "{text}");
        let c = Cooldowns::open(Some(p.clone()));
        assert_eq!(c.roster.get(FREYA).map(String::as_str), Some("Evil name\nerrand-owed x y z"));
        let _ = std::fs::remove_dir_all(p.parent().unwrap());
    }

    #[test]
    fn the_cooldown_and_the_skipped_set_survive_a_server_restart() {
        let p = tmp("restart");
        {
            let mut c = Cooldowns::open(Some(p.clone()));
            play(&mut c, 1000.0, 5);
            skip(&mut c, 1, FREYA, "r1", "00095125", "i1", 600, "none", 1005.0);
            play(&mut c, 1005.0, 100);
        }
        let mut c = Cooldowns::open(Some(p.clone()));
        // (the clock is saved every minute of play: a restart loses under a minute, never gains)
        assert!(c.remaining() >= 500 && c.remaining() <= 600, "{}", c.remaining());
        assert_eq!(skip(&mut c, 1, FREYA, "r5", "00095125", "i1", 600, "none", 9000.0)[0].payload.contains("already"), true);
        let _ = std::fs::remove_dir_all(p.parent().unwrap());
    }

    #[test]
    fn malformed_and_foreign_events_do_nothing() {
        let mut c = two_players();
        assert!(c.on_event(1, "Freya", &[1], "skip", "nonsense", 1.0).is_empty());
        assert!(c.on_event(1, "Freya", &[1], "skip", &format!("{FREYA} r1 zz i1 5 each"), 1.0).is_empty());
        assert!(c.on_event(1, "Freya", &[1], "skip", &format!("{FREYA} r1 00095125 i1 5 lots"), 1.0).is_empty());
        assert!(c.on_event(1, "Freya", &[1], "shout", FREYA, 1.0).is_empty());
        assert_eq!(c.remaining(), 0);
    }

    #[test]
    fn the_server_encodes_events_the_games_decode() {
        let b = encode("granted", "r1 00095125 300");
        let e = crate::world::decode(&b).unwrap();
        assert_eq!((e.ns.as_str(), e.name.as_str(), e.payload.as_str()), (NS, "granted", "r1 00095125 300"));
    }
}
