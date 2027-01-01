//! (round 468) The server's input journal: everything from outside the one clock that reaches a result, in the order the main loop
//! reads it, so one run can be replayed through the real binary and two replays compared.
//!
//! The one clock (tickclock.rs) makes the rules a function of the tick; what still comes from outside is: the network's events and
//! the pass they arrive in, the wall readings that decide how many ticks a pass owes (and liveness, health, tiers), the transport's
//! measured round trips (round 451's `react_lead`, the lag rule), the moment a background build (leveled lists, the exteriors' NPC
//! data, interiors, story actors) is seen finished, the start's Unix stamp and the session token. Each goes through one function
//! here, which in a live run just reads it:
//!   - `SK_JOURNAL=<file>`: a live run that also writes each reading to the file;
//!   - `SK_REPLAY=<file>`: the readings come from the file instead (no peer connects; sends go nowhere: net.rs `Host::replaying`),
//!     and a background build seen finished there is waited for here, so it lands on the same pass. A replay that asks for a
//!     different reading than the journal holds at that point has diverged: it panics, naming the line (that is the determinism
//!     check: same inputs, a different path through the server).
//! Off (neither set) costs one atomic load per reading.
use crate::net::{Event, Peer};
use std::fs::File;
use std::io::{BufRead, BufReader, BufWriter, Write};
use std::sync::Mutex;
use std::sync::atomic::{AtomicU8, Ordering};

static MODE: AtomicU8 = AtomicU8::new(0); // 0 off, 1 record, 2 replay
static STATE: Mutex<Option<State>> = Mutex::new(None);

enum State {
    Record(BufWriter<File>),
    Replay { lines: Vec<String>, at: usize },
}

/// Opens the journal from `SK_JOURNAL` / `SK_REPLAY` (main.rs, once at start). Returns a line for the log when one is on.
pub fn init_from_env() -> Option<String> {
    if let Ok(p) = std::env::var("SK_REPLAY") {
        let f = File::open(&p).unwrap_or_else(|e| panic!("SK_REPLAY {p}: {e}"));
        let lines: Vec<String> = BufReader::new(f).lines().map_while(Result::ok).collect();
        let n = lines.len();
        *STATE.lock().unwrap() = Some(State::Replay { lines, at: 0 });
        MODE.store(2, Ordering::SeqCst);
        return Some(format!("journal: replaying {p} ({n} readings)"));
    }
    if let Ok(p) = std::env::var("SK_JOURNAL") {
        let f = File::create(&p).unwrap_or_else(|e| panic!("SK_JOURNAL {p}: {e}"));
        *STATE.lock().unwrap() = Some(State::Record(BufWriter::new(f)));
        MODE.store(1, Ordering::SeqCst);
        return Some(format!("journal: recording {p}"));
    }
    None
}

pub fn replaying() -> bool {
    MODE.load(Ordering::Relaxed) == 2
}

/// The journal is written out (main.rs at the end of the run; a record is also flushed every pass by `events`).
pub fn flush() {
    if let Some(State::Record(w)) = STATE.lock().unwrap().as_mut() {
        let _ = w.flush();
    }
}

fn put(line: String) {
    if let Some(State::Record(w)) = STATE.lock().unwrap().as_mut() {
        let _ = writeln!(w, "{line}");
    }
}

/// The next recorded reading, which must be of kind `kind` (its first word).
fn take(kind: &str) -> Vec<String> {
    let mut g = STATE.lock().unwrap();
    let Some(State::Replay { lines, at }) = g.as_mut() else { unreachable!() };
    let Some(l) = lines.get(*at) else {
        panic!("journal: replay diverged: wanted a `{kind}` reading after the journal's last line {}", *at)
    };
    if l.starts_with("D ") {
        // (the data line is checked once, by `data`, wherever it stands)
        *at += 1;
        drop(g);
        return take(kind);
    }
    let words: Vec<String> = l.split(' ').map(str::to_string).collect();
    if words[0] != kind {
        panic!("journal: replay diverged at line {}: wanted a `{kind}` reading, the journal has {l:?}", *at + 1);
    }
    *at += 1;
    words
}

fn hex(d: &[u8]) -> String {
    if d.is_empty() {
        return "-".into();
    }
    d.iter().map(|b| format!("{b:02x}")).collect()
}

fn unhex(s: &str) -> Vec<u8> {
    if s == "-" {
        return Vec::new();
    }
    (0..s.len() / 2).map(|i| u8::from_str_radix(&s[2 * i..2 * i + 2], 16).unwrap()).collect()
}

/// (round 468) The data the run reads (`D`, datafp.rs's fingerprint line: every extracted game-data file with its size and CRC).
/// Not a reading from outside the clock but an input all the same: the first "proof" of a non-deterministic server (leg05c,
/// one replay without SK_CELL_CACHE, one with it: no scenes.txt FP lines, load_doors.txt, line_secs.txt or startup.txt in the
/// first) was two different data sets. A replay on other data than its journal's stops here, naming the files that differ. A
/// journal from before round 468 has no `D` line: the replay says so and goes on.
pub fn data(line: &str) -> Option<String> {
    match MODE.load(Ordering::Relaxed) {
        0 => None,
        1 => {
            put(format!("D {line}"));
            None
        }
        _ => {
            let g = STATE.lock().unwrap();
            let Some(State::Replay { lines, .. }) = g.as_ref() else { unreachable!() };
            let Some(rec) = lines.iter().find_map(|l| l.strip_prefix("D ")) else {
                return Some("journal: this journal has no data line (recorded before round 468): the replay's data is not checked".into());
            };
            if rec != line {
                let a: Vec<&str> = rec.split(' ').collect();
                let b: Vec<&str> = line.split(' ').collect();
                let differ: Vec<String> = b.iter().filter(|w| !a.contains(w)).map(|w| format!("{w} (journal: {})", a.iter().find(|x| x.split('=').next() == w.split('=').next()).unwrap_or(&"-"))).collect();
                panic!("journal: replay on other data than the journal's: {}", differ.join(", "));
            }
            Some("journal: the replay's data is the journal's".into())
        }
    }
}

/// A wall-clock reading in seconds (`W`): pacing, liveness, the time sync (main.rs `fn wall`).
pub fn wall(live: impl FnOnce() -> f64) -> f64 {
    scalar("W", live)
}

/// The start's Unix stamp (`U`): the one clock's epoch (tickclock.rs `ServerClock::unix`).
pub fn unix(live: impl FnOnce() -> f64) -> f64 {
    scalar("U", live)
}

fn scalar(kind: &str, live: impl FnOnce() -> f64) -> f64 {
    match MODE.load(Ordering::Relaxed) {
        0 => live(),
        1 => {
            let v = live();
            put(format!("{kind} {:016x}", v.to_bits()));
            v
        }
        _ => f64::from_bits(u64::from_str_radix(&take(kind)[1], 16).unwrap()),
    }
}

/// A session token (`K`, main.rs `random_token`).
pub fn token(live: impl FnOnce() -> u64) -> u64 {
    match MODE.load(Ordering::Relaxed) {
        0 => live(),
        1 => {
            let v = live();
            put(format!("K {v}"));
            v
        }
        _ => take("K")[1].parse().unwrap(),
    }
}

/// The transport's round trip to `peer` in ms (`R`): the lag rule and the NPCs' reaction lead (simhost.rs `react_lead`).
pub fn rtt(peer: Peer, live: impl FnOnce() -> u32) -> u32 {
    match MODE.load(Ordering::Relaxed) {
        0 => live(),
        1 => {
            let v = live();
            put(format!("R {peer} {v}"));
            v
        }
        _ => {
            let w = take("R");
            assert_eq!(w[1].parse::<Peer>().unwrap(), peer, "journal: replay diverged: a round trip for another peer");
            w[2].parse().unwrap()
        }
    }
}

/// Whether the background build `tag` is finished (`T`). In a replay, a build the record saw finished is waited for here.
pub fn ready(tag: &str, finished: impl Fn() -> bool) -> bool {
    match MODE.load(Ordering::Relaxed) {
        0 => finished(),
        1 => {
            let v = finished();
            put(format!("T {tag} {}", v as u8));
            v
        }
        _ => {
            let w = take("T");
            assert_eq!(w[1], tag, "journal: replay diverged: another background build asked for");
            let v = w[2] == "1";
            while v && !finished() {
                std::thread::sleep(std::time::Duration::from_millis(5));
            }
            v
        }
    }
}

/// One pass's network events (`N <count> <tick>` and one line each), in the order the transport gave them.
pub fn events(tick: u64, live: impl FnOnce() -> Vec<Event>) -> Vec<Event> {
    match MODE.load(Ordering::Relaxed) {
        0 => live(),
        1 => {
            let ev = live();
            let mut g = STATE.lock().unwrap();
            if let Some(State::Record(w)) = g.as_mut() {
                let _ = writeln!(w, "N {} {tick}", ev.len());
                for e in &ev {
                    let _ = match e {
                        Event::Connect(p) => writeln!(w, "C {p}"),
                        Event::Disconnect(p) => writeln!(w, "D {p}"),
                        Event::Receive(p, d) => writeln!(w, "M {p} {}", hex(d)),
                        Event::Raw(a, port, d) => writeln!(w, "X {port} {a} {}", hex(d)),
                    };
                }
                let _ = w.flush();
            }
            ev
        }
        _ => {
            let w = take("N");
            let n: usize = w[1].parse().unwrap();
            assert_eq!(w[2].parse::<u64>().unwrap(), tick, "journal: replay diverged: a pass's events at another tick");
            (0..n)
                .map(|_| {
                    let mut g = STATE.lock().unwrap();
                    let Some(State::Replay { lines, at }) = g.as_mut() else { unreachable!() };
                    let l = lines[*at].clone();
                    *at += 1;
                    let x: Vec<&str> = l.split(' ').collect();
                    match x[0] {
                        "C" => Event::Connect(x[1].parse().unwrap()),
                        "D" => Event::Disconnect(x[1].parse().unwrap()),
                        "M" => Event::Receive(x[1].parse().unwrap(), unhex(x[2])),
                        "X" => Event::Raw(x[2].to_string(), x[1].parse().unwrap(), unhex(x[3])),
                        _ => panic!("journal: replay diverged at line {}: wanted an event, the journal has {l:?}", *at),
                    }
                })
                .collect()
        }
    }
}

/// The journal's last line was read (a replay that stopped early, or ran on, diverged).
pub fn replay_done() -> Option<(usize, usize)> {
    match STATE.lock().unwrap().as_ref() {
        Some(State::Replay { lines, at }) => Some((*at, lines.len())),
        _ => None,
    }
}
