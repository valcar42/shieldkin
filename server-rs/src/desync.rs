//! Every game acks, and every game's screen is checked against the server's ledger (docs/design/state-pipeline.md, "Acks and digests";
//! the user, 2026-11-07: "Shouldn't the server get the signal (ack) from every client, not just one cell owner? ... That way the server
//! knows all clients are in lock step, we can detect desyncs much faster based on consensus, and know there's a likely bug").
//!
//! Each game sends `dig` (a stream: latest wins) about every 1.5 s and at once when what it shows changes (at most 4 a second):
//! `"<epoch> <ack> <class mask> <cell>:<n>:<hash> ..."`: the highest fact sequence number it has applied (cumulative: sets arrive in order),
//! and for each cell it has attached (at most `MAX_CELLS`), the digest of the server-tracked state its engine SHOWS there: the facts its
//! mirror holds, of the classes in the mask, whose subject is loaded in that cell, each with the value the engine shows now, FNV-1a 64 over
//! `<class> <SUBJECT> <value>\n` in (class name, subject) order (statepipe.rs `digest_line`, StatePipe.h `Digest`). About 20 bytes plus 20 per
//! cell. The server compares each with its own digest of the ledger for that cell (cached per cell until a fact of it changes). Only on a
//! mismatch does it ask that game for the differing entries (`dq "<cell> <class>:<SUBJECT> ..."`, bounded per tick); the game answers
//! `dv "<cell> <class>:<SUBJECT>=<shown>/<mirror> ..."` (`-`: not loaded here, `?`: no fact in its mirror), listing its digest's entries
//! and the asked ones. (r1023) `x`: a character a quest created (FD......) that has no body in that game at all: this screen shows nobody for it,
//! which is a value (`NOBODY`) and compared, never a silence. (r1056) The same for the server's own spawns (NetIds, FE......), whose `death` is
//! right as nobody only once the server itself has taken the body away (storyfacts.rs `taken_away`: filed nowhere).
//!
//! What it measures (the gym's verdict): how long each subject was wrong on each game. A ledger change in a cell a game has attached is
//! owed by that game from the moment the server ordered it until its digest of that cell matches the ledger (`SHOWN ... after <s>`); a
//! subject a game's answer shows differently from the ledger is wrong from then (or from when the change was owed) until it matches
//! (`DESYNC`, then `SYNCED ... after <s>`). SYNCED means the game was seen to show the ledger's value. A divergence that ends any other
//! way (unloaded there, walked to another cell, the ledger dropped the fact, the game left) is `UNRESOLVED ... after <s> (<why>)`, then
//! `RESOLVED` if that game is later seen to show it right (r1013, `SK_DESYNC_UNRESOLVED`).
//!
//! Whose clock (r1050): the server hears of a change when it happens to compare, so an answer carries what the game itself knows, on the
//! server's clock (`Stamp`): since when it has shown the value, and when it last showed another. A stretch is measured from those, each edge
//! open by the time between two looks of the game's (at most one digest period). A stamp is taken only inside what the server can prove by
//! itself (`Tracker::stamps_on`); an answer without one is timed by the digests as before.
//!
//! A character that walks in (r1096): nobody shown for it is wrong at the earliest from when the server had it in a cell that game lists, however
//! long that cell's digests had matched without it (`Tracker::came_in_on`).
//!
//! The load window (r1050), one rule: a stretch counts from the moment the game is in the server's world and has been told the value. A game
//! still in the world it had before this server started (oldworld.rs) shows that world, and is not compared until it says `loaded`. What is
//! wrong from then on counts, however it began. A later loading screen (a save, a load door) is the game's own word in its next digest
//! (`~load@<up>,<down>`): the player saw nothing then, so that time is no part of a stretch, and what was wrong before it and after it counts.
//!
//! Diagnosis (logged with each `DESYNC`), from every game's latest answer about the subject: all games agree and differ from the server:
//! the server's model is wrong (a missing rule); one game odd: a puppet/apply bug in that game when its mirror has the server's value
//! (it was told and did not show it), a delivery fault when it does not; the games disagree among themselves and with the server: delivery.
//!
//! Scale (the Realm's hundreds of players): interest-limited (a game digests only the cells it has attached; the server compares only those),
//! one dig per game per 1.5 s, asks bounded per tick (`ASKS_PER_TICK`) and per (game, cell) (`ASK_EVERY`), every table bounded.

use std::collections::{BTreeMap, BTreeSet, VecDeque};

pub const MAX_CELLS: usize = 16;
pub const ASK_EVERY: f64 = 1.0;
pub const ASKS_PER_TICK: usize = 16;
pub const KEYS_PER_ASK: usize = 48;
/// A game's list of attached cells is current for this long (it digests every 1.5 s).
pub const FRESH: f64 = 5.0;
/// Shorter catch-ups are counted, not logged (a Realm's thousands of ordinary applies).
pub const LOG_MIN: f64 = 0.25;
pub const BEHIND_LOG: f64 = 5.0;
/// No digest from a game for this long (it sends one every 1.5 s; a load screen is a few seconds): what it shows is unknown.
pub const SILENT: f64 = 15.0;
/// (r1023) What `x` in a `dv` reads as: that game has no body for a character a quest of the server's created. Right only while the server has
/// the character off (its `enable` fact 0).
pub const NOBODY: i32 = i32::MIN;
/// (r1046) A game digests every 1.5 s at least: two digests further apart than this say nothing of the time between them.
const DIG_GAP: f64 = 2.0;
/// (r1050) The two ends that say nothing of the screen: the server's own cells moved on, not the game's view (`Tracker::follow_on`; desync_bar.py UNSEEN).
/// (r1058) The words of a `dv` read (a Helgen cell holds over 200 facts, and the entries are in order: past 192 the last ones were never read).
const DV_WORDS: usize = 1024;
/// (r1058) A game owes a thing in a cell it shows it in, is asked there, and says nothing of it for this long: open, as a thing shown wrong.
const NO_WORD: f64 = 3.0;
const SAID_MOST: usize = 200;
/// (r1058) `Wrong::shown` of such a thing.
const UNSAID: i32 = i32::MIN + 1;
const LEFT_CELL: &str = "it left the cell that was compared";
const LIST_FULL: &str = "its cell is not in the game's full list";
/// (r1050) Loading screens remembered of a game.
const SCREENS: usize = 16;
const CAP: usize = 65_536;
/// (r1096) The moves from cell to cell remembered of a fact's subject.
const MOVES: usize = 8;
const PENDING_CAP: usize = 256;

/// The server's side of the comparison (statepipe.rs `Pipe`).
pub trait Ledger {
    fn digest(&mut self, cell: u32, mask: u32) -> (u32, u64);
    fn facts(&self, cell: u32, mask: u32) -> Vec<(String, u32, i32, u64)>;
    fn fact(&self, cls: &str, subject: u32) -> Option<(i32, u64)>;
    fn cell(&self, cls: &str, subject: u32) -> Option<u32>;
    fn epoch(&self) -> u32;
    fn seq(&self) -> u64;
    fn unacked_since(&self, sseq: u64) -> Option<f64>;
    fn class_bit(&self, cls: &str) -> Option<u32>;
}

impl Ledger for crate::statepipe::Pipe {
    fn digest(&mut self, cell: u32, mask: u32) -> (u32, u64) {
        self.cell_digest(cell, mask)
    }
    fn facts(&self, cell: u32, mask: u32) -> Vec<(String, u32, i32, u64)> {
        self.cell_facts(cell, mask)
    }
    fn fact(&self, cls: &str, subject: u32) -> Option<(i32, u64)> {
        crate::statepipe::Pipe::fact(self, cls, subject)
    }
    fn cell(&self, cls: &str, subject: u32) -> Option<u32> {
        crate::statepipe::Pipe::fact_cell(self, cls, subject)
    }
    fn epoch(&self) -> u32 {
        self.epoch
    }
    fn seq(&self) -> u64 {
        crate::statepipe::Pipe::seq(self)
    }
    fn unacked_since(&self, sseq: u64) -> Option<f64> {
        crate::statepipe::Pipe::unacked_since(self, sseq)
    }
    fn class_bit(&self, cls: &str) -> Option<u32> {
        crate::statepipe::class_index(cls).filter(|&i| i < 32).map(|i| 1u32 << i)
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct Dig {
    pub epoch: u32,
    pub ack: u64,
    pub mask: u32,
    pub cells: Vec<(u32, u32, u64)>,
}

pub fn parse_dig(p: &str) -> Option<Dig> {
    let t: Vec<&str> = p.split_whitespace().collect();
    if t.len() < 3 {
        return None;
    }
    let mut d = Dig { epoch: u32::from_str_radix(t[0], 16).ok()?, ack: t[1].parse().ok()?, mask: u32::from_str_radix(t[2], 16).ok()?, cells: Vec::new() };
    for c in t[3..].iter().take(MAX_CELLS) {
        let mut it = c.split(':');
        let (Some(cell), Some(n), Some(h)) = (it.next().and_then(|x| u32::from_str_radix(x, 16).ok()), it.next().and_then(|x| x.parse().ok()), it.next().and_then(|x| u64::from_str_radix(x, 16).ok())) else { continue };
        if cell != 0 {
            d.cells.push((cell, n, h));
        }
    }
    Some(d)
}

/// One entry of a `dv`: (class, subject, what the engine shows: None not loaded here, what its mirror holds: None no fact).
pub type Entry = (String, u32, Option<i32>, Option<i32>);

pub fn parse_dv(p: &str) -> Option<(u32, Vec<Entry>)> {
    parse_dv_of(p, 4 * KEYS_PER_ASK)
}

fn parse_dv_of(p: &str, words: usize) -> Option<(u32, Vec<Entry>)> {
    let mut t = p.split_whitespace();
    let cell = u32::from_str_radix(t.next()?, 16).ok()?;
    let mut v = Vec::new();
    for e in t.take(words) {
        let Some((key, val)) = e.split_once('=') else { continue };
        let Some((cls, subj)) = key.split_once(':') else { continue };
        let Some(subj) = u32::from_str_radix(subj, 16).ok() else { continue };
        let (shown, mirror) = val.split_once('/').unwrap_or((val, "?"));
        let shown = if shown == "x" { Some(NOBODY) } else { shown.parse().ok() };
        v.push((cls.to_string(), subj, shown, mirror.parse().ok()));
    }
    Some((cell, v))
}

/// (r1050) What a game knows of the value it answers with, in seconds of the server's clock: `~<class>:<SUBJECT>@<first>,<other>,<value>,<run>`
/// after the answer's entries (`-`: not known; a server without this skips the word).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Stamp {
    /// the first look at which it showed this value
    pub first: f64,
    /// the last look at which it showed another, and that value (None: not loaded there)
    pub other: Option<(f64, Option<i32>)>,
    /// the first look of that other value's run
    pub run: Option<f64>,
}

pub fn parse_stamps(p: &str) -> BTreeMap<(String, u32), Stamp> {
    let num = |x: &str| x.parse::<f64>().ok().filter(|v| v.is_finite());
    let one = |w: &str| {
        let (key, val) = w.strip_prefix('~')?.split_once('@')?;
        let (cls, subj) = key.split_once(':')?;
        let v: Vec<&str> = val.split(',').collect();
        let &[first, other, value, run] = v.as_slice() else { return None };
        let value = if value == "x" { Some(NOBODY) } else { value.parse().ok() };
        Some(((cls.to_string(), u32::from_str_radix(subj, 16).ok()?), Stamp { first: num(first)?, other: num(other).map(|t| (t, value)), run: num(run) }))
    };
    p.split_whitespace().skip(1).filter(|w| w.starts_with('~')).take(KEYS_PER_ASK).filter_map(one).collect()
}

/// (r1050) The game's last loading screen, in its first digest after it: when it came up and when it went, on the server's clock.
fn parse_screen(p: &str) -> Option<(f64, f64)> {
    let (a, b) = p.split_whitespace().find_map(|w| w.strip_prefix("~load@"))?.split_once(',')?;
    let (a, b) = (a.parse::<f64>().ok()?, b.parse::<f64>().ok()?);
    (a.is_finite() && b.is_finite() && a < b).then_some((a, b))
}

impl Stamp {
    /// In order, and never after the server heard it.
    fn heard(mut self, now: f64) -> Stamp {
        self.first = self.first.min(now);
        self.other = self.other.map(|(t, v)| (t.min(self.first), v));
        self.run = self.run.zip(self.other).map(|(r, o)| r.min(o.0));
        self
    }
}

/// (r1046) The digest a game sends of a cell that it answers so: the entries it shows there of the facts its mirror holds (StatePipe.h `Digest`).
fn answer_hash(entries: &[Entry]) -> u64 {
    let shown: BTreeMap<(&str, u32), i32> = entries.iter().filter(|e| e.3.is_some()).filter_map(|e| e.2.filter(|v| *v != NOBODY).map(|v| ((e.0.as_str(), e.1), v))).collect();
    shown.iter().fold(crate::statepipe::FNV_OFFSET, |h, ((c, s), v)| crate::statepipe::fnv1a(h, crate::statepipe::digest_line(c, *s, *v).as_bytes()))
}

/// (r1050) The end's words where part of the time was behind a loading screen.
fn screen_word(hid: f64) -> String {
    if hid > 0.0 { format!("; {hid:.2} s behind its loading screen not counted") } else { String::new() }
}

/// A shown value in a log line.
fn word(v: i32) -> String {
    match v {
        NOBODY => "nobody".to_string(),
        UNSAID => "no answer".to_string(),
        _ => v.to_string(),
    }
}

/// Whether a game that shows `v` for a subject shows the ledger's `sv`. Nobody there (r1023) is right for a character the server has off.
fn agrees(l: &impl Ledger, cls: &str, subj: u32, v: i32, sv: i32) -> bool {
    v == sv
        || (v == NOBODY
            && if cls == "enable" {
                sv == 0
            } else {
                // (r1056: or a spawn the server took away since it asked: the word and the despawn cross)
                l.fact("enable", subj).is_some_and(|f| f.0 == 0) || (crate::servermade::net_id(subj) && l.cell(cls, subj).unwrap_or(0) == 0)
            })
}

/// (r1023, `SK_DESYNC_CELL_SILENT`) A cell a game has attached and answers with `-` for every fact the ledger holds there.
struct Blank {
    since: f64,
    said: bool,
    /// when the server's own enables were last asked about it (r1046)
    looked: f64,
}

#[derive(Default)]
struct Game {
    ack: u64,
    mask: u32,
    /// cell -> (its digest's hash, last listed at, last matched the ledger at)
    cells: BTreeMap<u32, (u64, f64, Option<f64>)>,
    behind_logged: f64,
    /// its last digest, and since when it has been silent (logged once per silence)
    last_dig: f64,
    silent_since: Option<f64>,
}

struct Wrong {
    since: f64,
    cell: u32,
    shown: i32,
    /// (r1013) the ledger's value when it was last found wrong (None: the ledger had no fact, the game's mirror did), and the ack that proves
    /// its mirror dropped such a fact (`u64::MAX`: it had acked everything and still held it, so no ack proves it)
    server: Option<i32>,
    drop_ack: u64,
    /// (r1046) from when to when it is known to have been wrong without a break, the longest such stretch before that, and what that cell's
    /// digests (the game's, the ledger's) were while it was (None: that answer did not account for the game's digest)
    first: f64,
    last: f64,
    least: f64,
    /// when the cell's digests stopped being those: until an answer says so, nothing is known of it since
    other: Option<f64>,
    while_: Option<(u64, u64)>,
    /// when it was right again at the latest, where that is before the word that says so
    ended: Option<f64>,
    /// (r1050) the last time the server itself knows it was wrong, whatever a stamp says; and before when it cannot have begun
    proved: f64,
    floor: Option<f64>,
}

impl Wrong {
    /// (r1046) It is known to be wrong now, and since `from`: one stretch with the one before unless something else was digested in between.
    fn wrong_at(&mut self, from: f64, now: f64) {
        if self.other.take().is_some_and(|t| from > t) || now - self.last > DIG_GAP {
            self.least = self.least.max(self.last - self.first);
            self.first = from.max(self.last);
        }
        self.last = now;
    }
}

/// (r1013) A divergence that ended without the game showing the ledger's value.
struct Unresolved {
    since: f64,
    at: f64,
}

/// (r1013) What the end of a comparison proves about a subject that was wrong.
enum End {
    /// the game shows the ledger's value
    Agreed,
    /// nothing is known: why
    Not(&'static str),
    /// the game may still be told (a retraction it has not acked): stays wrong
    Wait,
}

#[derive(Default, Debug)]
pub struct Stats {
    pub digs: u64,
    pub compared: u64,
    pub matched: u64,
    pub mismatched: u64,
    pub explained: u64,
    pub asks: u64,
    pub replies: u64,
    pub desyncs: u64,
    pub synced: u64,
    pub shown_fast: u64,
    pub shown_late: u64,
    pub stale_epoch: u64,
    pub max_wrong: f64,
    pub max_behind: f64,
    pub silences: u64,
    pub max_silent: f64,
    /// (r1013, `SK_DESYNC_UNRESOLVED`) divergences ended without agreement; those later seen right; ledger changes owed and never seen shown;
    /// divergences that ended because the ledger took the value the game showed; answers that explained a difference with facts not asked about
    pub unresolved: u64,
    pub resolved: u64,
    pub unshown: u64,
    pub yielded: u64,
    pub part_explained: u64,
    /// (r1023) cells a game had attached for `SILENT` seconds without showing one of the ledger's facts there
    pub blank_cells: u64,
}

#[derive(Default)]
pub struct Tracker {
    games: BTreeMap<u16, Game>,
    /// ledger changes a game owes (it has the cell attached): (game, cell) -> (class, subject) -> since
    pending: BTreeMap<(u16, u32), BTreeMap<(String, u32), f64>>,
    wrong: BTreeMap<(u16, String, u32), Wrong>,
    /// each game's latest answer about a subject (the diagnosis): what it shows, its mirror's value, when
    seen: BTreeMap<(String, u32), BTreeMap<u16, (i32, Option<i32>, f64)>>,
    /// (game, cell) -> (its hash, the ledger's) whose difference its answer showed to be no real one (a subject not loaded there)
    explained: BTreeMap<(u16, u32), (u64, u64)>,
    /// (r679) when a game was last known to show a subject right: its answer about it matched the ledger, or its digest of the cell matched
    /// or was the explained one. A wrong stretch starts there, not at the cell's last full match (which another, explained subject can hold
    /// back for the rest of a scene: batch-1212-0857 56c8fc16-1 measured a 0.26 s crossing as 111-152 s from 63.870)
    right_at: BTreeMap<(u16, String, u32), f64>,
    cell_right_at: BTreeMap<(u16, u32), f64>,
    asked: BTreeMap<(u16, u32), f64>,
    queue: VecDeque<(u16, u32)>,
    /// each game's last ack, kept after it leaves (the run's summary)
    last_ack: BTreeMap<u16, u64>,
    pub stats: Stats,
    /// lines for the server log (`desync: ...`), drained by the caller
    pub log: Vec<String>,
    /// (r832, `SK_DESYNC_SINCE_CHANGE=1`, default off) a wrong stretch never starts before the server's change of the value the game shows
    /// wrongly. A fact the server's own sim sets with no cell (`state: set (the server's sim) door 0010757B 0 a 00000000 0 0 167`) is owed
    /// by no game (`on_change` skips cell 0), so its stretch started at the game's last known-right answer or digest, BEFORE the change:
    /// batch-1218-0407/96c3c152 door 0010757B `since 94.648` (#1), 94.759 (#2), 94.796 (#3) for a change at about 95.3, measured 2.78-2.93 s.
    pub since_change: bool,
    /// (r832, `SK_DESYNC_ASK_WRONG=1`, default off) a (game, cell) with a subject open as wrong is asked at the owed cadence (0.25 s), not
    /// once a second: its SYNCED comes with the first digest after its engine shows the ledger's (a cell-0 fact is never owed, so after its
    /// DESYNC the next ask waited out ASK_EVERY and the next digest: about 1 s of the 2.8-2.9 s in the same run).
    pub ask_wrong: bool,
    /// (r843, `SK_DESYNC_ASK_DUE`, on since batch 455, =0 off) an owed (game, cell)'s digest that comes within the 0.25 s after its last ask is asked about
    /// when that time is up, not dropped. A game digests at once when what it shows changes, then not for 1.5 s: the dropped one was the digest
    /// that said the door had moved, and the stretch ran on to the next. batch-1218-1913/34e66556 door 0010757B: three games put it on within
    /// 18 ms and their swings ended alike, yet #1 and #3 read 0.31 and 0.33 s and #2 1.94 s.
    pub ask_due: bool,
    /// (game, cell) -> when it is to be asked (`ask_due`)
    due: BTreeMap<(u16, u32), f64>,
    /// (r1019, `SK_DESYNC_ASK_EXPLAINED`, on, =0 off) a digest its answer explained before is asked about all the same while a subject is open
    /// as wrong in that cell. A game that showed the ledger's (explained: another subject not loaded there), went wrong for a moment and
    /// came back digests exactly the explained pair again: never asked, never closed (codex-faces/rim, 15 Dec: Freya's 000D9609 back at 0
    /// after 0.5 s by her own log, wrong for 19.89 s here, until the cell unloaded).
    pub ask_explained: bool,
    /// (r1013, `SK_DESYNC_UNRESOLVED`, on, =0 off) SYNCED only when the game was seen to show the ledger's value: a digest that matched with the
    /// subject's fact in that cell, or its answer about the subject. A divergence that ends any other way (its cell unloaded there, the actor
    /// walked to another cell, the ledger dropped the fact, the game left) is `UNRESOLVED ... (<why>)`, and `RESOLVED` if that game is later
    /// seen to show it right. Off: all of them were SYNCED, so a character disabled on one screen was "in step" once it changed cell.
    pub unresolved_on: bool,
    unresolved: BTreeMap<(u16, String, u32), Unresolved>,
    /// (r1023, `SK_CREATED_IN_DIGEST`, on, =0 off; storyfacts.rs `created_in_digest_on`) what a game says it shows of a character a quest created
    /// (FD......) is compared. Off: not read, as before (such a fact was filed under cell 0 and no game was asked).
    pub cast_on: bool,
    /// (r1056, `SK_SPAWNS_IN_DIGEST`, on, =0 off; storyfacts.rs `spawns_in_digest_on`) what a game says it shows of the server's own spawn (a NetId,
    /// FE......) is compared. Off: not read, as before (no game could say anything of one but `-`): stall-mq105-80-push on 467, the phantom
    /// FE000001 dead on three screens and the cell "never compared". What the ledger holds of one is owed either way.
    pub spawns_on: bool,
    /// (r1023, `SK_DESYNC_CELL_SILENT`, on, =0 off) a game that has a cell attached and answers `-` for every fact the ledger holds there was never
    /// compared and never counted. For longer than `SILENT` it is a divergence of the cell itself (class word `cell`): `DESYNC #2 cell 0000984A`,
    /// then SYNCED when it shows one of them, or UNRESOLVED when the cell unloads or the facts go, so the gym's bar counts it as any other.
    pub cell_silent_on: bool,
    /// (r1046, `SK_DESYNC_CELL_OFF`, on, =0 off) a cell is not owed a fact of a reference the server itself has disabled: a disabled reference has no
    /// 3D, so a game that answers `-` for its door or lock shows what the server has, nothing. An `enable` fact is still owed (a game says it of a
    /// disabled one too), and a game that does show the reference is compared as any other. The silence is timed from when the server enables it.
    /// nav-helgen-party-gate, 25 Dec: Helgen's two gates 000A9D96 and 000AA79F, off since MQ101DragonAttack 10 enabled their opposite parent
    /// 001041B0, shut and locked in the ledger: two cells "never compared" for 156 s on every game.
    pub cell_off_on: bool,
    /// (r1046, `SK_DESYNC_EXPLAINED_OWED`, on, =0 off) a change the server takes back at once (on, then off) leaves the ledger's digest as it was; a
    /// game whose own digest is the explained one again shows what it showed when its answer explained it, so what it owed there is settled:
    /// shown, or not loaded there. Off: it stayed owed, and nobody asked (an explained digest is quiet), until the cell next changed:
    /// nav-helgen-party-gate, 25 Dec, 82 enables of #1 `SHOWN after` 8.61 and 11.06 s that no answer ever had wrong.
    pub explained_owed: bool,
    /// (r1046, `SK_DESYNC_SPAN`, on, =0 off) how long a subject was wrong, from both sides, in its own line: `[wrong 0.24 to 0.56 s]`. A game sends a
    /// digest at once when what it shows changes, so an answer that accounts for a digest (`answer_hash`) holds for as long as the game has sent
    /// that same digest: at least the longest unbroken run of digests that were answered as wrong; at most (`after`) from `since` to the first digest of the
    /// state that was then answered as right, or to the server's change when the server moved. Off: to the answer itself, which came up to an ask
    /// and a digest period late (nav-helgen-party-gate, 25 Dec: a flash of under a second read as 2.06 s).
    pub span_on: bool,
    /// (r1050, `SK_DESYNC_STAMPS`, on, =0 off) the edges of a stretch are the game's own (`Stamp`), inside what the server can prove: it does not
    /// begin before the game was last known right, the server's change or the game's own world, nor after the first digest like the answer that has it
    /// wrong; it does not end before the last answer or digest that has it wrong, nor after the word that says so. A lying game can only make its own
    /// stretch shorter by what those leave open. Off, or no stamp: by the digests and answers alone (nav-helgen-party-gate, 26 Dec, #3 FD00007C:
    /// wrong for at most 0.25 s by its own log, on again when the server next asked, 1.98 s later).
    pub stamps_on: bool,
    /// (r1050, `SK_DESYNC_IN_WORLD`, on, =0 off) the load window (the module comment). Off: a game that rejoined a fresh server in its old world
    /// was compared there (stall-mq101-368-soldiers, 26 Dec, #3 FD000081 `UNRESOLVED after 7.13 s`: all of it before the game's save was loaded).
    pub in_world_on: bool,
    /// the games whose world is older than this server's start: since when, and how many of their digests were not compared
    outside: BTreeMap<u16, (f64, u64)>,
    /// each game's loading screens since it joined, the newest `SCREENS` of them, each inside a silence of its digests the server saw (over
    /// `DIG_GAP`): a game sends none behind its screen, so one that says it was loading while it sent them is not believed
    screens: BTreeMap<u16, VecDeque<(f64, f64)>>,
    /// (r1050, `SK_DESYNC_FOLLOW`, on, =0 off) a thing last shown wrong that left the compared cell is still on the player's screen for all the server
    /// knows (a game lists 16 cells and has 25 attached): that game is asked about it in the cell the server has it in now, once a second, until it
    /// shows it right (RESOLVED), has nothing of it to show (`GONE`) or its cell is digested again. fight-flying-dragon, 26 Dec: FD00008A, nobody
    /// on three screens, walked to 00009A07 1.3 s later and was compared by nobody from then on.
    pub follow_on: bool,
    follow: BTreeMap<(u16, String, u32), f64>,
    /// (r1096, `SK_DESYNC_CAME_IN`, on, =0 off) nobody shown for a character is wrong at the earliest from when the server had it in a cell that game
    /// lists. A cell's digests matched before it walked in say nothing of it: section-00-mq101-560-30 on 473, FD000220 came from 00009790 (loaded in no
    /// game) into 000097AF at about 116.7, every game made its body within 0.1 s, and #2 read `since 114.815`, that cell's last match: 2.22 s.
    /// Only for `NOBODY`; off for a full list (the cell it came from may be loaded there and not listed); a walk between two cells the game
    /// lists, or one it came to from nowhere, moves nothing.
    pub came_in_on: bool,
    /// (class, subject) -> its moves, oldest first: from which cell, to which, and when it was last known in the first
    came: BTreeMap<(String, u32), VecDeque<(u32, u32, f64)>>,
    /// when a game last stopped listing a cell
    left: BTreeMap<(u16, u32), f64>,
    /// (r1058, `SK_DESYNC_ELSEWHERE`, on, =0 off) a game may show a placed thing in another cell than the ledger files it under (by its own
    /// answers: `shown_in`). Its answer about the ledger's cell says `-` of it, or leaves it out (an ask names 48 facts, the game adds what it
    /// shows there), so what it owed there was settled by nobody until the next digest of that cell, up to 1.5 s later (sk/net/StatePipe.h
    /// kDigEvery), which was read as `SHOWN` then, shown or not. nav-helgen-party-gate, 26 Dec: 000E248E, 000F3404/7/8, 0010326C, 1.56 to 1.87 s
    /// on all three games at once. On: the game is asked in the cell it shows it in, at once, and only its answer there settles it.
    pub elsewhere_on: bool,
    /// the things said to be shown elsewhere (one line for each and game, `SAID_MOST` in all)
    said_elsewhere: BTreeSet<(u16, String, u32)>,
    /// when each game's world was last taken as the server's
    in_world: BTreeMap<u16, f64>,
    /// since when each game's digest of a cell has been the one it is, with no gap in its digests
    steady: BTreeMap<(u16, u32), (u64, f64, f64)>,
    blank: BTreeMap<(u16, u32), Blank>,
    /// the silences that ended without it, and when: RESOLVED if that game shows a fact of that cell later
    blank_lost: BTreeMap<(u16, u32), f64>,
    /// the cell each game last said it shows a subject in (an actor that walked on is compared there, not in the cell its fact is filed under)
    shown_in: BTreeMap<(u16, String, u32), u32>,
}

impl Tracker {
    /// The tracker with its switches from the environment (main.rs).
    pub fn from_env() -> Tracker {
        Tracker {
            since_change: std::env::var("SK_DESYNC_SINCE_CHANGE").is_ok_and(|v| v.trim() == "1"), // (r832, 12-17)
            ask_wrong: std::env::var("SK_DESYNC_ASK_WRONG").is_ok_and(|v| v.trim() == "1"),       // (r832, 12-17)
            ask_due: std::env::var("SK_DESYNC_ASK_DUE").map_or(true, |v| v.trim() != "0"),           // (r843, 12-18)
            ask_explained: std::env::var("SK_DESYNC_ASK_EXPLAINED").map_or(true, |v| v.trim() != "0"), // (r1019, 12-24)
            unresolved_on: std::env::var("SK_DESYNC_UNRESOLVED").map_or(true, |v| v.trim() != "0"), // (r1013, 12-24)
            cast_on: crate::storyfacts::created_in_digest_on(),
            spawns_on: crate::storyfacts::spawns_in_digest_on(),
            cell_silent_on: std::env::var("SK_DESYNC_CELL_SILENT").map_or(true, |v| v.trim() != "0"), // (r1023, 12-25)
            cell_off_on: std::env::var("SK_DESYNC_CELL_OFF").map_or(true, |v| v.trim() != "0"), // (r1046, 12-25)
            explained_owed: std::env::var("SK_DESYNC_EXPLAINED_OWED").map_or(true, |v| v.trim() != "0"), // (r1046, 12-25)
            span_on: std::env::var("SK_DESYNC_SPAN").map_or(true, |v| v.trim() != "0"), // (r1046, 12-25)
            stamps_on: std::env::var("SK_DESYNC_STAMPS").map_or(true, |v| v.trim() != "0"), // (r1050, 12-26)
            follow_on: std::env::var("SK_DESYNC_FOLLOW").map_or(true, |v| v.trim() != "0"), // (r1050, 12-26)
            elsewhere_on: std::env::var("SK_DESYNC_ELSEWHERE").map_or(true, |v| v.trim() != "0"), // (r1058, 12-26)
            came_in_on: std::env::var("SK_DESYNC_CAME_IN").map_or(true, |v| v.trim() != "0"), // (r1096, 12-27)
            in_world_on: std::env::var("SK_DESYNC_IN_WORLD").map_or(true, |v| v.trim() != "0"), // (r1050, 12-26)
            ..Default::default()
        }
    }

    /// (r1050) A game joined; `old`: in the world it had before this server started (oldworld.rs holds it until it says `loaded`).
    pub fn joined(&mut self, id: u16, old: bool, now: f64) {
        if !self.in_world_on {
            return;
        }
        if old {
            self.outside.insert(id, (now, 0));
        } else {
            self.in_world.insert(id, now);
        }
    }

    /// (r1050) A game's world is the server's from now: it said `loaded`, or the server takes it as it is.
    pub fn entered(&mut self, id: u16, now: f64) {
        if !self.in_world_on {
            return;
        }
        self.in_world.insert(id, now);
        if let Some((t, n)) = self.outside.remove(&id) {
            self.log.push(format!("{now:.3} INWORLD #{id} after {:.2} s in the world it had before this server started: {n} digests of that world not compared", now - t));
        }
    }

    /// The games not compared yet.
    pub fn outside(&self) -> Vec<u16> {
        self.outside.keys().copied().collect()
    }

    /// A game's `dig`.
    pub fn on_dig(&mut self, from: u16, payload: &str, now: f64, l: &mut impl Ledger) {
        let Some(d) = parse_dig(payload) else { return };
        self.stats.digs += 1;
        if d.epoch != l.epoch() {
            self.stats.stale_epoch += 1; // (another run's ledger: its join replay is on its way)
            return;
        }
        let g = self.games.entry(from).or_default();
        if let Some((up, down)) = parse_screen(payload).filter(|_| self.in_world_on && g.last_dig > 0.0 && now - g.last_dig > DIG_GAP) {
            let (up, down) = (up.max(g.last_dig), down.min(now));
            if up < down {
                let v = self.screens.entry(from).or_default();
                if v.len() >= SCREENS {
                    v.pop_front();
                }
                v.push_back((up, down));
            }
        }
        if let Some(t) = g.silent_since.take() {
            self.stats.max_silent = self.stats.max_silent.max(now - t);
            self.log.push(format!("{now:.3} HEARD #{from} after {:.2} s silent", now - t));
        }
        g.last_dig = now;
        g.ack = d.ack;
        self.last_ack.insert(from, d.ack);
        g.mask = d.mask;
        if let Some(o) = self.outside.get_mut(&from) {
            o.1 += 1;
            return;
        }
        if let Some(t) = l.unacked_since(d.ack) {
            let behind = now - t;
            self.stats.max_behind = self.stats.max_behind.max(behind);
            if behind > BEHIND_LOG && (g.behind_logged == 0.0 || now - g.behind_logged > 10.0) {
                g.behind_logged = now;
                self.log.push(format!("{now:.3} BEHIND #{from}: acked {}, the server is at {} ({behind:.1} s behind)", d.ack, l.seq()));
            }
        }
        // cells it no longer lists: nothing more is owed there (unloaded); what was wrong there ends
        let listed: BTreeSet<u32> = d.cells.iter().map(|c| c.0).collect();
        let gone: Vec<u32> = g.cells.keys().copied().filter(|c| !listed.contains(c)).collect();
        let full = d.cells.len() >= MAX_CELLS; // (a full list may leave out a cell that is still loaded)
        for &cell in &gone {
            g.cells.remove(&cell);
        }
        for cell in gone {
            self.steady.remove(&(from, cell));
            if self.came_in_on {
                if self.left.len() > CAP {
                    self.left.clear(); // (bounded)
                }
                self.left.insert((from, cell), now);
            }
            self.end_blank((from, cell), now, "its cell unloaded there, never compared", false);
            let owed = self.pending.remove(&(from, cell));
            self.cell_right_at.remove(&(from, cell));
            if self.unresolved_on {
                let why = if full { LIST_FULL } else { "its cell unloaded there" };
                for ((cls, subj), since) in owed.into_iter().flatten() {
                    self.unshown(from, &cls, subj, now - since, now, why);
                }
                self.end_unresolved(from, Some(cell), now, why);
            } else {
                self.end_wrong(from, Some(cell), now, "unloaded there");
            }
        }
        for (cell, n, h) in d.cells {
            self.stats.compared += 1;
            let (sn, sh) = l.digest(cell, d.mask);
            if self.span_on {
                let e = self.steady.entry((from, cell)).or_insert((h, now, now));
                if e.0 != h || now - e.2 > DIG_GAP {
                    *e = (h, now, now);
                }
                e.2 = now;
                for (_, w) in self.wrong.iter_mut().filter(|(k, w)| k.0 == from && w.cell == cell) {
                    if w.while_ != Some((h, sh)) || now - w.last > DIG_GAP {
                        w.other.get_or_insert(now);
                    }
                    if w.while_ == Some((h, sh)) {
                        w.wrong_at(now, now);
                    }
                }
            }
            if self.stamps_on {
                // (the digest of the answer that had it wrong, and the server has not moved: still wrong, whatever else changed in that cell)
                for (k, w) in self.wrong.iter_mut().filter(|(k, w)| k.0 == from && w.cell == cell && w.while_.is_some_and(|d| d.0 == h)) {
                    if l.fact(&k.1, k.2).map(|f| f.0) == w.server {
                        w.proved = now;
                    }
                }
            }
            if n > 0 {
                self.end_blank((from, cell), now, "it shows facts there now", true);
            } else if sn == 0 {
                self.end_blank((from, cell), now, "the ledger holds no fact there any more, never compared", false);
            }
            let g = self.games.entry(from).or_default();
            let e = g.cells.entry(cell).or_insert((h, now, None));
            e.0 = h;
            e.1 = now;
            if (n, h) == (sn, sh) {
                e.2 = Some(now);
                self.cell_right_at.insert((from, cell), now);
                self.stats.matched += 1;
                self.matched(from, cell, d.mask, now, "its digest matches", l);
                continue;
            }
            self.stats.mismatched += 1;
            // (r1019, SK_DESYNC_ASK_EXPLAINED; r1023, with `cast_on`: two agents found the one fault) not while a subject of the cell is open as wrong:
            // the game shows again what an earlier answer explained, so that subject is right again, and only its answer says so (a cell with one
            // thing unloaded there never matches in full)
            let doubted = (self.ask_explained || self.cast_on) && self.wrong.iter().any(|(k, w)| k.0 == from && w.cell == cell);
            if !doubted && self.explained.get(&(from, cell)) == Some(&(h, sh)) {
                self.stats.explained += 1;
                if self.cell_right_at.len() > CAP {
                    self.cell_right_at.clear(); // (bounded)
                }
                self.cell_right_at.insert((from, cell), now); // (it shows what it showed when its answer explained the difference)
                if self.explained_owed {
                    self.ask_elsewhere(from, cell, now, l);
                    let kept = self.pending.remove(&(from, cell)).into_iter().flatten().filter_map(|(k, since)| {
                        if self.elsewhere(from, cell, &k).is_some() {
                            return Some((k, since)); // (r1058: this cell's digest says nothing of it)
                        }
                        let (cls, subj) = k;
                        if self.right_at.contains_key(&(from, cls.clone(), subj)) {
                            self.shown(from, &cls, subj, now - since, now);
                        } else {
                            self.unshown(from, &cls, subj, now - since, now, "not loaded in that cell there");
                        }
                        None
                    }).collect::<BTreeMap<_, _>>();
                    if !kept.is_empty() {
                        self.pending.insert((from, cell), kept);
                    }
                }
                continue;
            }
            let owed = self.pending.get(&(from, cell)).is_some_and(|p| !p.is_empty())
                || self.awaited(from, cell)
                || (self.ask_wrong && self.wrong.iter().any(|(k, w)| k.0 == from && w.cell == cell)); // (r832, SK_DESYNC_ASK_WRONG)
            let every = if owed { 0.25 } else { ASK_EVERY };
            let last = self.asked.get(&(from, cell)).copied();
            if last.is_none_or(|t| now - t >= every) {
                if !self.queue.contains(&(from, cell)) {
                    self.queue.push_back((from, cell));
                }
            } else if let (true, true, Some(t)) = (self.ask_due, owed, last) {
                self.due.insert((from, cell), t + every); // (r843, SK_DESYNC_ASK_DUE)
            }
        }
    }

    /// (r1058) The cell this game shows a thing in, where that is another one it has attached than `cell`, which the ledger files it under.
    fn elsewhere(&self, from: u16, cell: u32, key: &(String, u32)) -> Option<u32> {
        let at = self.shown_in.get(&(from, key.0.clone(), key.1)).copied().filter(|_| self.elsewhere_on)?;
        (at != cell && self.games.get(&from).is_some_and(|g| g.cells.contains_key(&at))).then_some(at)
    }

    /// (r1058) Whether this game owes a thing it shows in `at`, filed under another cell.
    fn awaited(&self, from: u16, at: u32) -> bool {
        self.elsewhere_on && self.pending.range((from, 0)..=(from, u32::MAX)).any(|((_, c), p)| *c != at && p.keys().any(|k| self.elsewhere(from, *c, k) == Some(at)))
    }

    /// (r1058) Where this game owes `key`, if it does: in the cell it answers about, else in the one the ledger files it under.
    fn owed_in(&self, from: u16, cell: u32, key: &(String, u32)) -> Option<u32> {
        if self.pending.get(&(from, cell)).is_some_and(|p| p.contains_key(key)) {
            return Some(cell);
        }
        self.pending.range((from, 0)..=(from, u32::MAX)).find(|(_, p)| self.elsewhere_on && p.contains_key(key)).map(|((_, c), _)| *c)
    }

    /// (r1058) What this game owes in `cell` and shows in other cells: it is asked there, at the owed cadence. One it says nothing of for
    /// `NO_WORD` s is open from the server's change on (the bar's to fail), until it says it shows it.
    fn ask_elsewhere(&mut self, from: u16, cell: u32, now: f64, l: &impl Ledger) {
        let Some(p) = self.pending.get(&(from, cell)).filter(|_| self.elsewhere_on) else { return };
        let there: Vec<((String, u32), f64, u32)> = p.iter().filter_map(|(k, &since)| self.elsewhere(from, cell, k).map(|at| (k.clone(), since, at))).collect();
        for (key, since, at) in there {
            let k = (from, at);
            match self.asked.get(&k).copied().filter(|t| now - t < 0.25) {
                Some(t) => _ = self.due.insert(k, t + 0.25),
                None if !self.queue.contains(&k) => self.queue.push_back(k),
                None => {}
            }
            let wk = (from, key.0, key.1);
            if self.said_elsewhere.len() < SAID_MOST && self.said_elsewhere.insert(wk.clone()) {
                self.log.push(format!("{now:.3} ELSEWHERE #{from} {} {:08X}: shown in cell {at:08X}, filed under {cell:08X}: asked there (SK_DESYNC_ELSEWHERE)", wk.1, wk.2));
            }
            if now - since <= NO_WORD || self.wrong.contains_key(&wk) || self.wrong.len() >= CAP {
                continue;
            }
            let server = l.fact(&wk.1, wk.2).map(|f| f.0);
            self.stats.desyncs += 1;
            self.log.push(format!("{now:.3} DESYNC #{from} {} {:08X}: shows no answer, server {} since {since:.3}: asked in cell {at:08X}, where it showed it before", wk.1, wk.2, server.map_or("none".to_string(), |v| v.to_string())));
            self.wrong.insert(wk, Wrong { since, cell: at, shown: UNSAID, server, drop_ack: u64::MAX, first: since, last: since, least: 0.0, other: None, while_: None, ended: None, proved: since, floor: Some(since) });
        }
    }

    /// What a matching digest of `cell` proves about a subject that was wrong there (r1013).
    fn proves(&self, k: &(u16, String, u32), w: &Wrong, in_cell: bool, l: &impl Ledger) -> End {
        match l.fact(&k.1, k.2) {
            // the digest is the ledger's facts of this cell, each with the value the game shows: it proves this one only if it is among them
            Some(_) if in_cell => End::Agreed,
            Some(_) => End::Not(LEFT_CELL),
            None if w.server.is_some() => End::Not("the ledger dropped the fact"),
            None if self.games.get(&k.0).is_some_and(|g| g.ack >= w.drop_ack) => End::Agreed, // (its mirror took the retraction)
            None if w.drop_ack == u64::MAX => End::Not(LEFT_CELL),
            None => End::Wait,
        }
    }

    fn matched(&mut self, from: u16, cell: u32, mask: u32, now: f64, why: &str, l: &impl Ledger) {
        let owed = self.pending.remove(&(from, cell));
        self.explained.remove(&(from, cell));
        let keys: Vec<(u16, String, u32)> = self.wrong.iter().filter(|(k, w)| k.0 == from && w.cell == cell).map(|(k, _)| k.clone()).collect();
        if !self.unresolved_on {
            for ((cls, subj), since) in owed.into_iter().flatten() {
                self.shown(from, &cls, subj, now - since, now);
            }
            for k in keys {
                self.synced(k, now, why);
            }
            return;
        }
        let open = self.unresolved.range((from, String::new(), 0)..).next().is_some_and(|(k, _)| k.0 == from);
        if owed.is_none() && keys.is_empty() && !open {
            return; // (the ordinary digest: nothing to settle)
        }
        let here: BTreeSet<(String, u32)> = l.facts(cell, mask).into_iter().map(|f| (f.0, f.1)).collect();
        for (key, since) in owed.into_iter().flatten() {
            // (a retracted fact: the game's digest no longer lists it, as the ledger's)
            if here.contains(&key) || l.fact(&key.0, key.1).is_none() {
                self.shown(from, &key.0, key.1, now - since, now);
            } else {
                self.unshown(from, &key.0, key.1, now - since, now, "it left the cell that was compared");
            }
        }
        for k in keys {
            let Some(w) = self.wrong.get(&k) else { continue };
            match self.proves(&k, w, here.contains(&(k.1.clone(), k.2)), l) {
                End::Agreed => self.agreed(k, now, why, l),
                End::Not(reason) => self.unresolve(k, now, reason),
                End::Wait => {}
            }
        }
        if open {
            let seen: Vec<(u16, String, u32)> = self.unresolved.keys().filter(|k| k.0 == from && here.contains(&(k.1.clone(), k.2))).cloned().collect();
            for k in seen {
                self.resolved(k, now, why);
            }
        }
    }

    /// The game was seen to show the ledger's value of a subject that was wrong there. When the ledger moved to what the game showed, and
    /// not the game to the ledger's, the line says so: they agree, but nothing proves the game takes the server's word.
    fn agreed(&mut self, k: (u16, String, u32), now: f64, why: &str, l: &impl Ledger) {
        let Some(w) = self.wrong.get(&k) else { return };
        if w.server.is_some() && l.fact(&k.1, k.2).is_some_and(|f| agrees(l, &k.1, k.2, w.shown, f.0)) {
            self.stats.yielded += 1;
            self.synced(k, now, &format!("{why}; the server's value became what it showed"));
        } else {
            self.synced(k, now, why);
        }
    }

    /// (r1050) How much of the time from `a` to `b` a game's loading screen was up.
    fn behind(&self, from: u16, a: f64, b: f64) -> f64 {
        self.screens.get(&from).map_or(0.0, |v| v.iter().map(|s| (s.1.min(b) - s.0.max(a)).max(0.0)).sum())
    }

    /// (r1046) At least and at most how long it was wrong.
    fn span(&self, w: &Wrong, most: f64) -> String {
        if self.span_on { format!(" [wrong {:.2} to {most:.2} s]", (w.last - w.first).max(w.least).clamp(0.0, most)) } else { String::new() }
    }

    /// A divergence ended without agreement: its own outcome, never SYNCED.
    fn unresolve(&mut self, k: (u16, String, u32), now: f64, why: &str) {
        let Some(w) = self.wrong.remove(&k) else { return };
        let hid = self.behind(k.0, w.since, now);
        let lasted = now - w.since - hid;
        let span = self.span(&w, lasted);
        self.stats.unresolved += 1;
        self.stats.max_wrong = self.stats.max_wrong.max(lasted);
        let sv = w.server.map_or("none".to_string(), |v| v.to_string());
        self.log.push(format!("{now:.3} UNRESOLVED #{} {} {:08X} after {lasted:.2} s ({why}; it showed {}, server {sv}{}){span}", k.0, k.1, k.2, word(w.shown), screen_word(hid)));
        // (the differences its answers explained are asked about once more: that is how a character that walked on is seen again)
        self.explained.retain(|e, _| e.0 != k.0);
        if self.follow_on && (why == LEFT_CELL || why == LIST_FULL) && self.follow.len() < CAP {
            self.follow.insert(k.clone(), now);
        }
        while self.unresolved.len() >= CAP {
            self.unresolved.pop_first(); // (bounded)
        }
        self.unresolved.insert(k, Unresolved { since: w.since, at: now });
    }

    /// The game shows the ledger's value of a subject whose divergence had ended unresolved.
    fn resolved(&mut self, k: (u16, String, u32), now: f64, why: &str) {
        if let Some(u) = self.unresolved.remove(&k) {
            self.stats.resolved += 1;
            self.log.push(format!("{now:.3} RESOLVED #{} {} {:08X} after {:.2} s unresolved ({why})", k.0, k.1, k.2, now - u.at));
        }
    }

    /// (r1050) A followed subject that game has nothing of to show: how it ended is known now.
    fn gone(&mut self, k: &(u16, String, u32), now: f64, why: &str) {
        if self.follow.remove(k).is_some() && !self.wrong.contains_key(k) && self.unresolved.contains_key(k) {
            self.log.push(format!("{now:.3} GONE #{} {} {:08X} ({why})", k.0, k.1, k.2));
        }
    }

    /// A ledger change this game owed, ended without its being seen to show it (it was never seen wrong either: counted, not a divergence).
    fn unshown(&mut self, from: u16, cls: &str, subj: u32, took: f64, now: f64, why: &str) {
        let took = took - self.behind(from, now - took, now);
        self.stats.unshown += 1;
        if took >= LOG_MIN {
            self.log.push(format!("{now:.3} UNSHOWN #{from} {cls} {subj:08X} owed {took:.2} s ({why})"));
        }
    }

    fn end_unresolved(&mut self, from: u16, cell: Option<u32>, now: f64, why: &str) {
        let keys: Vec<(u16, String, u32)> = self.wrong.iter().filter(|(k, w)| k.0 == from && cell.is_none_or(|c| w.cell == c)).map(|(k, _)| k.clone()).collect();
        for k in keys {
            self.unresolve(k, now, why);
        }
    }

    /// `took`: from the server's change to when it was shown, `now` or a moment before.
    fn shown(&mut self, from: u16, cls: &str, subj: u32, took: f64, now: f64) {
        let took = (took - self.behind(from, now - took, now)).max(0.0);
        self.stats.max_wrong = self.stats.max_wrong.max(took);
        if took >= LOG_MIN {
            self.stats.shown_late += 1;
            self.log.push(format!("{now:.3} SHOWN #{from} {cls} {subj:08X} after {took:.2} s"));
        } else {
            self.stats.shown_fast += 1;
        }
    }

    fn synced(&mut self, k: (u16, String, u32), now: f64, why: &str) {
        if let Some(w) = self.wrong.remove(&k) {
            let end = w.ended.unwrap_or(now);
            let hid = self.behind(k.0, w.since, end);
            let lasted = (end - w.since - hid).max(0.0);
            let span = self.span(&w, lasted);
            self.stats.synced += 1;
            self.stats.max_wrong = self.stats.max_wrong.max(lasted);
            self.log.push(format!("{now:.3} SYNCED #{} {} {:08X} after {lasted:.2} s ({why}{}){span}", k.0, k.1, k.2, screen_word(hid)));
        }
    }

    fn end_wrong(&mut self, from: u16, cell: Option<u32>, now: f64, why: &str) {
        let keys: Vec<(u16, String, u32)> = self.wrong.iter().filter(|(k, w)| k.0 == from && cell.is_none_or(|c| w.cell == c)).map(|(k, _)| k.clone()).collect();
        for k in keys {
            self.synced(k, now, why);
        }
    }

    /// The ledger changed (statepipe.rs `take_changes`): every game that has that cell attached owes it from `at`.
    pub fn on_change(&mut self, cls: &str, subject: u32, cell: u32, at: f64, now: f64, l: &impl Ledger) {
        let Some(bit) = l.class_bit(cls).filter(|_| cell != 0) else { return };
        for (&id, g) in &self.games {
            if g.mask & bit == 0 || !g.cells.get(&cell).is_some_and(|c| now - c.1 < FRESH) {
                continue;
            }
            let p = self.pending.entry((id, cell)).or_default();
            if p.len() < PENDING_CAP {
                p.entry((cls.to_string(), subject)).or_insert(at);
            }
        }
    }

    /// (r1096) Facts filed under another cell since (`Pipe::take_moves`): (class, subject, from, to). `seen`: when each was last known in the first.
    pub fn on_moves(&mut self, moves: Vec<(String, u32, u32, u32)>, seen: f64) {
        for (cls, subj, from, to) in moves.into_iter().filter(|_| self.came_in_on) {
            if self.came.len() > CAP {
                self.came.clear(); // (bounded)
            }
            let v = self.came.entry((cls, subj)).or_default();
            if v.len() >= MOVES {
                v.pop_front();
            }
            v.push_back((from, to, seen));
        }
    }

    /// (r1096) The latest the server knows a subject filed under `cell` to have been outside every cell this game lists. None: not known.
    fn came_in(&self, from: u16, cell: u32, key: &(String, u32)) -> Option<f64> {
        let g = self.games.get(&from).filter(|g| self.came_in_on && g.cells.len() < MAX_CELLS)?;
        let mut at = cell;
        for &(old, new, seen) in self.came.get(key)?.iter().rev() {
            if new != at || old == 0 {
                return None;
            }
            // (listed now, or until after it had left that cell: it was that game's to show there)
            if !g.cells.contains_key(&old) && self.left.get(&(from, old)).is_none_or(|t| *t < seen) {
                return Some(seen);
            }
            at = old;
        }
        None
    }

    /// The asks due this tick: (to whom, `dq` payload). Bounded: `ASKS_PER_TICK` in all.
    pub fn drain_asks(&mut self, now: f64, l: &impl Ledger) -> Vec<(u16, String)> {
        self.drain_asks_with(now, l, &|_| false)
    }

    /// `drain_asks`, with the references the server itself has disabled (r1046, `cell_off_on`).
    pub fn drain_asks_with(&mut self, now: f64, l: &impl Ledger, disabled: &dyn Fn(u32) -> bool) -> Vec<(u16, String)> {
        self.silences(now);
        self.blanks(now, l, disabled);
        if !self.due.is_empty() {
            let up: Vec<(u16, u32)> = self.due.iter().filter(|(_, &t)| now >= t).map(|(k, _)| *k).collect();
            for k in up {
                self.due.remove(&k);
                // (only what is still owed or wrong there: a digest that matched since has settled it)
                let open = self.pending.get(&k).is_some_and(|p| !p.is_empty()) || self.awaited(k.0, k.1) || self.wrong.iter().any(|(w, v)| w.0 == k.0 && v.cell == k.1);
                if open && !self.queue.contains(&k) {
                    self.queue.push_back(k);
                }
            }
        }
        let mut out = Vec::new();
        let due: Vec<(u16, String, u32)> = self.follow.iter().filter(|(_, &t)| now >= t).map(|(k, _)| k.clone()).take(ASKS_PER_TICK / 2).collect();
        for k in due {
            match l.cell(&k.1, k.2).filter(|c| *c != 0) {
                Some(cell) => {
                    out.push((k.0, format!("{cell:08X} {}:{:08X}", k.1, k.2)));
                    self.stats.asks += 1;
                    self.follow.insert(k, now + ASK_EVERY);
                }
                None => self.gone(&k, now, "the server has it nowhere now"),
            }
        }
        while out.len() < ASKS_PER_TICK {
            let Some((id, cell)) = self.queue.pop_front() else { break };
            let Some(g) = self.games.get(&id) else { continue };
            let mut keys: Vec<String> = l.facts(cell, g.mask).into_iter().take(KEYS_PER_ASK).map(|f| format!("{}:{:08X}", f.0, f.1)).collect();
            if let Some(p) = self.pending.get(&(id, cell)) {
                for (cls, subj) in p.keys() {
                    let k = format!("{cls}:{subj:08X}");
                    if keys.len() < KEYS_PER_ASK && !keys.contains(&k) {
                        keys.push(k); // (a retracted fact it may still show)
                    }
                }
            }
            self.asked.insert((id, cell), now);
            self.stats.asks += 1;
            out.push((id, format!("{cell:08X} {}", keys.join(" ")).trim_end().to_string()));
        }
        if self.asked.len() > CAP {
            self.asked.retain(|_, t| now - *t < FRESH); // (bounded)
        }
        out
    }

    /// A game's `dv`: its answer about a cell's entries.
    pub fn on_dv(&mut self, from: u16, payload: &str, now: f64, l: &mut impl Ledger) {
        let Some((cell, entries)) = parse_dv_of(payload, if self.elsewhere_on { DV_WORDS } else { 4 * KEYS_PER_ASK }) else { return };
        if self.outside.contains_key(&from) {
            return;
        }
        let stamps = if self.stamps_on { parse_stamps(payload) } else { BTreeMap::new() };
        self.stats.replies += 1;
        let ack = self.games.get(&from).map_or(0, |g| g.ack);
        let mut real = 0;
        let answered: BTreeSet<(String, u32)> = if self.unresolved_on { entries.iter().map(|e| (e.0.clone(), e.1)).collect() } else { BTreeSet::new() };
        // (r1046) this answer accounts for the digest the game sends: what it says has been so since the first digest like it
        let steady = self.steady.get(&(from, cell)).copied().filter(|e| self.span_on && now - e.2 <= DIG_GAP && answer_hash(&entries) == e.0);
        let sh = self.games.get(&from).map_or(0, |g| g.mask);
        let sh = if steady.is_some() { l.digest(cell, sh).1 } else { 0 };
        let entries: Vec<Entry> = entries.into_iter().filter(|e| (self.cast_on || !crate::story::is_story_made(e.1)) && (self.spawns_on || !crate::servermade::net_id(e.1))).collect(); // (r1023, r1056)
        // (r1050) an answer about a followed subject, in a cell that game does not digest: nothing else in it is compared
        let listed = self.games.get(&from).is_some_and(|g| g.cells.contains_key(&cell));
        let followed = |t: &Tracker, e: &Entry| t.follow.contains_key(&(from, e.0.clone(), e.1));
        let only = !listed && entries.iter().any(|e| followed(self, e));
        // (`x` with no stamp is an older client's: it says so of a cell it has not attached too)
        let entries: Vec<Entry> = entries.into_iter().filter(|e| !only || (followed(self, e) && (e.2 != Some(NOBODY) || stamps.contains_key(&(e.0.clone(), e.1))))).collect();
        if !self.follow.is_empty() {
            for e in entries.iter().filter(|e| l.cell(&e.0, e.1) == Some(cell)) {
                let k = (from, e.0.clone(), e.1);
                match e.2 {
                    None => self.gone(&k, now, "nothing of it to show in the cell the server has it in"),
                    Some(v) if listed || l.fact(&e.0, e.1).is_none_or(|f| agrees(&*l, &e.0, e.1, v, f.0)) => _ = self.follow.remove(&k),
                    Some(_) => {}
                }
            }
        }
        self.answered(from, cell, &entries, now, l);
        if self.elsewhere_on {
            // (r1058: a thing it showed here and no longer does is not looked for here)
            let here: BTreeSet<(&str, u32)> = entries.iter().filter(|e| e.2.is_some()).map(|e| (e.0.as_str(), e.1)).collect();
            self.shown_in.retain(|k, c| k.0 != from || *c != cell || here.contains(&(k.1.as_str(), k.2)));
        }
        for (cls, subj, shown, mirror) in entries {
            let server = l.fact(&cls, subj);
            let key = (cls.clone(), subj);
            let Some(v) = shown else {
                // not loaded here: nothing it must show now
                if self.elsewhere(from, cell, &key).is_some() {
                    continue; // (r1058: it shows it in another cell, and is asked there)
                }
                let owed = self.pending.get_mut(&(from, cell)).and_then(|p| p.remove(&key));
                if !self.unresolved_on {
                    self.synced((from, cls, subj), now, "unloaded there");
                    continue;
                }
                if let Some(since) = owed {
                    self.unshown(from, &cls, subj, now - since, now, "not loaded in that cell there");
                }
                // (`-` is about the asked cell only: a character that walked into another cell and is wrong there stays wrong)
                let k = (from, cls, subj);
                if self.wrong.get(&k).is_some_and(|w| w.cell == cell) {
                    self.unresolve(k, now, "not loaded in that cell there");
                }
                continue;
            };
            if self.seen.len() > CAP {
                self.seen.clear(); // (bounded)
            }
            let right = match server {
                Some((sv, _)) => agrees(l, &cls, subj, v, sv),
                None => mirror.is_none(), // (no fact anywhere: whatever its engine shows is its own)
            };
            // (r1046) since when what it says is so: not before the server's own last word on it (it may be the server that moved)
            let state_from = steady.zip(server.and_then(|s| l.unacked_since(s.1.saturating_sub(1)))).map_or(now, |(e, set)| e.1.max(set).min(now));
            // (r1096) nor, of nobody, before the server had the character in a cell this game lists: that digest was of the cell without it
            let came = if v == NOBODY && !right { self.came_in(from, cell, &key).map(|t| t.min(now)) } else { None };
            let state_from = came.map_or(state_from, |t| state_from.max(t));
            let stamp = stamps.get(&key).map(|s| s.heard(now));
            let set = server.and_then(|s| l.unacked_since(s.1.saturating_sub(1)));
            // (r1050) the other value it showed before: nothing it had to show, or the ledger's (None: it does not say)
            let was_right = |s: &Stamp| s.other.map(|(_, ov)| ov.is_none_or(|ov| server.is_some_and(|sv| agrees(&*l, &cls, subj, ov, sv.0))));
            // (r1023: nobody there, and rightly: for the diagnosis it shows what the server has)
            let as_shown = if v == NOBODY && right { server.map_or(v, |s| s.0) } else { v };
            self.seen.entry(key.clone()).or_default().insert(from, (as_shown, mirror, now));
            if right {
                if self.right_at.len() > CAP {
                    self.right_at.clear(); // (bounded)
                }
                self.right_at.insert((from, cls.clone(), subj), now);
                let k = (from, cls.clone(), subj);
                // (r1050) right since the game's own first look at it, but not before the server's change, nor before it was last proved wrong
                let mut right_from = state_from;
                if let Some(s) = stamp {
                    let proved = self.wrong.get(&k).map(|w| w.proved);
                    right_from = [Some(s.first), set, proved].into_iter().flatten().fold(0.0, f64::max).min(now);
                    if let (Some(w), Some((o, ov)), Some(run)) = (self.wrong.get_mut(&k), s.other, s.run) {
                        if ov == Some(w.shown) && w.server == server.map(|s| s.0) {
                            // (the wrong value's own run, all of it: it may have begun before the answer that found it; the server has not moved)
                            w.since = w.since.min(run.max(w.floor.unwrap_or(w.since)));
                            w.least = w.least.max(o.min(right_from) - run.max(w.since));
                        }
                    }
                }
                let owed_in = self.owed_in(from, cell, &key).unwrap_or(cell);
                if let Some(since) = self.pending.get_mut(&(from, owed_in)).and_then(|p| p.remove(&key)) {
                    self.shown(from, &cls, subj, (right_from - since).max(0.0), now);
                }
                if !self.unresolved_on {
                    self.synced(k, now, "its answer matches");
                } else if server.is_none() && self.wrong.get(&k).is_some_and(|w| w.server.is_some()) {
                    self.unresolve(k, now, "the ledger dropped the fact");
                } else {
                    if let Some(w) = self.wrong.get_mut(&k) {
                        w.ended = Some(if stamp.is_some() { right_from } else { state_from.max(w.last) });
                    }
                    self.agreed(k.clone(), now, "its answer matches", l);
                    if server.is_some() {
                        self.resolved(k, now, "its answer matches");
                    }
                }
                continue;
            }
            real += 1;
            let wk = (from, cls.clone(), subj);
            let drop_ack = if ack >= l.seq() { u64::MAX } else { l.seq() };
            if let Some(w) = self.wrong.get_mut(&wk) {
                w.shown = v;
                match stamp {
                    Some(s) if s.first.max(set.unwrap_or(0.0)) <= w.last => (w.other, w.last) = (None, now), // (unbroken by its own looks: one stretch)
                    _ => w.wrong_at(state_from, now),
                }
                w.proved = now;
                w.while_ = steady.map(|e| (e.0, sh));
                if self.unresolved_on {
                    // (where it is wrong now: a character that walked on is compared there from here on)
                    w.cell = cell;
                    if server.is_some() {
                        w.server = server.map(|s| s.0);
                    }
                }
                continue;
            }
            // (r679) the stretch starts when the game was last known to show it right; for a fact it has not acked yet (its answer crossed the
            // server's change before the tracker was told of it), no earlier than that change
            let owed_in = self.owed_in(from, cell, &key).unwrap_or(cell);
            let owed = self.pending.get(&(from, owed_in)).and_then(|p| p.get(&key)).copied();
            let known = self.right_at.get(&wk).copied().into_iter().chain(self.cell_right_at.get(&(from, cell)).copied()).reduce(f64::max);
            let changed = server.filter(|s| ack < s.1).and_then(|s| l.unacked_since(s.1 - 1));
            let mut since = owed.or(known.into_iter().chain(changed).reduce(f64::max)).unwrap_or(now).min(now);
            if self.since_change && owed.is_none() {
                // (r832, SK_DESYNC_SINCE_CHANGE) not before the server set the value it shows wrongly (the fact's own `at`)
                if let Some(at) = server.and_then(|s| l.unacked_since(s.1.saturating_sub(1))) {
                    since = since.max(at.min(now));
                }
            }
            let world = self.in_world.get(&from).copied().filter(|_| owed.is_none());
            // (r1050) not before the game was in the server's world, or the first digest that shows it, where that came a moment earlier
            if let Some(t) = world {
                since = since.max(t.min(state_from));
            }
            // (r1096) what is owed is a change of the fact in this cell: it was here then
            let came = came.filter(|_| owed.is_none());
            if let Some(t) = came {
                since = since.max(t);
            }
            let floor = owed.or([known, set, world, came].into_iter().flatten().reduce(f64::max));
            if let Some(s) = stamp {
                let begun = match was_right(&s) {
                    Some(true) => s.other.map(|o| o.0),
                    Some(false) => None,   // (wrong before that too, as another value: as without a stamp)
                    None => Some(s.first), // (its first look since it was told, or since its loading screen)
                };
                if let Some(b) = begun {
                    since = floor.map_or(b, |f| f.max(b)).min(state_from);
                }
            }
            // (r1013) found again soon after it ended unresolved (it walked from one loaded cell to the next): one stretch, not two
            if let Some(u) = self.unresolved.remove(&wk).filter(|u| now - u.at <= FRESH) {
                since = since.min(u.since);
            }
            if self.wrong.len() < CAP {
                self.wrong.insert(wk, Wrong { since, cell, shown: v, server: server.map(|s| s.0), drop_ack, first: state_from.max(since), last: now, least: 0.0, other: None, while_: steady.map(|e| (e.0, sh)), ended: None, proved: now, floor });
            }
            self.stats.desyncs += 1;
            let sv = server.map_or("none".to_string(), |s| s.0.to_string());
            let sseq = server.map_or(0, |s| s.1);
            let m = mirror.map_or("none".to_string(), |m| m.to_string());
            let v = word(v);
            let why = self.diagnose(&key, cell, from, server.map(|s| s.0), mirror, ack, sseq, now);
            self.log.push(format!("{now:.3} DESYNC #{from} {cls} {subj:08X}: shows {v}, server {sv} (its mirror {m}, acked {ack} of {sseq}) since {since:.3}: {why}"));
        }
        self.ask_elsewhere(from, cell, now, l);
        if real == 0 {
            if let Some(h) = self.games.get(&from).and_then(|g| g.cells.get(&cell)).map(|c| c.0) {
                let mask = self.games.get(&from).map_or(0, |g| g.mask);
                let sh = l.digest(cell, mask).1;
                // (r1013) an ask names at most KEYS_PER_ASK facts: a fact past them that this game was never told is not in its answer
                if self.unresolved_on && l.facts(cell, mask).iter().any(|f| !answered.contains(&(f.0.clone(), f.1))) {
                    self.stats.part_explained += 1;
                }
                if self.explained.len() > CAP {
                    self.explained.clear(); // (bounded)
                }
                self.explained.insert((from, cell), (h, sh));
            }
        }
    }

    /// (r1023) A game's answer about a cell: where it shows each subject, and whether it shows any of the ledger's facts there at all.
    fn answered(&mut self, from: u16, cell: u32, entries: &[Entry], now: f64, l: &impl Ledger) {
        if !self.cell_silent_on && !self.elsewhere_on {
            return;
        }
        let mut any = false;
        for (cls, subj, shown, _) in entries {
            if shown.is_some() {
                any = true;
                if self.shown_in.len() > CAP {
                    self.shown_in.clear(); // (bounded)
                }
                self.shown_in.insert((from, cls.clone(), *subj), cell);
            }
        }
        if !self.cell_silent_on {
            return;
        }
        if any {
            self.end_blank((from, cell), now, "it shows facts there now", true);
        } else if !self.blank.contains_key(&(from, cell)) && self.blank.len() < CAP && !self.owed_there(from, cell, l).is_empty() {
            self.blank.insert((from, cell), Blank { since: now, said: false, looked: now });
        }
    }

    /// The ledger's facts of a cell this game has attached that it shows in no other cell it has attached.
    fn owed_there(&self, from: u16, cell: u32, l: &impl Ledger) -> Vec<(String, u32)> {
        let Some(g) = self.games.get(&from).filter(|g| g.cells.contains_key(&cell)) else { return Vec::new() };
        l.facts(cell, g.mask)
            .into_iter()
            .filter(|f| self.cast_on || !crate::story::is_story_made(f.1))
            .filter(|f| !self.shown_in.get(&(from, f.0.clone(), f.1)).is_some_and(|c| *c != cell && g.cells.contains_key(c)))
            .map(|f| (f.0, f.1))
            .collect()
    }

    /// The cells silent for longer than `SILENT` (a game whose digests stopped altogether is `silences`' to say).
    fn blanks(&mut self, now: f64, l: &impl Ledger, disabled: &dyn Fn(u32) -> bool) {
        if self.cell_off_on {
            // (r1046: once a second, so that the time runs from when the server enables what is there)
            let look: Vec<(u16, u32)> = self.blank.iter().filter(|(_, b)| !b.said && now - b.looked >= 1.0).map(|(k, _)| *k).collect();
            for k in look {
                let owed = self.owed_there(k.0, k.1, l);
                let off = !owed.is_empty() && owed.iter().all(|(cls, subj)| cls != "enable" && disabled(*subj));
                if let Some(b) = self.blank.get_mut(&k) {
                    b.looked = now;
                    if off {
                        b.since = now;
                    }
                }
            }
        }
        let due: Vec<(u16, u32)> = self.blank.iter().filter(|(k, b)| (b.said || now - b.since > SILENT) && self.games.get(&k.0).is_some_and(|g| now - g.last_dig < FRESH)).map(|(k, _)| *k).collect();
        for k in due {
            let mut owed = self.owed_there(k.0, k.1, l);
            if owed.is_empty() {
                self.end_blank(k, now, "what the ledger holds there it shows in another cell", true);
                continue;
            }
            if self.cell_off_on {
                owed.retain(|(cls, subj)| cls == "enable" || !disabled(*subj));
                if owed.is_empty() {
                    // (kept, its time from now: the server may enable it, and then it is owed)
                    self.end_blank(k, now, "the server has what it holds there disabled, and it shows nothing", true);
                    self.blank.insert(k, Blank { since: now, said: false, looked: now });
                    continue;
                }
            }
            let Some(b) = self.blank.get_mut(&k).filter(|b| !b.said) else { continue };
            b.said = true;
            self.stats.blank_cells += 1;
            let some = owed.iter().take(3).map(|(c, s)| format!("{c} {s:08X}")).collect::<Vec<_>>().join(", ");
            self.log.push(format!("{now:.3} DESYNC #{} cell {:08X}: shows none of the {} facts the server holds there ({some}) since {:.3}: attached there, and never compared", k.0, k.1, owed.len(), b.since));
        }
    }

    /// The end of a cell's silence: with a word only where one was said.
    fn end_blank(&mut self, k: (u16, u32), now: f64, why: &str, compared: bool) {
        if compared {
            if let Some(t) = self.blank_lost.remove(&k) {
                self.log.push(format!("{now:.3} RESOLVED #{} cell {:08X} after {:.2} s unresolved ({why})", k.0, k.1, now - t));
            }
        }
        if let Some(b) = self.blank.remove(&k).filter(|b| b.said) {
            let kind = if compared { "SYNCED" } else { "UNRESOLVED" };
            if !compared && self.blank_lost.len() < CAP {
                self.blank_lost.insert(k, now);
            }
            self.log.push(format!("{now:.3} {kind} #{} cell {:08X} after {:.2} s ({why})", k.0, k.1, now - b.since));
        }
    }

    /// Why a game shows a subject differently from the ledger (the rules in the module comment), from every game's latest answer.
    #[allow(clippy::too_many_arguments)]
    fn diagnose(&self, key: &(String, u32), cell: u32, from: u16, server: Option<i32>, mirror: Option<i32>, ack: u64, sseq: u64, now: f64) -> String {
        let words: Vec<(u16, i32)> = self.seen.get(key).map_or(Vec::new(), |m| m.iter().filter(|(_, w)| now - w.2 < FRESH).map(|(&g, w)| (g, w.0)).collect());
        let wrong: Vec<(u16, i32)> = words.iter().copied().filter(|w| Some(w.1) != server).collect();
        // (a game whose digest of the cell matches the ledger now shows it right too, without being asked)
        let matching = self.games.iter().filter(|(&g, s)| g != from && !words.iter().any(|w| w.0 == g) && s.cells.get(&cell).is_some_and(|c| c.2.is_some_and(|m| now - m < FRESH && m >= c.1))).count();
        let right = words.len() - wrong.len() + matching;
        let told = mirror == server || (sseq != 0 && ack >= sseq);
        // (r1023) a character a quest created with no body: the game's own engine has nobody in the alias, nothing was mis-applied
        if words.iter().any(|w| w.0 == from && w.1 == NOBODY) {
            let none = words.iter().filter(|w| w.1 == NOBODY).count();
            return if none >= 2 && right == 0 && none == words.len() { "no game has a body for it".to_string() } else { format!("#{from} has no body for it ({right} right)") };
        }
        let one = |g: u16| {
            if told {
                format!("#{g}'s puppet: it was told the server's value and does not show it (an apply bug)")
            } else {
                format!("delivery to #{g}: its mirror does not have the server's value (acked {ack} of {sseq})")
            }
        };
        // (r679) not when this game has not been told yet: the others' answers may predate the change (56c8fc16-1: `acked 324 of 325`,
        // read as "a missing rule", sent the search after a server rule for a 0.26 s crossing)
        if told && wrong.len() >= 2 && right == 0 && wrong.iter().all(|w| w.1 == wrong[0].1) {
            return format!("every game shows {}, the server's ledger {}: the server's model is wrong (a missing rule)", wrong[0].1, server.map_or("none".into(), |s| s.to_string()));
        }
        if wrong.len() >= 2 && wrong.iter().any(|w| w.1 != wrong[0].1) {
            return "the games disagree with each other and with the server: delivery".to_string();
        }
        if wrong.len() >= 2 {
            let ids: Vec<String> = wrong.iter().map(|w| format!("#{}", w.0)).collect();
            return format!("{} odd ({} right): {}", ids.join(","), right, if told { "an apply bug" } else { "delivery" });
        }
        if right > 0 {
            return format!("one game odd: {}", one(from));
        }
        format!("alone (no other game's answer yet): {}", one(from))
    }

    /// A game left: what was wrong there ends, nothing more is owed.
    /// A game in the session whose digests stopped (hung, crashed, stuck loading): its screen is unknown, so it is not "in step". Logged once
    /// per silence (`SILENT`, then `HEARD ... after <s> s silent`) and counted in the summary; the gym fails a scene on a silence (lock-on-load,
    /// batch-1107-2150: Freya's game crashed entering the cell, and the detector reported every game in step).
    fn silences(&mut self, now: f64) {
        for (&id, g) in self.games.iter_mut() {
            if g.silent_since.is_none() && g.last_dig > 0.0 && now - g.last_dig > SILENT {
                g.silent_since = Some(g.last_dig);
                self.stats.silences += 1;
                self.log.push(format!("{now:.3} SILENT #{id}: no digest for {:.1} s (what it shows is unknown, not in step)", now - g.last_dig));
            }
        }
    }

    pub fn forget(&mut self, id: u16, now: f64) {
        if self.unresolved_on {
            self.end_unresolved(id, None, now, "the game left");
        } else {
            self.end_wrong(id, None, now, "left");
        }
        for k in self.blank.keys().copied().filter(|k| k.0 == id).collect::<Vec<_>>() {
            self.end_blank(k, now, "the game left, never compared", false);
        }
        self.shown_in.retain(|k, _| k.0 != id);
        self.games.remove(&id);
        self.outside.remove(&id);
        self.in_world.remove(&id);
        self.screens.remove(&id);
        self.follow.retain(|k, _| k.0 != id);
        self.pending.retain(|k, _| k.0 != id);
        self.explained.retain(|k, _| k.0 != id);
        self.right_at.retain(|k, _| k.0 != id);
        self.cell_right_at.retain(|k, _| k.0 != id);
        self.asked.retain(|k, _| k.0 != id);
        self.steady.retain(|k, _| k.0 != id);
        self.left.retain(|k, _| k.0 != id);
        self.queue.retain(|k| k.0 != id);
    }

    /// Each game's ack, for the summary: (game, highest fact applied).
    pub fn acks(&self) -> Vec<(u16, u64)> {
        self.last_ack.iter().map(|(&g, &a)| (g, a)).collect()
    }

    pub fn summary(&self, seq: u64) -> String {
        let s = &self.stats;
        let acks: Vec<String> = self.acks().iter().map(|(g, a)| format!("#{g} {a}")).collect();
        format!(
            "desync: {} digs, {} cells compared ({} matched, {} differed, {} of them explained); {} asks, {} answers; {} subjects shown late (>= {LOG_MIN} s), {} on time; {} desyncs, {} synced, {} still wrong; longest wrong {:.2} s; acks (server at {seq}): {}; most behind {:.1} s; {} silences (longest {:.1} s), silent now: {}",
            s.digs,
            s.compared,
            s.matched,
            s.mismatched,
            s.explained,
            s.asks,
            s.replies,
            s.shown_late,
            s.shown_fast,
            s.desyncs,
            s.synced,
            self.wrong.len(),
            s.max_wrong,
            if acks.is_empty() { "none".to_string() } else { acks.join(", ") },
            s.max_behind,
            s.silences,
            s.max_silent,
            {
                let v: Vec<String> = self.games.iter().filter(|g| g.1.silent_since.is_some()).map(|g| format!("#{}", g.0)).collect();
                if v.is_empty() { "none".to_string() } else { v.join(", ") }
            }
        ) + &if self.unresolved_on {
            format!("; ended without agreement: {} ({} resolved later, {} still unresolved); {} owed changes never seen shown; {} synced by the server's value changing; {} differences explained in part", s.unresolved, s.resolved, self.unresolved.len(), s.unshown, s.yielded, s.part_explained)
        } else {
            String::new()
        } + &if self.cell_silent_on { format!("; {} cells attached and never compared", s.blank_cells) } else { String::new() }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::statepipe::{fnv1a, Ctx, Pipe, FNV_OFFSET};

    const CELL: u32 = 0x133C6;
    const MASK: u32 = 0xF; // door, lock, death, enable

    fn chg(cls: &str, subj: u32, v: i32, cause: char, oseq: u32) -> String {
        format!("{cls} {subj:08X} {v} {cause} 0001A66B 0000003C {CELL:08X} {oseq}")
    }
    fn hash(lines: &[(&str, u32, i32)]) -> (u32, u64) {
        let mut v: Vec<_> = lines.to_vec();
        v.sort_by(|a, b| (a.0, a.1).cmp(&(b.0, b.1)));
        (v.len() as u32, v.iter().fold(FNV_OFFSET, |h, l| fnv1a(h, crate::statepipe::digest_line(l.0, l.1, l.2).as_bytes())))
    }
    fn dig(p: &Pipe, ack: u64, shows: &[(&str, u32, i32)]) -> String {
        let (n, h) = hash(shows);
        format!("{:08X} {ack} {MASK:X} {CELL:08X}:{n}:{h:016X}", p.epoch)
    }
    fn lines(t: &mut Tracker, pat: &str) -> Vec<String> {
        t.log.iter().filter(|l| l.contains(pat)).cloned().collect()
    }

    #[test]
    fn parses_the_wire() {
        let d = parse_dig("00000007 42 F 000133C6:2:D6EE61C6F74F8AE1 0 junk").unwrap();
        assert_eq!(d, Dig { epoch: 7, ack: 42, mask: 0xF, cells: vec![(0x133C6, 2, 0xD6EE61C6F74F8AE1)] });
        let (c, e) = parse_dv("000133C6 door:000E3A79=1/1 death:000F8245=-/1 enable:000000E1=0/?").unwrap();
        assert_eq!(c, 0x133C6);
        assert_eq!(e[0], ("door".to_string(), 0xE3A79, Some(1), Some(1)));
        assert_eq!(e[1].2, None);
        assert_eq!(e[2].3, None);
        assert!(parse_dig("7").is_none());
    }

    #[test]
    fn a_game_that_shows_the_ledger_costs_one_compare_and_its_catch_up_is_measured() {
        let mut p = Pipe::open(None, 7);
        let mut t = Tracker::default();
        t.on_dig(2, &dig(&p, 0, &[]), 1.0, &mut p);
        assert_eq!((t.stats.matched, t.stats.asks), (1, 0));
        p.on_change(1, &chg("door", 0xD0, 1, 'p', 1), 2.0, Ctx::default());
        for (cls, s, c, at) in p.take_changes() {
            t.on_change(&cls, s, c, at, 2.0, &p);
        }
        // its next digest still shows it shut: owed, asked at once
        t.on_dig(2, &dig(&p, 1, &[("door", 0xD0, 0)]), 2.2, &mut p);
        assert_eq!(t.drain_asks(2.2, &p), vec![(2, format!("{CELL:08X} door:000000D0"))]);
        // its digest matches 0.9 s after the server ordered it: SHOWN after 0.90 s
        t.on_dig(2, &dig(&p, 1, &[("door", 0xD0, 1)]), 2.9, &mut p);
        assert_eq!(lines(&mut t, "SHOWN"), vec!["2.900 SHOWN #2 door 000000D0 after 0.90 s"]);
        assert!((t.stats.max_wrong - 0.9).abs() < 1e-9);
        // a game whose cell is not attached owes nothing
        assert!(t.summary(p.seq()).contains("#2 1"));
    }

    #[test]
    fn a_desync_is_found_diagnosed_and_timed_until_it_syncs() {
        let mut p = Pipe::open(None, 7);
        let mut t = Tracker::default();
        for g in [1, 2, 3] {
            t.on_dig(g, &dig(&p, 0, &[]), 1.0, &mut p);
        }
        p.on_change(1, &chg("door", 0xD0, 1, 'p', 1), 2.0, Ctx::default());
        for (cls, s, c, at) in p.take_changes() {
            t.on_change(&cls, s, c, at, 2.0, &p);
        }
        t.on_dig(1, &dig(&p, 1, &[("door", 0xD0, 1)]), 2.1, &mut p);
        t.on_dig(3, &dig(&p, 1, &[("door", 0xD0, 1)]), 2.2, &mut p);
        // #2 was told (acked 1) but its engine still shows it shut: one game odd, its puppet
        t.on_dig(2, &dig(&p, 1, &[("door", 0xD0, 0)]), 2.3, &mut p);
        let asks = t.drain_asks(2.3, &p);
        assert_eq!(asks.len(), 1);
        t.on_dv(1, &format!("{CELL:08X} door:000000D0=1/1"), 2.35, &mut p); // (another game's word, for the diagnosis)
        t.on_dv(2, &format!("{CELL:08X} door:000000D0=0/1"), 2.4, &mut p);
        let d = lines(&mut t, "DESYNC");
        assert_eq!(d.len(), 1);
        assert!(d[0].starts_with("2.400 DESYNC #2 door 000000D0: shows 0, server 1 (its mirror 1, acked 1 of 1) since 2.000: one game odd: #2's puppet"), "{}", d[0]);
        // the explained cache does not hide it: still mismatched, asked again (bounded: once a second)
        t.on_dig(2, &dig(&p, 1, &[("door", 0xD0, 0)]), 2.6, &mut p);
        assert!(t.drain_asks(2.6, &p).len() <= 1);
        // it shows it at last: SYNCED after 3.0 s (from when it was owed)
        t.on_dig(2, &dig(&p, 1, &[("door", 0xD0, 1)]), 5.0, &mut p);
        assert_eq!(lines(&mut t, "SYNCED"), vec!["5.000 SYNCED #2 door 000000D0 after 3.00 s (its digest matches)"]);
        assert_eq!(t.stats.synced, 1);
    }

    #[test]
    fn diagnosis_every_game_agrees_against_the_server_or_delivery() {
        let mut p = Pipe::open(None, 7);
        p.world_strict = false; // (r508: the pre-strict rules for causer-less world reports, SK_WORLD_STRICT=0)
        let mut t = Tracker::default();
        p.on_change(1, &chg("enable", 0xE1, 0, 's', 1), 1.0, Ctx::default());
        for g in [1, 2, 3] {
            t.on_dig(g, &dig(&p, 1, &[("enable", 0xE1, 1)]), 2.0, &mut p);
        }
        // every game shows it enabled, the ledger has it disabled: the server's model is wrong
        t.on_dv(1, &format!("{CELL:08X} enable:000000E1=1/0"), 2.1, &mut p);
        t.on_dv(2, &format!("{CELL:08X} enable:000000E1=1/0"), 2.1, &mut p);
        t.on_dv(3, &format!("{CELL:08X} enable:000000E1=1/0"), 2.1, &mut p);
        let d = lines(&mut t, "DESYNC");
        assert!(d[2].contains("every game shows 1, the server's ledger 0: the server's model is wrong"), "{}", d[2]);
        // a game whose mirror lacks the fact and which has not acked it: delivery
        let mut t = Tracker::default();
        t.on_dig(2, &dig(&p, 0, &[]), 2.0, &mut p);
        t.on_dv(2, &format!("{CELL:08X} enable:000000E1=1/?"), 2.1, &mut p);
        assert!(lines(&mut t, "DESYNC")[0].contains("delivery to #2"), "{:?}", t.log);
    }

    #[test]
    fn a_subject_not_loaded_there_is_explained_not_a_desync_and_asks_are_bounded() {
        let mut p = Pipe::open(None, 7);
        let mut t = Tracker::default();
        p.on_change(1, &chg("death", 0xA1, 1, 'p', 1), 1.0, Ctx::default());
        t.on_dig(2, &dig(&p, 1, &[]), 2.0, &mut p); // (the body is not loaded in #2's game)
        assert_eq!(t.drain_asks(2.0, &p).len(), 1);
        t.on_dv(2, &format!("{CELL:08X} death:000000A1=-/1"), 2.1, &mut p);
        assert_eq!(t.stats.desyncs, 0);
        t.on_dig(2, &dig(&p, 1, &[]), 3.5, &mut p);
        assert!(t.drain_asks(3.5, &p).is_empty(), "explained: the same difference is not asked about again");
        assert_eq!(t.stats.explained, 1);
        // a Realm's crowd: hundreds of games differ at once; asks go out ASKS_PER_TICK a tick
        for g in 10..400u16 {
            t.on_dig(g, &dig(&p, 1, &[("door", 0xBAD, 1)]), 4.0, &mut p);
        }
        assert_eq!(t.drain_asks(4.0, &p).len(), ASKS_PER_TICK);
        t.forget(10, 5.0);
        assert!(t.games.get(&10).is_none());
    }

    #[test]
    fn a_game_far_behind_on_acks_is_logged() {
        let mut p = Pipe::open(None, 7);
        let mut t = Tracker::default();
        p.on_change(1, &chg("door", 0xD0, 1, 'p', 1), 1.0, Ctx::default());
        p.on_change(1, &chg("door", 0xD1, 1, 'p', 2), 1.5, Ctx::default());
        t.on_dig(3, &dig(&p, 0, &[]), 10.0, &mut p);
        assert_eq!(lines(&mut t, "BEHIND"), vec!["10.000 BEHIND #3: acked 0, the server is at 2 (9.0 s behind)"]);
        t.on_dig(3, &format!("{:08X} 2 F", p.epoch), 11.0, &mut p);
        assert_eq!(lines(&mut t, "BEHIND").len(), 1);
        t.on_dig(3, &format!("{:08X} 0 F", 99), 12.0, &mut p);
        assert_eq!(t.stats.stale_epoch, 1);
    }

    #[test]
    fn a_game_that_goes_silent_is_not_in_step() {
        // lock-on-load, batch-1107-2150: a game crashed entering the cell; its digests stopped, and nothing said so
        let mut p = Pipe::open(None, 7);
        let mut t = Tracker::default();
        t.on_dig(2, &dig(&p, 0, &[]), 1.0, &mut p);
        t.on_dig(3, &dig(&p, 0, &[]), 1.0, &mut p);
        t.on_dig(2, &dig(&p, 0, &[]), 15.0, &mut p);
        t.drain_asks(15.0, &p);
        assert!(lines(&mut t, "SILENT").is_empty()); // (14 s: a long load, not yet)
        t.on_dig(2, &dig(&p, 0, &[]), 17.0, &mut p);
        t.drain_asks(17.0, &p);
        t.drain_asks(18.0, &p);
        assert_eq!(lines(&mut t, "SILENT #3").len(), 1); // once per silence; #2 is heard
        assert!(lines(&mut t, "SILENT #2").is_empty());
        assert!(t.summary(0).contains("1 silences") && t.summary(0).contains("silent now: #3"));
        t.on_dig(3, &dig(&p, 0, &[]), 40.0, &mut p);
        assert_eq!(lines(&mut t, "HEARD #3 after 39.00 s silent").len(), 1);
        assert!(t.summary(0).contains("silent now: none") && t.stats.max_silent == 39.0);
    }

    /// (r679) batch-1212-0857 56c8fc16-1, Ustengrav's stone light 000717CD: `DESYNC #3 ... (its mirror 1, acked 324 of 325) since 63.870`,
    /// then `SYNCED #3 ... after 111.00 s`, and later episodes `after 140.00 s`, `143.96 s`, `152.65 s`, every one "since 63.870". Bjorn's
    /// game applied every one of the light's facts within 50 ms; 63.870 was only the last time its digest of the whole cell had matched
    /// (another subject there differed for the rest of the scene: an explained difference). A wrong stretch starts when the game was last
    /// known to show the subject right: its digest matched or was explained, its answer about the subject was right, and, for a fact the game
    /// has not acked yet (an answer that crossed the server's change, the tracker not yet told), when the server changed it.
    #[test]
    fn r679_a_wrong_stretch_starts_when_the_game_was_last_known_right_not_at_the_cells_last_full_match() {
        const L: u32 = 0xE1;
        let mut p = Pipe::open(None, 7);
        p.world_strict = false; // (the server's own changes, as in the diagnosis test)
        let mut t = Tracker::default();
        let flush = |p: &mut Pipe, t: &mut Tracker, now: f64| {
            for (cls, s, c, at) in p.take_changes() {
                t.on_change(&cls, s, c, at, now, p);
            }
        };
        p.on_change(1, &chg("enable", L, 0, 's', 1), 1.0, Ctx::default());
        flush(&mut p, &mut t, 1.0);
        // #3's digest matches once (2.0); from then on it also shows a subject of its own the ledger has no fact for (explained)
        t.on_dig(3, &dig(&p, 1, &[("enable", L, 0)]), 2.0, &mut p);
        let shows = |v: i32| [("enable", L, v), ("door", 0xD9, 1)];
        t.on_dig(3, &dig(&p, 1, &shows(0)), 3.0, &mut p);
        t.on_dv(3, &format!("{CELL:08X} enable:000000E1=0/0 door:000000D9=1/?"), 3.1, &mut p);
        // the light on (10.0), shown at once, the answer right
        p.on_change(1, &chg("enable", L, 1, 's', 2), 10.0, Ctx::default());
        flush(&mut p, &mut t, 10.0);
        t.on_dig(3, &dig(&p, 2, &shows(1)), 10.2, &mut p);
        t.on_dv(3, &format!("{CELL:08X} enable:000000E1=1/1 door:000000D9=1/?"), 10.3, &mut p);
        // the race (20.0): the server turns it off and, before the tracker is told, #3's answer (acked 2 of 3) still shows 1
        p.on_change(1, &chg("enable", L, 0, 's', 3), 20.0, Ctx::default());
        t.on_dv(3, &format!("{CELL:08X} enable:000000E1=1/1 door:000000D9=1/?"), 20.0, &mut p);
        flush(&mut p, &mut t, 20.0);
        let d = lines(&mut t, "DESYNC #3");
        assert_eq!(d.len(), 1, "{:?}", t.log);
        assert!(d[0].contains("(its mirror 1, acked 2 of 3) since 20.000"), "owed from the server's change, not the cell's match at 2.0: {}", d[0]);
        t.on_dig(3, &dig(&p, 3, &shows(0)), 20.3, &mut p);
        t.on_dv(3, &format!("{CELL:08X} enable:000000E1=0/0 door:000000D9=1/?"), 20.3, &mut p);
        assert_eq!(lines(&mut t, "SYNCED #3"), vec!["20.300 SYNCED #3 enable 000000E1 after 0.30 s (its answer matches)"]);
        // its digest is the explained one again (29.0: it shows what it showed at 20.3); its engine then shows 1 on its own (told 0: an apply
        // fault): wrong from its last explained digest, not from 2.0
        t.on_dig(3, &dig(&p, 3, &shows(0)), 29.0, &mut p);
        t.on_dig(3, &dig(&p, 3, &shows(1)), 30.0, &mut p);
        t.on_dv(3, &format!("{CELL:08X} enable:000000E1=1/0 door:000000D9=1/?"), 30.1, &mut p);
        let d = lines(&mut t, "DESYNC #3");
        assert!(d[1].contains("(its mirror 0, acked 3 of 3) since 29.000"), "{}", d[1]);
        t.on_dv(3, &format!("{CELL:08X} enable:000000E1=0/0 door:000000D9=1/?"), 30.6, &mut p);
        assert_eq!(lines(&mut t, "SYNCED #3")[1], "30.600 SYNCED #3 enable 000000E1 after 1.60 s (its answer matches)");
        // nothing measured from the stale anchor
        assert!(t.stats.max_wrong < 2.0, "{}", t.stats.max_wrong);
    }

    /// (r832) batch-1218-0407/96c3c152, door 0010757B: the server's own sim set it shut with no cell (`... 0 a 00000000 0 0 167`): owed by no
    /// game; the DESYNC's stretch started at the game's last right answer before the change (`since 94.648` for a change near 95.3), and after
    /// it the next ask waited a second. Off: the run's numbers; SK_DESYNC_SINCE_CHANGE: from the change; SK_DESYNC_ASK_WRONG: asked again
    /// at the owed cadence, SYNCED with the digest after the engine shows it.
    #[test]
    fn r832_a_cell_less_facts_stretch_starts_at_the_change_and_is_asked_again_soon() {
        const D: u32 = 0xD0;
        let run = |since_change: bool, ask_wrong: bool| {
            let mut p = Pipe::open(None, 7);
            p.world_strict = false;
            let mut t = Tracker { since_change, ask_wrong, ..Default::default() };
            let flush = |p: &mut Pipe, t: &mut Tracker, now: f64| {
                for (cls, s, c, at) in p.take_changes() {
                    t.on_change(&cls, s, c, at, now, p);
                }
            };
            p.on_change(1, &format!("door {D:08X} 1 s 00000000 0 0 1"), 1.0, Ctx::default());
            flush(&mut p, &mut t, 1.0);
            // #2 shows it open, its answer right (94.648)
            t.on_dig(2, &dig(&p, 1, &[("door", D, 1)]), 94.6, &mut p);
            t.drain_asks(94.6, &p);
            t.on_dv(2, &format!("{CELL:08X} door:{D:08X}=1/1"), 94.648, &mut p);
            // the server's sim shuts it (95.3, no cell: owed by nobody); #2 acks, its engine still shows it open (another subject too)
            p.on_change(1, &format!("door {D:08X} 0 s 00000000 0 0 2"), 95.3, Ctx::default());
            flush(&mut p, &mut t, 95.3);
            t.on_dig(2, &dig(&p, 2, &[("door", D, 1), ("enable", 0xE1, 1)]), 95.7, &mut p);
            let first = t.drain_asks(95.7, &p).len();
            t.on_dv(2, &format!("{CELL:08X} door:{D:08X}=1/0 enable:000000E1=1/?"), 95.778, &mut p);
            // its engine shows it shut (96.4): its digest changes
            t.on_dig(2, &dig(&p, 2, &[("door", D, 0), ("enable", 0xE1, 1)]), 96.4, &mut p);
            let again = t.drain_asks(96.4, &p).len();
            if again > 0 {
                t.on_dv(2, &format!("{CELL:08X} door:{D:08X}=0/0 enable:000000E1=1/?"), 96.45, &mut p);
            } else {
                t.on_dv(2, &format!("{CELL:08X} door:{D:08X}=0/0 enable:000000E1=1/?"), 97.556, &mut p);
            }
            (first, again, lines(&mut t, "DESYNC #2"), lines(&mut t, "SYNCED #2"))
        };
        let (first, again, d, s) = run(false, false);
        assert_eq!(first, 1);
        assert!(d.len() == 1 && d[0].contains("since 94.648"), "off: the run's stretch from before the change: {d:?}");
        assert_eq!(again, 0, "off: asked 0.7 s before: not again");
        assert_eq!(s, vec!["97.556 SYNCED #2 door 000000D0 after 2.91 s (its answer matches)"]);
        let (_, again, d, s) = run(true, false);
        assert!(d[0].contains("since 95.300"), "SK_DESYNC_SINCE_CHANGE: from the server's change: {d:?}");
        assert_eq!(again, 0);
        assert_eq!(s, vec!["97.556 SYNCED #2 door 000000D0 after 2.26 s (its answer matches)"]);
        let (_, again, d, _) = run(false, true);
        assert!(d[0].contains("since 94.648"));
        assert_eq!(again, 1, "SK_DESYNC_ASK_WRONG: an open wrong is asked at the owed cadence");
        let (_, _, _, s) = run(true, true);
        assert_eq!(s, vec!["96.450 SYNCED #2 door 000000D0 after 1.15 s (its answer matches)"]);
    }

    /// (r843) batch-1218-1913/34e66556, door 0010757B set at 98.148 and owed: the game's digest that says it moved comes inside the 0.25 s after
    /// the last ask. Off: dropped, asked at the game's next digest 1.5 s on (the run's 1.94 s); SK_DESYNC_ASK_DUE: asked when the time is up.
    /// A door that really stays wrong is measured the same either way.
    #[test]
    fn r843_a_digest_inside_the_ask_cadence_is_asked_when_due_not_dropped() {
        const D: u32 = 0xD0;
        let run = |ask_due: bool, moves: bool| {
            let mut p = Pipe::open(None, 7);
            p.world_strict = false;
            let mut t = Tracker { ask_due, ..Default::default() };
            // (0xE1: an engine state the ledger has not, so the cell's digest never matches and only an answer can settle the door)
            let show = |p: &Pipe, ack: u64, v: i32| dig(p, ack, &[("door", D, v), ("enable", 0xE1, 1)]);
            let says = |v: i32| format!("{CELL:08X} door:{D:08X}={v}/1 enable:000000E1=1/?");
            p.on_change(1, &format!("door {D:08X} 0 s 00000000 0 {CELL:08X} 1"), 1.0, Ctx::default());
            p.take_changes();
            t.on_dig(2, &show(&p, 1, 0), 96.0, &mut p);
            p.on_change(1, &format!("door {D:08X} 1 s 00000000 0 {CELL:08X} 2"), 98.148, Ctx::default());
            for (cls, s, c, at) in p.take_changes() {
                t.on_change(&cls, s, c, at, 98.148, &p);
            }
            t.drain_asks(96.0, &p);
            t.on_dig(2, &show(&p, 2, 0), 98.19, &mut p);
            assert_eq!(t.drain_asks(98.19, &p).len(), 1);
            t.on_dv(2, &says(0), 98.241, &mut p); // (acked, still in the queue of the story's commands there)
            let mut waiting: Option<f64> = None;
            let mut now = 98.26;
            while now < 101.0 {
                let v = i32::from(moves);
                if (now - 98.42_f64).abs() < 0.005 || (now - 99.92_f64).abs() < 0.005 {
                    t.on_dig(2, &show(&p, 2, v), now, &mut p); // (0.23 s after the ask: what it shows changed; then its 1.5 s cadence)
                }
                if !t.drain_asks(now, &p).is_empty() {
                    waiting = Some(now + 0.05);
                }
                if waiting.is_some_and(|w| now >= w) {
                    waiting = None;
                    t.on_dv(2, &says(v), now, &mut p);
                }
                now += 0.02;
            }
            lines(&mut t, "SYNCED #2").iter().filter_map(|l| l.split("after ").nth(1)?.split(' ').next()?.parse::<f64>().ok()).collect::<Vec<_>>()
        };
        let off = run(false, true);
        assert!(off.len() == 1 && off[0] > 1.7, "off: the run's late measure: {off:?}");
        let on = run(true, true);
        assert!(on.len() == 1 && on[0] < 0.5, "on: asked when due: {on:?}");
        assert!(run(false, false).is_empty() && run(true, false).is_empty(), "a door that stays wrong stays wrong, switch or not");
    }

    /// (r1119, SK_SEED_TOLD) Build 475e, section 00-mq101-368-380, with the run's numbers: #1's engine ends the swing the server itself asked
    /// for at the load and tells it (cause s) at 18.55; refused, the placed state made a fact. #2 shows the door shut all along. It digests
    /// by the client's own rule (StatePipe.cpp `Dig`: every 1.5 s, or 0.25 s after the last when its ack or what it shows changed), so
    /// untold it says nothing until its next periodic digest. A door #2 really shows open is wrong, told or not: the judge is as it was.
    #[test]
    fn r1119_a_fact_made_by_a_refusal_is_told_to_the_game_that_owes_it() {
        const D: u32 = 0x91583;
        let run = |told: bool, shows: i32| {
            let mut p = Pipe::open(None, 7);
            p.seed_told = told;
            let mut t = Tracker::default();
            let (mut holds, mut ack, mut dug, mut dug_ack) = (false, 0, 18.54, 0);
            // (0xE1: an engine state the ledger has not, so the cell never matches and only an answer can settle the door, as in the run)
            let show = |p: &Pipe, ack: u64, holds: bool| if holds { dig(p, ack, &[("door", D, shows), ("enable", 0xE1, 1)]) } else { dig(p, ack, &[("enable", 0xE1, 1)]) };
            t.on_dig(2, &show(&p, 0, false), dug, &mut p);
            assert_eq!(t.drain_asks(dug, &p).len(), 1);
            t.on_dv(2, &format!("{CELL:08X} enable:000000E1=1/?"), 18.545, &mut p); // (nothing open when the claim comes)
            let (outs, _) = p.on_change(1, &format!("door {D:08X} 0 s 00000000 0 {CELL:08X} 1"), 18.55, Ctx { placed: Some(0), ..Ctx::default() });
            for (cls, s, c, at) in p.take_changes() {
                t.on_change(&cls, s, c, at, 18.55, &p);
            }
            let heard = outs.iter().any(|o| o.name == "set" && o.to.is_none_or(|to| to == 2));
            let mut answer: Option<f64> = None;
            for i in 1..150 {
                let now = 18.55 + 0.02 * f64::from(i);
                if heard && i == 2 {
                    (holds, ack) = (true, p.seq());
                }
                if now - dug >= 1.5 || (now - dug >= 0.25 && ack != dug_ack) {
                    (dug, dug_ack) = (now, ack);
                    t.on_dig(2, &show(&p, ack, holds), now, &mut p);
                }
                if !t.drain_asks(now, &p).is_empty() {
                    answer = Some(now + 0.02);
                }
                if answer.is_some_and(|a| now >= a) {
                    answer = None;
                    let m = if holds { "0" } else { "?" };
                    t.on_dv(2, &format!("{CELL:08X} door:{D:08X}={shows}/{m} enable:000000E1=1/?"), now, &mut p);
                }
            }
            let wrong = lines(&mut t, "DESYNC #2 door").len();
            (t.stats.max_wrong, t.stats.shown_late + t.stats.shown_fast, wrong)
        };
        let (off, n, wrong) = run(false, 0);
        assert!((1.45..1.6).contains(&off) && (n, wrong) == (1, 0), "off: found right only at its periodic digest: {off} {n} {wrong}");
        let (on, n, wrong) = run(true, 0);
        assert!(on < 0.4 && (n, wrong) == (1, 0), "on: told, it acks and digests at once: {on} {n} {wrong}");
        for told in [false, true] {
            let (_, n, wrong) = run(told, 1);
            assert_eq!((n, wrong), (0, 1), "a door it shows open is wrong, told {told}");
        }
    }

    /// (r836) The root of r832's blind measure, with the run's numbers (batch-1218-0407/96c3c152): the story's SetOpen(false) on Helgen's
    /// tower door 0010757B at 95.3 (`state: set (the server's sim) door 0010757B 0 a 00000000 0 0 167`: its `00000000` is the causer, the
    /// cell is not on the wire), each game's engine showing it 1.07 s later. The games file the door under its grid square's cell 0000984A
    /// (`near #2 cell 0000984A`); the server filed its fact under the plugin's persistent cell 00000D74, which no game lists. Off: owed by
    /// nobody, the stretch starts at the cell's last match before the change (94.648 in the run), the cell's digest never matches the
    /// ledger again, and SYNCED waits for an answer. On (SK_FACT_GRID_CELL): owed by every game in 0000984A from the change, SHOWN and
    /// SYNCED with the first digest that shows it, re-sent on approach to that cell; the replay tells it once either way.
    #[test]
    fn r836_the_servers_fact_on_a_persistent_reference_is_owed_and_digested_in_the_games_cell() {
        use crate::story::r836 as h;
        const E: u32 = 0xE1; // (another fact the games and the ledger hold in 0000984A)
        let run = |on: bool| {
            let st = h::helgen_story(on);
            let mut p = Pipe::open(None, 7);
            p.world_strict = false;
            let mut t = Tracker::default();
            let dig = |p: &Pipe, ack: u64, shows: &[(&str, u32, i32)]| {
                let (n, x) = hash(shows);
                format!("{:08X} {ack} {MASK:X} {:08X}:{n}:{x:016X}", p.epoch, h::HELGEN)
            };
            p.on_change(1, &format!("enable {E:08X} 1 s 0001A66B 0000003C {:08X} 1", h::HELGEN), 1.0, Ctx::default());
            p.take_changes();
            for (g, at) in [(1u16, 94.648), (2, 94.759), (3, 94.796)] {
                t.on_dig(g, &dig(&p, 1, &[("enable", E, 1)]), at, &mut p);
            }
            let call = crate::story::Call { native: "ObjectReference.SetOpen".into(), target: h::DOOR, alias: -1, args: vec![crate::net::CmdArg::Bool(false)], route: crate::story::Route::Everyone, root: Default::default() };
            let (outs, told) = crate::storyfacts::ledger(&mut p, &st, &[call], 95.3);
            assert_eq!((outs.len(), told.len()), (1, 1), "{told:?}");
            for (cls, s, c, at) in p.take_changes() {
                t.on_change(&cls, s, c, at, 95.3, &p);
            }
            // each game acked it (its mirror has 0), its engine still shows 1
            for g in [1u16, 2, 3] {
                t.on_dig(g, &dig(&p, 2, &[("enable", E, 1), ("door", h::DOOR, 1)]), 95.7, &mut p);
            }
            for (g, _) in t.drain_asks(95.7, &p) {
                t.on_dv(g, &format!("{:08X} door:{:08X}=1/0 enable:{E:08X}=1/1", h::HELGEN, h::DOOR), 95.778, &mut p);
            }
            // its engine shows it shut (95.3 + 1.07)
            let matched = t.stats.matched;
            for g in [1u16, 2, 3] {
                t.on_dig(g, &dig(&p, 2, &[("enable", E, 1), ("door", h::DOOR, 0)]), 96.37, &mut p);
            }
            let digest_matched = t.stats.matched - matched;
            // the next digests (a second after the last ask): off, still no match, asked again
            for g in [1u16, 2, 3] {
                t.on_dig(g, &dig(&p, 2, &[("enable", E, 1), ("door", h::DOOR, 0)]), 96.8, &mut p);
            }
            for (g, _) in t.drain_asks(96.8, &p) {
                t.on_dv(g, &format!("{:08X} door:{:08X}=0/0 enable:{E:08X}=1/1", h::HELGEN, h::DOOR), 97.556, &mut p);
            }
            let near = p.on_near(2, &format!("{:08X} 0000003C", h::HELGEN), 100.0);
            let replayed = p.replay().iter().filter(|o| o.payload.starts_with(&format!("door {:08X} ", h::DOOR))).count();
            (told[0].clone(), lines(&mut t, "DESYNC"), lines(&mut t, "SYNCED"), lines(&mut t, "SHOWN"), digest_matched, near, replayed)
        };
        let (told, d, s, shown, digest_matched, near, replayed) = run(false);
        assert!(!told.contains("filed under"), "{told}");
        assert_eq!(d.len(), 3);
        assert!(d[0].contains("since 94.648") && d[1].contains("since 94.759") && d[2].contains("since 94.796"), "off: from the cell's last match, before the change: {d:?}");
        assert_eq!(s.len(), 3);
        assert!(s.iter().all(|l| l.starts_with("97.556 SYNCED") && l.ends_with("(its answer matches)")), "off: only an answer ends it: {s:?}");
        assert!(shown.is_empty() && digest_matched == 0, "off: the games' digests of 0000984A never match the ledger's again");
        assert_eq!(near, "near #2 cell 0000984A: 1 facts to tell it again", "off: the door is not re-sent on approach");
        assert_eq!(replayed, 1);
        let (told, d, s, shown, digest_matched, near, replayed) = run(true);
        assert!(told.ends_with("every game told; filed under its grid square's cell 0000984A)"), "{told}");
        assert_eq!(d.len(), 3);
        assert!(d.iter().all(|l| l.contains("since 95.300")), "on: owed from the server's change: {d:?}");
        assert_eq!(s, vec!["96.370 SYNCED #1 door 0010757B after 1.07 s (its digest matches)", "96.370 SYNCED #2 door 0010757B after 1.07 s (its digest matches)", "96.370 SYNCED #3 door 0010757B after 1.07 s (its digest matches)"]);
        assert_eq!(shown, vec!["96.370 SHOWN #1 door 0010757B after 1.07 s", "96.370 SHOWN #2 door 0010757B after 1.07 s", "96.370 SHOWN #3 door 0010757B after 1.07 s"]);
        assert_eq!(digest_matched, 3);
        assert_eq!(near, "near #2 cell 0000984A: 2 facts to tell it again");
        assert_eq!(replayed, 1, "a late joiner is told it once either way");
    }

    /// (r836) A ledger written before the switch keeps the door under the persistent cell: at the start it is moved to the games' cell,
    /// nothing told, once (a second pass moves nothing); an ordinary cell's fact and an actor's stay.
    #[test]
    fn r836_a_restored_fact_moves_to_the_games_cell_once_and_nothing_is_told() {
        use crate::story::r836 as h;
        let st = h::helgen_story(true);
        let mut p = Pipe::open(None, 7);
        p.set_authority("door", h::DOOR, 0, 1.0, h::PERSISTENT, h::TAMRIEL);
        p.set_authority("death", h::GUARD, 1, 1.0, h::PERSISTENT, h::TAMRIEL);
        p.set_authority("enable", h::STRAY, 0, 1.0, h::HELGEN, h::TAMRIEL);
        p.take_changes();
        let before = (p.seq(), p.replay().len(), p.cell_digest(h::HELGEN, MASK));
        let fc = st.fact_cells();
        let mut cell_of = |_: &str, subject: u32, cell: u32| if fc.persistent.contains(&cell) { Some(st.place_of(subject).0) } else { None };
        assert_eq!(p.recell(&mut cell_of), 1);
        assert_eq!(p.recell(&mut cell_of), 0, "once");
        assert!(p.take_changes().is_empty(), "nothing owed, nothing told");
        assert_eq!((p.seq(), p.replay().len()), (before.0, before.1));
        let facts: Vec<(String, u32)> = p.cell_facts(h::HELGEN, MASK).into_iter().map(|f| (f.0, f.1)).collect();
        assert_eq!(facts, vec![("door".to_string(), h::DOOR), ("enable".to_string(), h::STRAY)]);
        assert_ne!(p.cell_digest(h::HELGEN, MASK), before.2, "the cell's digest has it now");
        assert_eq!(p.cell_facts(h::PERSISTENT, MASK).len(), 1, "the actor's death stays where it was");
    }

    /// (r679) An answer that crossed the server's change (`acked 324 of 325`) is delivery in flight, not "every game shows 1: a missing rule"
    /// from the other games' answers given before the change.
    #[test]
    fn r679_an_answer_crossing_the_change_is_not_read_as_a_missing_rule() {
        const L: u32 = 0xE1;
        let mut p = Pipe::open(None, 7);
        p.world_strict = false;
        let mut t = Tracker::default();
        p.on_change(1, &chg("enable", L, 1, 's', 1), 1.0, Ctx::default());
        for (cls, s, c, at) in p.take_changes() {
            t.on_change(&cls, s, c, at, 1.0, &p);
        }
        for g in [2u16, 3] {
            t.on_dig(g, &dig(&p, 1, &[("enable", L, 1), ("door", 0xD9, 1)]), 18.0, &mut p);
            t.on_dv(g, &format!("{CELL:08X} enable:000000E1=1/1 door:000000D9=1/?"), 19.0, &mut p);
        }
        p.on_change(1, &chg("enable", L, 0, 's', 2), 20.0, Ctx::default());
        t.on_dv(3, &format!("{CELL:08X} enable:000000E1=1/1 door:000000D9=1/?"), 20.0, &mut p);
        let d = lines(&mut t, "DESYNC #3");
        assert_eq!(d.len(), 1, "{:?}", t.log);
        assert!(d[0].contains("(its mirror 1, acked 1 of 2) since 20.000") && !d[0].contains("missing rule"), "{}", d[0]);
    }

    // ---- (r1013) SYNCED only for real agreement: SK_DESYNC_UNRESOLVED ----------------------------------------------------------------

    const OTHER: u32 = 0x133C7; // (the cell next door)
    const THIRD: u32 = 0x133C8;
    const GUARD: u32 = 0xE1;

    fn dig_in(p: &Pipe, ack: u64, cells: &[(u32, &[(&str, u32, i32)])]) -> String {
        let list: Vec<String> = cells.iter().map(|(c, s)| { let (n, h) = hash(s); format!("{c:08X}:{n}:{h:016X}") }).collect();
        format!("{:08X} {ack} {MASK:X} {}", p.epoch, list.join(" "))
    }
    fn own_world() -> Pipe {
        let mut p = Pipe::open(None, 7);
        p.world_strict = false;
        p
    }
    fn tell(p: &mut Pipe, t: &mut Tracker, now: f64) {
        for (cls, s, c, at) in p.take_changes() {
            t.on_change(&cls, s, c, at, now, p);
        }
    }
    /// The guard is enabled by the ledger (filed in CELL); game 2 has it disabled.
    fn guard_off_on_2(on: bool) -> (Pipe, Tracker) {
        let mut p = own_world();
        let mut t = Tracker { unresolved_on: on, ..Default::default() };
        t.on_dig(2, &dig_in(&p, 0, &[(CELL, &[]), (OTHER, &[])]), 1.0, &mut p);
        p.on_change(1, &chg("enable", GUARD, 1, 's', 1), 2.0, Ctx::default());
        tell(&mut p, &mut t, 2.0);
        (p, t)
    }
    fn ends(t: &Tracker) -> Vec<String> {
        t.log.iter().filter(|l| ["SYNCED", "UNRESOLVED", "RESOLVED"].contains(&l.split(' ').nth(1).unwrap_or(""))).cloned().collect()
    }

    /// The lead (r1002, class P): a character disabled on one game, wrong there in the cell it walked into; then it leaves that cell. The
    /// digest of the cell it left matches the ledger again because it is not in it. Off: SYNCED. On: UNRESOLVED, and found again next door.
    #[test]
    fn r1013_disabled_on_one_game_then_it_changes_cell_is_not_synced() {
        let run = |on: bool| {
            let (mut p, mut t) = guard_off_on_2(on);
            // it stands in OTHER in game 2, disabled there
            t.on_dig(2, &dig_in(&p, 1, &[(CELL, &[]), (OTHER, &[("enable", GUARD, 0)])]), 2.5, &mut p);
            t.on_dv(2, &format!("{OTHER:08X} enable:{GUARD:08X}=0/1"), 2.6, &mut p);
            assert_eq!(lines(&mut t, " DESYNC #2").len(), 1);
            // the answer about its home cell says nothing of where it is
            t.on_dv(2, &format!("{CELL:08X} enable:{GUARD:08X}=-/1"), 2.7, &mut p);
            let after_home = ends(&t);
            // it walks on into THIRD: OTHER is empty in the game and in the ledger
            t.on_dig(2, &dig_in(&p, 1, &[(CELL, &[]), (OTHER, &[]), (THIRD, &[("enable", GUARD, 0)])]), 6.0, &mut p);
            let after_walk = ends(&t);
            t.on_dv(2, &format!("{THIRD:08X} enable:{GUARD:08X}=0/1"), 6.5, &mut p);
            (after_home, after_walk, t, p)
        };
        let (home, _, t, _) = run(false);
        assert_eq!(home.len(), 1, "off: the answer about another cell already ends it");
        assert!(home[0].contains("SYNCED #2 enable 000000E1") && home[0].ends_with("(unloaded there)"), "{home:?}");
        assert!(!t.summary(1).contains("without agreement"));
        let (home, walk, mut t, mut p) = run(true);
        assert!(home.is_empty(), "{home:?}");
        assert_eq!(walk, vec!["6.000 UNRESOLVED #2 enable 000000E1 after 5.00 s (it left the cell that was compared; it showed 0, server 1)"]);
        assert_eq!(t.stats.synced, 0);
        // next door it is wrong still: one stretch from the start (1.0: the last time that cell was seen right, r679)
        let d = lines(&mut t, " DESYNC #2");
        assert!(d.len() == 2 && d[1].contains("since 1.000"), "{d:?}");
        // the game shows it enabled at last, there: its answer proves it
        t.on_dig(2, &dig_in(&p, 1, &[(CELL, &[]), (OTHER, &[]), (THIRD, &[("enable", GUARD, 1)])]), 8.0, &mut p);
        t.on_dv(2, &format!("{THIRD:08X} enable:{GUARD:08X}=1/1"), 8.1, &mut p);
        assert_eq!(ends(&t).last().unwrap(), "8.100 SYNCED #2 enable 000000E1 after 7.10 s (its answer matches)");
        assert!(t.summary(1).contains("ended without agreement: 1 (0 resolved later, 0 still unresolved)"), "{}", t.summary(1));
    }

    /// (r1019) codex-faces/rim's 000D9609: the game shows the ledger's value, its digest explained (a neighbour not loaded there); its own box
    /// turns the marker on, it is asked and found wrong; 0.5 s later it is back, with the very digest that was explained.
    #[test]
    fn r1019_back_to_an_explained_digest_is_asked_and_synced() {
        const FAR: u32 = 0xE2; // (a fact filed in that cell, its subject not loaded there)
        let run = |on: bool| {
            let mut p = own_world();
            let mut t = Tracker { unresolved_on: true, ask_explained: on, ..Default::default() };
            p.on_change(1, &chg("enable", GUARD, 0, 's', 1), 1.0, Ctx::default());
            p.on_change(1, &chg("enable", FAR, 0, 's', 2), 1.0, Ctx::default());
            p.take_changes();
            let ask = |t: &mut Tracker, p: &mut Pipe, shown: i32, now: f64| {
                t.on_dig(1, &dig_in(p, 2, &[(CELL, &[("enable", GUARD, shown)])]), now, p);
                let asked = !t.drain_asks(now, p).is_empty();
                if asked {
                    t.on_dv(1, &format!("{CELL:08X} enable:{GUARD:08X}={shown}/0 enable:{FAR:08X}=-/0"), now + 0.05, p);
                }
                asked
            };
            assert!(ask(&mut t, &mut p, 0, 2.0), "asked, explained");
            assert!(!ask(&mut t, &mut p, 0, 3.5), "explained: not asked again");
            assert!(ask(&mut t, &mut p, 1, 5.0), "its own box fired");
            assert_eq!(lines(&mut t, " DESYNC #1").len(), 1);
            for k in 0..10 {
                ask(&mut t, &mut p, 0, 6.1 + 1.5 * k as f64); // (it is back, and says so with every digest)
            }
            let asks = t.stats.asks;
            t.on_dig(1, &dig_in(&p, 2, &[(OTHER, &[])]), 25.0, &mut p); // (it leaves)
            (ends(&t), asks)
        };
        let (off, _) = run(false);
        assert!(off.len() == 1 && off[0].starts_with("25.000 UNRESOLVED #1 enable 000000E1"), "off, the overstated stretch: {off:?}");
        let (on, asks) = run(true);
        assert!(on.len() == 1 && on[0].starts_with("6.150 SYNCED #1 enable 000000E1") && on[0].ends_with("(its answer matches)"), "{on:?}");
        assert_eq!(asks, 3, "one more ask, then the explained digest is quiet again");
    }

    /// The lead's own path, by the digest alone (no answer about the home cell): off, the matching digest of the cell it left is SYNCED.
    #[test]
    fn r1013_a_matching_digest_of_a_cell_it_left_proves_nothing() {
        let run = |on: bool| {
            let (mut p, mut t) = guard_off_on_2(on);
            t.on_dv(2, &format!("{OTHER:08X} enable:{GUARD:08X}=0/1"), 2.6, &mut p);
            t.on_dig(2, &dig_in(&p, 1, &[(CELL, &[]), (OTHER, &[])]), 6.0, &mut p);
            ends(&t)
        };
        assert_eq!(run(false), vec!["6.000 SYNCED #2 enable 000000E1 after 4.00 s (its digest matches)"]);
        assert_eq!(run(true), vec!["6.000 UNRESOLVED #2 enable 000000E1 after 4.00 s (it left the cell that was compared; it showed 0, server 1)"]);
    }

    /// A fact wrong on one game, then its cell unloads there. Off: SYNCED (unloaded there). On: UNRESOLVED; RESOLVED only when that game
    /// has it again and shows it right.
    #[test]
    fn r1013_wrong_then_unloaded_is_unresolved_until_seen_right() {
        let run = |on: bool| {
            let (mut p, mut t) = guard_off_on_2(on);
            t.on_dv(2, &format!("{CELL:08X} enable:{GUARD:08X}=0/1"), 2.6, &mut p);
            t.on_dig(2, &dig_in(&p, 1, &[(THIRD, &[])]), 5.0, &mut p);
            let first = ends(&t);
            t.on_dig(2, &dig_in(&p, 1, &[(CELL, &[("enable", GUARD, 1)])]), 60.0, &mut p);
            (first, ends(&t), t.summary(1))
        };
        let (first, all, _) = run(false);
        assert_eq!(first, vec!["5.000 SYNCED #2 enable 000000E1 after 3.00 s (unloaded there)"]);
        assert_eq!(all.len(), 1);
        let (first, all, sum) = run(true);
        assert_eq!(first, vec!["5.000 UNRESOLVED #2 enable 000000E1 after 3.00 s (its cell unloaded there; it showed 0, server 1)"]);
        assert_eq!(all[1..], ["60.000 RESOLVED #2 enable 000000E1 after 55.00 s unresolved (its digest matches)"]);
        assert!(sum.contains("0 synced, 0 still wrong") && sum.contains("ended without agreement: 1 (1 resolved later, 0 still unresolved)"), "{sum}");
    }

    /// A late joiner: its save shows the guard disabled and it has not been told yet. It leaves (or its connection is cut) still wrong: on,
    /// UNRESOLVED (off: SYNCED ... left); the next time that game shows it right, RESOLVED. One that is told and shows it is SYNCED either way.
    #[test]
    fn r1013_a_late_joiner_that_leaves_wrong_is_unresolved_and_one_that_catches_up_is_synced() {
        let run = |on: bool, catches_up: bool| {
            let mut p = own_world();
            let mut t = Tracker { unresolved_on: on, ..Default::default() };
            p.on_change(1, &chg("enable", GUARD, 1, 's', 1), 2.0, Ctx::default());
            tell(&mut p, &mut t, 2.0);
            t.on_dig(3, &dig_in(&p, 0, &[(CELL, &[])]), 30.0, &mut p);
            assert_eq!(t.drain_asks(30.0, &p).len(), 1, "a fact it was never told shows up");
            t.on_dv(3, &format!("{CELL:08X} enable:{GUARD:08X}=0/?"), 30.1, &mut p);
            assert!(lines(&mut t, " DESYNC #3")[0].contains("delivery to #3"));
            if !catches_up {
                t.forget(3, 33.0);
            }
            t.on_dig(3, &dig_in(&p, 1, &[(CELL, &[("enable", GUARD, 1)])]), 40.0, &mut p);
            ends(&t).iter().map(|l| l.split(" after ").next().unwrap().to_string() + " " + l.rsplit(" (").next().unwrap()).collect::<Vec<_>>()
        };
        assert_eq!(run(false, false), vec!["33.000 SYNCED #3 enable 000000E1 left)"]);
        assert_eq!(run(true, false), vec!["33.000 UNRESOLVED #3 enable 000000E1 the game left; it showed 0, server 1)", "40.000 RESOLVED #3 enable 000000E1 its digest matches)"]);
        for on in [false, true] {
            assert_eq!(run(on, true), vec!["40.000 SYNCED #3 enable 000000E1 its digest matches)"]);
        }
    }

    /// The ledger moves instead of the game: a dropped fact proves nothing; a new value equal to what the game showed is agreement, and says so.
    #[test]
    fn r1013_the_ledger_dropping_or_changing_the_fact_is_named() {
        let run = |drop: bool| {
            let (mut p, mut t) = guard_off_on_2(true);
            t.on_dv(2, &format!("{CELL:08X} enable:{GUARD:08X}=0/1"), 2.6, &mut p);
            if drop {
                p.retract_fact("enable", GUARD, "reset");
                tell(&mut p, &mut t, 4.0);
                t.on_dig(2, &dig_in(&p, 2, &[(CELL, &[])]), 5.0, &mut p);
            } else {
                p.on_change(1, &chg("enable", GUARD, 0, 's', 2), 4.0, Ctx::default());
                tell(&mut p, &mut t, 4.0);
                t.on_dig(2, &dig_in(&p, 2, &[(CELL, &[("enable", GUARD, 0)])]), 5.0, &mut p);
            }
            (ends(&t), t.stats.yielded)
        };
        assert_eq!(run(true), (vec!["5.000 UNRESOLVED #2 enable 000000E1 after 3.00 s (the ledger dropped the fact; it showed 0, server 1)".to_string()], 0));
        assert_eq!(run(false), (vec!["5.000 SYNCED #2 enable 000000E1 after 3.00 s (its digest matches; the server's value became what it showed)".to_string()], 1));
    }

    /// A retraction the game had not applied (its mirror still held the fact): settled by its ack, not by the cell's digest alone.
    #[test]
    fn r1013_a_retraction_in_flight_is_settled_by_the_ack() {
        let (mut p, mut t) = guard_off_on_2(true);
        t.on_dig(2, &dig_in(&p, 1, &[(CELL, &[("enable", GUARD, 1)])]), 2.2, &mut p);
        p.retract_fact("enable", GUARD, "reset");
        tell(&mut p, &mut t, 4.0);
        t.on_dv(2, &format!("{CELL:08X} enable:{GUARD:08X}=1/1"), 4.1, &mut p);
        assert!(lines(&mut t, " DESYNC #2")[0].contains("shows 1, server none"), "{:?}", t.log);
        t.on_dig(2, &dig_in(&p, 1, &[(CELL, &[])]), 4.2, &mut p); // (gone from its digest, the retraction not acked: not proven)
        assert!(ends(&t).is_empty(), "{:?}", t.log);
        t.on_dig(2, &dig_in(&p, 2, &[(CELL, &[])]), 4.5, &mut p);
        assert_eq!(ends(&t).len(), 1);
        assert!(ends(&t)[0].contains(" SYNCED #2"), "{:?}", t.log);
    }

    /// A change owed that the game never showed before its cell unloaded: counted apart, neither shown nor a divergence.
    #[test]
    fn r1013_an_owed_change_never_seen_shown_is_counted() {
        let (mut p, mut t) = guard_off_on_2(true);
        t.on_dig(2, &dig_in(&p, 1, &[(OTHER, &[])]), 4.0, &mut p);
        assert_eq!(lines(&mut t, "UNSHOWN"), vec!["4.000 UNSHOWN #2 enable 000000E1 owed 2.00 s (its cell unloaded there)"]);
        assert_eq!((t.stats.unshown, t.stats.unresolved, t.stats.desyncs), (1, 0, 0));
    }

    // ---- r1023: the characters a quest created, and a cell answered with nothing ----------------------------------------------------
    const HEADSMAN: u32 = 0xFD00_0012;
    const STILL: u32 = 0xE2; // (a placed thing whose fact every game shows)

    /// Three games with both cells attached, the ledger holding the Headsman's `enable` 1 and filed where the server has him; every game acked it.
    fn cast(cast_on: bool, filed: u32) -> (Pipe, Tracker) {
        let mut p = own_world();
        let mut t = Tracker { unresolved_on: true, cell_silent_on: true, cast_on, ..Default::default() };
        for g in [1u16, 2, 3] {
            t.on_dig(g, &dig_in(&p, 0, &[(CELL, &[]), (OTHER, &[])]), 1.0, &mut p);
        }
        p.set_authority("enable", STILL, 1, 2.0, CELL, 0);
        p.set_vm_enable(HEADSMAN, 1, 2.0, 0, 0);
        assert!(p.made_changed());
        p.refile(HEADSMAN, filed, 0);
        tell(&mut p, &mut t, 2.0);
        (p, t)
    }
    const BOTH: &[(&str, u32, i32)] = &[("enable", STILL, 1), ("enable", HEADSMAN, 1)];

    #[test]
    fn r1023_a_created_character_off_on_one_game_of_three_is_a_desync_that_names_it() {
        let (mut p, mut t) = cast(true, CELL);
        for (g, on) in [(1u16, 1), (2, 0), (3, 1)] {
            t.on_dig(g, &dig_in(&p, 2, &[(CELL, &[("enable", STILL, 1), ("enable", HEADSMAN, on)]), (OTHER, &[])]), 2.5, &mut p);
        }
        let asks = t.drain_asks(2.5, &p);
        assert_eq!(asks.len(), 1, "only the odd game is asked: {asks:?}");
        assert!(asks[0].0 == 2 && asks[0].1.contains("enable:FD000012"), "{asks:?}");
        t.on_dv(2, &format!("{CELL:08X} enable:{STILL:08X}=1/1 enable:{HEADSMAN:08X}=0/1"), 2.6, &mut p);
        let d = lines(&mut t, "DESYNC");
        assert_eq!(d.len(), 1, "{:?}", t.log);
        assert!(d[0].contains("DESYNC #2 enable FD000012: shows 0, server 1") && d[0].contains("one game odd: #2's puppet"), "{d:?}");
        t.on_dig(2, &dig_in(&p, 2, &[(CELL, BOTH), (OTHER, &[])]), 3.0, &mut p);
        assert!(ends(&t).iter().any(|l| l.contains("SYNCED #2 enable FD000012")), "{:?}", t.log);
    }

    #[test]
    fn r1023_every_game_that_shows_him_is_in_step_and_owes_nothing() {
        let (mut p, mut t) = cast(true, CELL);
        for g in [1u16, 2, 3] {
            t.on_dig(g, &dig_in(&p, 2, &[(CELL, BOTH), (OTHER, &[])]), 2.2, &mut p);
        }
        assert!(t.drain_asks(2.2, &p).is_empty() && t.log.is_empty(), "{:?}", t.log);
        assert_eq!((t.stats.mismatched, t.stats.shown_fast), (0, 6), "his fact and the other were owed by all three and seen shown");
    }

    #[test]
    fn r1023_nobody_there_is_a_desync_while_he_stands_and_right_once_he_is_off() {
        let (mut p, mut t) = cast(true, CELL);
        let bare = |p: &Pipe, ack| dig_in(p, ack, &[(CELL, &[("enable", STILL, 1)]), (OTHER, &[])]);
        let x = format!("{CELL:08X} enable:{STILL:08X}=1/1 enable:{HEADSMAN:08X}=x/1");
        t.on_dig(1, &dig_in(&p, 2, &[(CELL, BOTH), (OTHER, &[])]), 2.4, &mut p);
        t.on_dig(3, &dig_in(&p, 2, &[(CELL, BOTH), (OTHER, &[])]), 2.4, &mut p);
        t.on_dig(2, &bare(&p, 2), 2.5, &mut p);
        assert_eq!(t.drain_asks(2.5, &p).len(), 1);
        t.on_dv(2, &x, 2.6, &mut p);
        let d = lines(&mut t, "DESYNC");
        assert!(d.len() == 1 && d[0].contains("#2 enable FD000012: shows nobody, server 1") && d[0].ends_with("#2 has no body for it (2 right)"), "{d:?}");
        // `-` (he is in another cell there) is no such word
        assert_eq!(parse_dv(&x.replace("=x/", "=-/")).unwrap().1[1].2, None);
        // the story puts him off: nobody there is what the server has
        p.set_vm_enable(HEADSMAN, 0, 4.0, CELL, 0);
        tell(&mut p, &mut t, 4.0);
        t.on_dig(2, &bare(&p, 3), 4.3, &mut p);
        t.drain_asks(4.3, &p);
        t.on_dv(2, &x.replace("=x/1", "=x/0"), 4.4, &mut p);
        assert_eq!(ends(&t).len(), 1, "{:?}", t.log);
        assert!(ends(&t)[0].contains("SYNCED #2 enable FD000012") && t.stats.desyncs == 1, "{:?}", t.log);
        // the difference is explained: the same digest is not asked about again
        t.on_dig(2, &bare(&p, 3), 6.0, &mut p);
        assert!(t.drain_asks(6.0, &p).is_empty());
    }

    /// A cell with something unloaded in it never matches in full. Its explained digest again after a wrong one: the subject is right again.
    #[test]
    fn r1023_right_again_in_a_cell_with_something_unloaded_is_synced() {
        for on in [true, false] {
            let (mut p, mut t) = cast(true, CELL);
            p.set_authority("enable", 0xE3, 1, 2.1, CELL, 0);
            t.cast_on = on;
            let shows = |v| -> Vec<(&'static str, u32, i32)> { vec![("enable", STILL, v)] };
            for (now, v) in [(3.0, 1), (5.0, 0), (7.0, 1)] {
                t.on_dig(2, &dig_in(&p, 3, &[(CELL, &shows(v)), (OTHER, &[])]), now, &mut p);
                for (g, _) in t.drain_asks(now, &p) {
                    t.on_dv(g, &format!("{CELL:08X} enable:{STILL:08X}={v}/1 enable:000000E3=-/1 enable:{HEADSMAN:08X}=-/1"), now + 0.1, &mut p);
                }
            }
            assert_eq!((lines(&mut t, "DESYNC").len(), ends(&t).len()), (1, on as usize), "{:?}", t.log);
        }
    }

    #[test]
    fn r1023_no_body_anywhere_says_so() {
        let (mut p, mut t) = cast(true, CELL);
        for g in [1u16, 2, 3] {
            t.on_dig(g, &dig_in(&p, 2, &[(CELL, &[("enable", STILL, 1)]), (OTHER, &[])]), 2.5, &mut p);
            t.on_dv(g, &format!("{CELL:08X} enable:{STILL:08X}=1/1 enable:{HEADSMAN:08X}=x/1"), 2.6, &mut p);
        }
        assert!(lines(&mut t, "DESYNC").last().unwrap().ends_with("no game has a body for it"), "{:?}", t.log);
    }

    #[test]
    fn r1023_the_comparison_follows_him_to_the_next_cell() {
        let (mut p, mut t) = cast(true, CELL);
        for g in [1u16, 2, 3] {
            t.on_dig(g, &dig_in(&p, 2, &[(CELL, BOTH), (OTHER, &[])]), 2.2, &mut p);
        }
        assert_eq!(p.refile(HEADSMAN, OTHER, 0), 1);
        assert_eq!(p.refile(HEADSMAN, OTHER, 0), 0, "once");
        assert_eq!((p.cell_facts(CELL, MASK).len(), p.cell_facts(OTHER, MASK).len()), (1, 1));
        assert!(p.take_changes().is_empty(), "a move is no change of the fact");
        let his: &[(&str, u32, i32)] = &[("enable", HEADSMAN, 1)];
        t.on_dig(1, &dig_in(&p, 2, &[(CELL, &[("enable", STILL, 1)]), (OTHER, his)]), 5.0, &mut p);
        t.on_dig(2, &dig_in(&p, 2, &[(CELL, &[("enable", STILL, 1)]), (OTHER, &[("enable", HEADSMAN, 0)])]), 5.0, &mut p);
        let asks = t.drain_asks(5.0, &p);
        assert!(asks.len() == 1 && asks[0].1.starts_with(&format!("{OTHER:08X} enable:FD000012")), "{asks:?}");
        t.on_dv(2, &format!("{OTHER:08X} enable:{HEADSMAN:08X}=0/1"), 5.1, &mut p);
        assert_eq!(lines(&mut t, "DESYNC #2 enable FD000012").len(), 1, "{:?}", t.log);
    }

    /// section-00-mq101-560-30 on build 473, #2 (Freya) and FD000220: he walks from a cell no digest of hers lists into one she has listed all
    /// along (its digest matched at 114.815), and her answer 0.1 s later has nobody, on a stamp that says so since she joined. Her body for him is
    /// up at `body`. -> its DESYNC's `since`, its end's seconds and the least of them
    fn walks_in(set: impl Fn(&mut Tracker), lists_old: bool, full: bool, via_nowhere: bool, body: f64) -> (f64, f64, f64) {
        const OLD: u32 = 0x9790;
        let mut p = own_world();
        let mut t = Tracker { unresolved_on: true, cast_on: true, ask_due: true, ask_explained: true, span_on: true, stamps_on: true, in_world_on: true, came_in_on: true, ..Default::default() };
        set(&mut t);
        t.joined(2, false, 70.0);
        p.set_vm_enable(HEADSMAN, 1, 78.4, 0, 0);
        p.refile(HEADSMAN, OLD, 0);
        p.set_authority("enable", STILL, 1, 78.4, CELL, 0); // (the hunter he follows: in that cell at 112.8, out of it before 114.8)
        t.on_moves(p.take_moves(), 78.3);
        tell(&mut p, &mut t, 78.4);
        let dig = |p: &mut Pipe, t: &mut Tracker, now: f64, him: bool| {
            let (his, still): (&[(&str, u32, i32)], &[(&str, u32, i32)]) = (&[("enable", HEADSMAN, 1)], &[("enable", STILL, 1)]);
            let mut cells: Vec<(u32, &[(&str, u32, i32)])> = vec![(CELL, if him { his } else if now < 114.0 { still } else { &[] })];
            if lists_old {
                cells.push((OLD, &[]));
            }
            if full {
                cells.extend((0..MAX_CELLS as u32 - 1).map(|i| (0xE000 + i, &[][..])));
            }
            t.on_dig(2, &dig_in(p, 2, &cells), now, p);
            for (_, ask) in t.drain_asks(now, p) {
                let him = if him { format!("1/1 ~enable:{HEADSMAN:08X}@{body:.3},{now:.3},x,81.428") } else { format!("x/1 ~enable:{HEADSMAN:08X}@81.428,-,-,-") };
                t.on_dv(2, &format!("{} enable:{HEADSMAN:08X}={him}", &ask[..8]), now + 0.018, p);
            }
        };
        for now in [111.8, 113.3, 114.815] {
            if now > 114.0 {
                p.refile(STILL, 0xABC, 0);
                t.on_moves(p.take_moves(), 113.9);
            }
            dig(&mut p, &mut t, now, false);
        }
        if via_nowhere {
            p.refile(HEADSMAN, 0, 0);
        }
        p.refile(HEADSMAN, CELL, 0);
        t.on_moves(p.take_moves(), 116.55);
        let mut now = 116.815;
        while now < body {
            dig(&mut p, &mut t, now, false);
            now += 1.5;
        }
        dig(&mut p, &mut t, body, true);
        let num = |l: &str, w: &str| l.split(w).nth(1).unwrap().split([' ', ':']).next().unwrap().parse::<f64>().unwrap();
        let (d, e) = (lines(&mut t, " DESYNC #2"), lines(&mut t, " SYNCED #2"));
        let last = d.last().expect("a DESYNC"); // (with the old cell listed, one was found there first)
        assert!(d.len() == 1 + lists_old as usize && last.contains("shows nobody, server 1") && e.len() == 1, "{:?}", t.log);
        (num(last, " since "), num(&e[0], " after "), num(&e[0], "[wrong "))
    }

    #[test]
    fn r1096_nobody_is_wrong_from_when_he_came_into_a_cell_the_game_lists_not_from_that_cells_last_match() {
        let on = |_: &mut Tracker| {};
        let (since, most, least) = walks_in(on, false, false, false, 117.037);
        assert!(since == 116.55 && most <= 0.5 && least <= most, "since {since}, {least} to {most}");
        // off: the run's own line, `since 114.815 .. after 2.22 s [wrong 2.02 to 2.22 s]`
        assert_eq!(walks_in(|t| t.came_in_on = false, false, false, false, 117.037), (114.815, 2.22, 2.02));
        // a body that really comes late is as late as it was, over the bar's 1.5 s
        for body in [118.4, 121.0, 130.0] {
            let (since, most, least) = walks_in(on, false, false, false, body);
            assert!(since == 116.55 && (most - (body - 116.55)).abs() < 0.02 && most > 1.5 && least > 0.0, "{body}: since {since}, {least} to {most}");
        }
    }

    /// What the server does not know is not taken for the game's good: as before.
    #[test]
    fn r1096_a_walk_the_game_could_see_the_start_of_or_one_from_nowhere_moves_nothing() {
        for (full, nowhere) in [(true, false), (false, true)] {
            assert_eq!(walks_in(|_| {}, false, full, nowhere, 117.037), walks_in(|t| t.came_in_on = false, false, full, nowhere, 117.037), "full {full}, from nowhere {nowhere}");
        }
        // the cell he came from is listed: nobody there was wrong from the first look on, one stretch across the walk
        let (since, most, _) = walks_in(|_| {}, true, false, false, 117.037);
        assert!(since < 112.0 && most > 5.0, "since {since}, {most}");
    }

    #[test]
    fn r1096_a_cell_the_game_let_go_after_he_had_left_it_was_its_to_show() {
        let mut t = Tracker { came_in_on: true, ..Default::default() };
        let key = ("enable".to_string(), HEADSMAN);
        t.games.entry(2).or_default();
        t.on_moves(vec![(key.0.clone(), HEADSMAN, 0xA, 0xB), (key.0.clone(), HEADSMAN, 0xB, CELL)], 50.0);
        assert_eq!(t.came_in(2, CELL, &key), Some(50.0));
        t.on_moves(vec![(key.0.clone(), HEADSMAN, CELL, OTHER)], 60.0);
        t.left.insert((2, CELL), 59.0);
        assert_eq!(t.came_in(2, OTHER, &key), Some(60.0), "let go before he walked: not that game's");
        t.left.insert((2, CELL), 60.5);
        assert_eq!(t.came_in(2, OTHER, &key), Some(50.0), "let go after: his time there counts");
        assert_eq!((t.came_in(2, CELL, &key), t.came_in(3, OTHER, &key)), (None, None), "not where he is filed; no such game");
        for i in 0..20 {
            t.on_moves(vec![(key.0.clone(), HEADSMAN, 0x100 + i, 0x101 + i)], 70.0);
        }
        assert_eq!(t.came[&key].len(), MOVES);
    }

    #[test]
    fn r1023_off_nothing_of_him_is_compared_as_before() {
        // filed under cell 0: no game is asked, whatever its screen shows
        let (mut p, mut t) = cast(false, 0);
        for g in [1u16, 2, 3] {
            t.on_dig(g, &dig_in(&p, 2, &[(CELL, &[("enable", STILL, 1)]), (OTHER, &[])]), 2.2, &mut p);
        }
        assert!(t.drain_asks(2.2, &p).is_empty() && t.log.is_empty() && t.stats.mismatched == 0);
        // a newer game that lists him all the same: its answer about him is not read
        t.on_dig(2, &dig_in(&p, 2, &[(CELL, &[("enable", STILL, 1), ("enable", HEADSMAN, 0)]), (OTHER, &[])]), 4.0, &mut p);
        t.drain_asks(4.0, &p);
        t.on_dv(2, &format!("{CELL:08X} enable:{STILL:08X}=1/1 enable:{HEADSMAN:08X}=0/1"), 4.1, &mut p);
        assert!(t.log.is_empty(), "{:?}", t.log);
    }

    /// r1013's second hole: attached, and `-` for all the ledger has there.
    #[test]
    fn r1023_a_cell_answered_with_nothing_for_too_long_is_a_divergence_of_the_cell() {
        let run = |on: bool, then: &str| {
            let (mut p, mut t) = cast(true, OTHER);
            t.cell_silent_on = on;
            let his: &[(&str, u32, i32)] = &[("enable", HEADSMAN, 1)];
            let mut now = 2.5;
            while now < 20.0 {
                t.on_dig(2, &dig_in(&p, 2, &[(CELL, &[]), (OTHER, his)]), now, &mut p);
                for (g, _) in t.drain_asks(now, &p) {
                    t.on_dv(g, &format!("{CELL:08X} enable:{STILL:08X}=-/1"), now, &mut p);
                }
                now += 1.5;
            }
            match then {
                "shown" => t.on_dig(2, &dig_in(&p, 2, &[(CELL, &[("enable", STILL, 1)]), (OTHER, his)]), 20.0, &mut p),
                "unloaded" => t.on_dig(2, &dig_in(&p, 2, &[(OTHER, his)]), 20.0, &mut p),
                "left" => t.forget(2, 20.0),
                "back" => {
                    t.on_dig(2, &dig_in(&p, 2, &[(OTHER, his)]), 20.0, &mut p);
                    t.on_dig(2, &dig_in(&p, 2, &[(CELL, &[("enable", STILL, 1)]), (OTHER, his)]), 25.0, &mut p);
                }
                _ => {}
            }
            t.log.iter().filter(|l| l.contains(" cell 0")).cloned().collect::<Vec<_>>()
        };
        assert!(run(false, "shown").is_empty(), "off: as before, not a word");
        let l = run(true, "");
        assert!(l.len() == 1 && l[0].contains(&format!("DESYNC #2 cell {CELL:08X}: shows none of the 1 facts the server holds there (enable 000000E2) since 2.500")), "{l:?}");
        assert!(run(true, "shown")[1].contains("SYNCED #2 cell"));
        assert!(run(true, "unloaded")[1].contains("UNRESOLVED #2 cell"));
        let back = run(true, "back");
        assert!(back.len() == 3 && back[2].contains("RESOLVED #2 cell") && back[2].contains("after 5.00 s unresolved"), "{back:?}");
        assert!(run(true, "left")[1].contains("UNRESOLVED #2 cell"));
    }

    /// An actor's fact stays filed where it was set; the game shows it in the next cell: compared there, so the first cell is no silence.
    #[test]
    fn r1023_what_is_shown_next_door_is_no_silence() {
        let mut p = own_world();
        let mut t = Tracker { unresolved_on: true, cell_silent_on: true, cast_on: true, ..Default::default() };
        p.set_authority("death", GUARD, 1, 1.0, CELL, 0);
        let mut now = 2.0;
        while now < 40.0 {
            t.on_dig(2, &dig_in(&p, 1, &[(CELL, &[]), (OTHER, &[("death", GUARD, 1)])]), now, &mut p);
            for (g, ask) in t.drain_asks(now, &p) {
                let here = ask.starts_with(&format!("{OTHER:08X}"));
                t.on_dv(g, &format!("{} death:{GUARD:08X}={}/1", &ask[..8], if here { "1" } else { "-" }), now, &mut p);
            }
            now += 1.5;
        }
        assert!(lines(&mut t, "DESYNC").is_empty(), "{:?}", t.log);
    }

    /// r1046 (nav-helgen-party-gate, 25 Dec): a cell whose only facts are the door and lock of a gate. Nothing of it on the screen: right while the
    /// server has the gate disabled, a silence from the moment it enables it, and a wrong gate that IS shown is wrong either way.
    #[test]
    fn r1046_a_cell_owes_nothing_of_a_reference_the_server_has_disabled() {
        const GATE: u32 = 0x000A_9D96;
        // -> the cell's lines, the gate's own; the server enables the gate at `enabled_at`, the game shows it from `shown_at` on (open: wrong)
        let run = |on: bool, enabled_at: f64, shown_at: f64, enable_fact: bool| {
            let mut p = own_world();
            let mut t = Tracker { unresolved_on: true, cell_silent_on: true, cell_off_on: on, ..Default::default() };
            p.set_authority("door", GATE, 0, 1.0, CELL, 0);
            p.set_authority("lock", GATE, 1, 1.0, CELL, 0);
            if enable_fact {
                p.set_authority("enable", GATE, 0, 1.0, CELL, 0);
            }
            let mut now = 2.0;
            while now < 80.0 {
                let shows: &[(&str, u32, i32)] = if now >= shown_at { &[("door", GATE, 1), ("lock", GATE, 1)] } else { &[] };
                t.on_dig(2, &dig_in(&p, 3, &[(CELL, shows)]), now, &mut p);
                for (g, _) in t.drain_asks_with(now, &p, &|r| r == GATE && now < enabled_at) {
                    let (d, k) = if now >= shown_at { ("1", "1") } else { ("-", "-") };
                    t.on_dv(g, &format!("{CELL:08X} door:{GATE:08X}={d}/0 lock:{GATE:08X}={k}/1"), now, &mut p);
                }
                now += 1.5;
            }
            (t.log.iter().filter(|l| l.contains(" cell 0")).cloned().collect::<Vec<_>>(), lines(&mut t, "DESYNC #2 door").len())
        };
        let never = f64::MAX;
        let (off, _) = run(false, never, never, false);
        assert!(off.len() == 1 && off[0].contains("shows none of the 2 facts") && off[0].contains("since 2.000"), "off, the run's: {off:?}");
        assert_eq!(run(true, never, never, false), (vec![], 0), "disabled on the server, nothing on the screen: in step");
        let (late, _) = run(true, 41.0, never, false);
        assert!(late.len() == 1 && late[0].contains("DESYNC #2 cell"), "enabled on the server and still nothing: {late:?}");
        let since: f64 = late[0].split(" since ").nth(1).and_then(|w| w.split(':').next()?.parse().ok()).unwrap();
        assert!((39.0..=41.0).contains(&since), "timed from when the server enabled it: {late:?}");
        assert_eq!(run(true, never, 20.0, false).1, 1, "a gate the game does show open is wrong, whatever the server's enable says");
        assert_eq!(run(true, never, never, true).0.len(), 1, "an enable fact is said of a disabled one too: still owed");
    }

    /// r1046 (nav-helgen-party-gate at 178.685, #1): the server's scripts switch a thing on and off again in one instant, in a cell with something
    /// unloaded in it (so its digest never matches in full). The game is back to the digest its answer had explained 0.4 s later.
    #[test]
    fn r1046_a_change_taken_back_at_once_is_not_owed_until_the_cell_next_changes() {
        const FAR: u32 = 0xE4; // (never loaded there)
        let run = |on: bool, comes_back: bool| {
            let mut p = own_world();
            let mut t = Tracker { unresolved_on: true, ask_due: true, ask_explained: true, explained_owed: on, ..Default::default() };
            p.set_authority("enable", STILL, 0, 1.0, CELL, 0);
            p.set_authority("enable", FAR, 1, 1.0, CELL, 0);
            tell(&mut p, &mut t, 1.0);
            let step = |p: &mut Pipe, t: &mut Tracker, v: i32, now: f64| {
                t.on_dig(1, &dig_in(p, p.seq(), &[(CELL, &[("enable", STILL, v)])]), now, p);
                for _ in t.drain_asks(now, p) {
                    t.on_dv(1, &format!("{CELL:08X} enable:{STILL:08X}={v}/0 enable:{FAR:08X}=-/1"), now, p);
                }
            };
            for now in [2.0, 3.5, 5.0] {
                step(&mut p, &mut t, 0, now);
            }
            t.log.clear();
            for v in [1, 0] {
                p.set_authority("enable", STILL, v, 6.0, CELL, 0);
                tell(&mut p, &mut t, 6.0);
            }
            for k in 0..5 {
                step(&mut p, &mut t, if comes_back { 0 } else { 1 }, 6.4 + 1.5 * k as f64);
            }
            p.set_authority("enable", FAR, 0, 14.0, CELL, 0); // (the cell's next change)
            tell(&mut p, &mut t, 14.0);
            step(&mut p, &mut t, 0, 14.6);
            t.log.iter().filter(|l| l.contains(&format!("enable {STILL:08X}")) && !l.contains("SHOWN #1 enable 000000E2 after 0.")).cloned().collect::<Vec<_>>()
        };
        let off = run(false, true);
        assert!(off.len() == 1 && off[0].contains("SHOWN #1 enable 000000E2 after 8.60 s"), "off: owed for 8.6 s and never seen wrong: {off:?}");
        assert!(run(true, true).is_empty(), "on: settled with the first digest: {:?}", run(true, true));
        let wrong = run(true, false);
        assert!(wrong.iter().any(|l| l.contains(" DESYNC #1")) && wrong.iter().any(|l| l.contains(" SYNCED #1") && l.contains("after 8.60 s")), "a game that stays on is wrong all the while: {wrong:?}");
    }

    /// r1046 (nav-helgen-party-gate, 25 Dec, 000F3408 at 178.685): one wrong answer at 179.0, the game right 0.24 s later and saying so with a new
    /// digest, but asked again only with the digest after that. Its own line now has both bounds, and `after` is the upper one.
    #[test]
    fn r1046_a_wrong_stretch_is_measured_from_the_digests_not_from_the_next_answer() {
        const LOOSE: (&str, u32, i32) = ("door", 0xD9, 1); // (the game's mirror has a fact the ledger lacks: the cell never matches in full)
        // `shows`: (when, what the game shows from then on); a digest at each, and every 1.5 s after it. `moves`: the server sets it to 1 then.
        let run = |span_on: bool, shows: &[(f64, i32)], moves: Option<f64>, silent: Option<(f64, f64)>| {
            let mut p = own_world();
            let mut t = Tracker { unresolved_on: true, ask_due: true, ask_explained: true, span_on, ..Default::default() };
            p.set_authority("enable", STILL, 0, 8.7, CELL, 0);
            tell(&mut p, &mut t, 8.7);
            let (mut next, mut was) = (9.0, None);
            for tick in 900..2400 {
                let now = tick as f64 / 100.0;
                if moves.is_some_and(|m| (m - now).abs() < 0.001) {
                    p.set_authority("enable", STILL, 1, now, CELL, 0);
                    tell(&mut p, &mut t, now);
                }
                let v = shows.iter().rev().find(|x| x.0 <= now + 0.001).unwrap().1;
                if (was != Some(v) || now + 0.001 >= next) && !silent.is_some_and(|(a, b)| now >= a && now < b) {
                    t.on_dig(2, &dig_in(&p, 1, &[(CELL, &[("enable", STILL, v), LOOSE])]), now, &mut p);
                    (was, next) = (Some(v), now + 1.5);
                }
                for _ in t.drain_asks(now, &p) {
                    t.on_dv(2, &format!("{CELL:08X} enable:{STILL:08X}={v}/0 {}:{:08X}={}/1", LOOSE.0, LOOSE.1, LOOSE.2), now, &mut p);
                }
            }
            lines(&mut t, "SYNCED #2 enable").iter().map(|l| l.split(" after ").nth(1).unwrap().to_string()).collect::<Vec<_>>()
        };
        let flash = [(9.0, 1), (9.24, 0)];
        assert_eq!(run(false, &flash, None, None), vec!["1.74 s (its answer matches)"], "off: until the next answer");
        assert_eq!(run(true, &flash, None, None), vec!["0.24 s (its answer matches) [wrong 0.00 to 0.24 s]"]);
        assert_eq!(run(true, &[(9.0, 1), (11.9, 0)], None, None), vec!["2.90 s (its answer matches) [wrong 1.50 to 2.90 s]"], "2.9 s wrong is never under the limit");
        assert_eq!(run(true, &[(9.0, 1)], Some(13.0), None), vec!["4.00 s (its answer matches; the server's value became what it showed) [wrong 3.00 to 4.00 s]"], "the server moved: until then, not from the game's old digest");
        assert_eq!(run(true, &[(9.0, 0), (9.6, 1), (13.1, 0)], None, None), vec!["4.10 s (its answer matches) [wrong 3.00 to 4.10 s]"], "3.5 s wrong, asked only 1.5 s into it: from its first digest");
        let twice = run(true, &[(9.0, 1), (10.9, 0), (11.2, 1), (12.0, 0)], None, None);
        assert_eq!(twice, vec!["3.00 s (its answer matches) [wrong 1.50 to 3.00 s]"], "right for a while in between, never asked then: not one stretch");
        let gap = run(true, &flash, None, Some((9.3, 12.5)));
        assert!(gap.len() == 1 && gap[0].starts_with("3.5"), "digests that stopped say nothing of the time between: {gap:?}");
    }

    // ---- r1050: a stretch is what the game itself had wrong ---------------------------------------------------------------------------

    /// What a game's look at its own screen knows (StatePipe.h `ShownTimes`): one subject.
    #[derive(Default)]
    struct Looks {
        runs: Vec<(Option<i32>, f64, f64)>, // value, first look, last look
    }
    impl Looks {
        fn look(&mut self, v: Option<i32>, now: f64) {
            match self.runs.last_mut().filter(|r| r.0 == v) {
                Some(r) => r.2 = now,
                None => self.runs.push((v, now, now)),
            }
        }
        fn stamp(&self, key: &str) -> String {
            let n = self.runs.len();
            let o = n.checked_sub(2).map(|i| self.runs[i]);
            let word = |v: Option<i32>| v.map_or("-".to_string(), |v| v.to_string());
            format!(" ~{key}@{:.3},{},{},{}", self.runs[n - 1].1, o.map_or("-".into(), |o| format!("{:.3}", o.2)), o.map_or("-".into(), |o| word(o.0)), o.map_or("-".into(), |o| format!("{:.3}", o.1)))
        }
    }

    const PRIEST: u32 = 0xFD00_007C;
    fn priest() -> (Pipe, Tracker) {
        let mut p = own_world();
        p.set_authority("enable", PRIEST, 0, 1.0, CELL, 0);
        p.take_changes(); // (told to nobody: #3 joined later)
        let t = Tracker { unresolved_on: true, cast_on: true, ask_due: true, ask_explained: true, span_on: true, stamps_on: true, in_world_on: true, ..Default::default() };
        (p, t)
    }
    const ODD: (&str, u32, i32) = ("door", 0xD9, 1); // (a fact only the game's mirror has: the cell never matches in full)

    /// nav-helgen-party-gate, 26 Dec, #3 (Freya), on the server's clock (her 00:55:47.187 is server tick 1762.1, 32.632 s): she looks at 32.309 (0),
    /// is asked and answers 1 from her look at 32.356 (heard at 32.389), looks again at 32.563 (0), and the server's next answer is heard at 34.370.
    /// `synced`: her clock knew the server's at the first answer. -> the ends' words after `after`
    fn freya(set: impl Fn(&mut Tracker), stamped: bool, synced: bool) -> Vec<String> {
        let (mut p, mut t) = priest();
        set(&mut t);
        t.joined(3, true, 32.28);
        t.entered(3, 32.30);
        let mut her = Looks::default();
        let shows = |v: i32| [("enable", PRIEST, v), ODD];
        let answer = |v: i32, her: &Looks, say: bool| format!("{CELL:08X} enable:{PRIEST:08X}={v}/0 door:000000D9=1/1{}", if say { her.stamp("enable:FD00007C") } else { String::new() });
        her.look(Some(0), 32.309);
        t.on_dig(3, &dig_in(&p, 1, &[(CELL, &shows(0))]), 32.333, &mut p);
        assert_eq!(t.drain_asks(32.333, &p).len(), 1);
        her.look(Some(1), 32.356);
        t.on_dv(3, &answer(1, &her, stamped && synced), 32.389, &mut p);
        her.look(Some(0), 32.563);
        // (what she shows is what her last digest said: nothing to send for 1.5 s, and that one comes before she is asked again)
        t.on_dig(3, &dig_in(&p, 1, &[(CELL, &shows(0))]), 34.352, &mut p);
        assert_eq!(t.drain_asks(34.352, &p).len(), 1);
        t.on_dv(3, &answer(0, &her, stamped), 34.370, &mut p);
        lines(&mut t, "SYNCED #3").iter().map(|l| l.split(" after ").nth(1).unwrap().to_string()).collect()
    }

    #[test]
    fn r1050_the_run_of_26_dec_reads_what_the_game_had_wrong() {
        assert_eq!(freya(|_| {}, true, true), vec!["0.25 s (its answer matches) [wrong 0.00 to 0.25 s]"]);
        assert_eq!(freya(|_| {}, true, false), vec!["0.21 s (its answer matches) [wrong 0.00 to 0.21 s]"], "no clock yet at the first answer: the second tells it all");
        // off, and from a game that sends no stamp: as before
        assert_eq!(freya(|t| t.stamps_on = false, true, true), freya(|t| t.stamps_on = false, false, true));
        assert_eq!(freya(|_| {}, false, true), freya(|t| t.stamps_on = false, false, true));
        let old = freya(|t| (t.stamps_on, t.span_on) = (false, false), true, true);
        assert_eq!(old, vec!["1.98 s (its answer matches)"], "the line of the run (its server had no r1046)");
    }

    /// A game that looks every 0.1 s, digests every 1.5 s and at once on a change, answers what it is asked. It shows 1 (wrong) in `wrong`.
    /// `lie`: what it says in place of its stamp. -> (since, the ends' (seconds, line))
    fn play(on: bool, wrong: &[(f64, f64)], until: f64, lie: Option<&dyn Fn(f64, i32) -> String>) -> Vec<(f64, String)> {
        let (mut p, mut t) = priest();
        t.stamps_on = on;
        t.joined(3, false, 2.0);
        let mut her = Looks::default();
        let (mut next, mut was) = (0.0, None);
        for tick in 20..(until * 10.0) as i32 {
            let now = tick as f64 / 10.0;
            let v = wrong.iter().any(|w| now >= w.0 && now < w.1) as i32;
            her.look(Some(v), now);
            if was != Some(v) || now >= next {
                t.on_dig(3, &dig_in(&p, 1, &[(CELL, &[("enable", PRIEST, v), ODD])]), now, &mut p);
                (was, next) = (Some(v), now + 1.5);
            }
            for _ in t.drain_asks(now, &p) {
                let stamp = lie.map_or_else(|| her.stamp("enable:FD00007C"), |f| f(now, v));
                t.on_dv(3, &format!("{CELL:08X} enable:{PRIEST:08X}={v}/0 door:000000D9=1/1{stamp}"), now, &mut p);
            }
        }
        lines(&mut t, "SYNCED #3").iter().map(|l| (l.split(" after ").nth(1).unwrap().split(' ').next().unwrap().parse().unwrap(), l.clone())).collect()
    }

    #[test]
    fn r1050_a_real_stretch_stays_as_long_as_it_was() {
        for secs in [3.0, 11.2] {
            let got = play(true, &[(5.0, 5.0 + secs)], 25.0, None);
            assert_eq!(got.len(), 1, "{got:?}");
            assert!((got[0].0 - secs).abs() <= 0.11, "{got:?}");
            let least: f64 = got[0].1.split("[wrong ").nth(1).unwrap().split(' ').next().unwrap().parse().unwrap();
            assert!(least > 1.5 && got[0].0 - least <= 0.25, "proven over the limit, both edges within a digest period: {got:?}");
        }
        // short ones are short, each its own
        let got = play(true, &[(5.0, 5.3), (9.0, 9.4)], 14.0, None);
        assert!(got.iter().all(|g| g.0 <= 0.55), "{got:?}");
    }

    #[test]
    fn r1050_a_stamp_that_lies_is_held_to_what_the_server_knows() {
        let end = |l: &dyn Fn(f64, i32) -> String| play(true, &[(5.0, 8.0)], 14.0, Some(l));
        // it says it was wrong for an instant only: its own digests, and its answers, had it wrong from 5.0 to 6.5 at the least
        let short = end(&|now, v| if v == 1 { format!(" ~enable:FD00007C@{now:.3},{now:.3},0,2.000") } else { " ~enable:FD00007C@5.001,5.000,1,5.000".to_string() });
        assert!(short.len() == 1 && short[0].0 >= 1.5, "{short:?}");
        // it says it has been right all along, or in an hour, or nothing that can be read: never before the last proof, never after the word
        for (first, most) in [("0.000", 3.2), ("-50.0", 3.2), ("99999.0", 6.1), ("nan", 6.1), ("inf", 6.1)] {
            let got = end(&|_, v| if v == 1 { String::new() } else { format!(" ~enable:FD00007C@{first},-,-,-") });
            assert!(got.len() == 1 && got[0].0 >= 1.5 && got[0].0 <= most, "{first}: {got:?}");
        }
        // it says it was wrong long before it can have been: not before it was last known right
        let long = end(&|_, _| " ~enable:FD00007C@0.100,0.000,1,0.000".to_string());
        assert!(long.len() == 1 && long[0].0 <= 6.1, "{long:?}");
    }

    /// A load door or a save loaded in the middle of a stretch: what the player could see counts, before the screen and after it. `lie`: the game says
    /// its screen was up all the while and digests on.
    #[test]
    fn r1050_the_time_behind_a_loading_screen_is_nobodys_to_see() {
        let run = |on: bool, seen_before: f64, seen_after: f64, lie: bool| {
            let (mut p, mut t) = priest();
            (t.in_world_on, t.stamps_on) = (on, false);
            t.joined(3, false, 2.0);
            let (up, down) = (10.0 + seen_before, 14.0 + seen_before);
            let right = down + seen_after;
            let mut told = false;
            let mut dig = |p: &mut Pipe, t: &mut Tracker, now: f64, v: i32| {
                let word = if lie { format!(" ~load@0.0,{now:.3}") } else if now >= down && !told { told = true; format!(" ~load@{up:.3},{down:.3}") } else { String::new() };
                t.on_dig(3, &(dig_in(p, 1, &[(CELL, &[("enable", PRIEST, v), ODD])]) + &word), now, p);
                for _ in t.drain_asks(now, p) {
                    t.on_dv(3, &format!("{CELL:08X} enable:{PRIEST:08X}={v}/0 door:000000D9=1/1"), now, p);
                }
            };
            dig(&mut p, &mut t, 9.9, 0);
            let mut now = 10.0;
            while now < right + 4.0 {
                if lie || now < up || now >= down {
                    dig(&mut p, &mut t, now, (now < right) as i32);
                }
                now += 0.25;
            }
            let l = lines(&mut t, " SYNCED #3");
            assert_eq!(l.len(), 1, "{:?}", t.log);
            (l[0].split(" after ").nth(1).unwrap().split(' ').next().unwrap().parse::<f64>().unwrap(), l[0].clone())
        };
        let (s, l) = run(true, 0.5, 0.5, false);
        assert!((1.0..=1.5).contains(&s) && l.contains("; 4.00 s behind its loading screen not counted)"), "{l}");
        assert!(run(false, 0.5, 0.5, false).0 >= 5.0, "off: the screen counts");
        assert!(run(true, 2.0, 1.0, false).0 >= 3.0, "2 s before it and 1 s after it are 3 s");
        let (s, l) = run(true, 0.5, 0.5, true);
        assert!(s >= 5.0 && !l.contains("not counted"), "{l}");
    }

    /// fight-flying-dragon, 26 Dec: nobody on the screen for a character the server walks on into a cell this game does not digest (its list is full).
    /// `then`: what it answers when it is asked there.
    #[test]
    fn r1050_a_wrong_thing_that_walks_on_is_followed_until_its_end_is_known() {
        let run = |on: bool, then: &str| {
            let (mut p, mut t) = cast(true, CELL);
            (t.follow_on, t.stamps_on, t.unresolved_on) = (on, true, true);
            let still: &[(&str, u32, i32)] = &[("enable", STILL, 1)];
            let mut asked = 0;
            for i in 0..8 {
                let now = 5.0 + i as f64;
                if i == 1 {
                    p.refile(HEADSMAN, 0xABC, 0);
                }
                t.on_dig(2, &dig_in(&p, 2, &[(CELL, still)]), now, &mut p);
                for (_, ask) in t.drain_asks(now, &p) {
                    let there = ask.starts_with("00000ABC");
                    asked += there as i32;
                    let him = if !there { if i == 0 { "x" } else { "-" } } else if then == "body at 9" { if now < 9.0 { "x" } else { "1" } } else { &then[..1] };
                    let stamp = if then == "x, old client" || him == "-" { String::new() } else { format!(" ~enable:{HEADSMAN:08X}@{:.3},-,-,-", if him == "x" { 5.0 } else { 9.0 }) };
                    // (its neighbour there is not this answer's business)
                    let more = if there { " enable:000000E9=0/1" } else { " enable:000000E2=1/1" };
                    t.on_dv(2, &format!("{} enable:{HEADSMAN:08X}={him}/1{more}{stamp}", &ask[..8]), now, &mut p);
                }
            }
            assert!(!t.log.iter().any(|l| l.contains("000000E9")), "{:?}", t.log);
            (asked, t.log.iter().filter(|l| l.contains("FD000012") && !l.contains("UNSHOWN")).map(|l| l.split(' ').nth(1).unwrap().to_string()).collect::<Vec<_>>(), t.log)
        };
        let (asked, words, log) = run(false, "-");
        assert_eq!((asked, words.as_slice()), (0, &["DESYNC".to_string(), "UNRESOLVED".into()][..]), "off: nobody asks: {log:?}");
        let (asked, words, log) = run(true, "-");
        assert_eq!((asked, words.join(" ")), (1, "DESYNC UNRESOLVED GONE".to_string()), "{log:?}");
        let (_, words, log) = run(true, "1");
        assert_eq!(words.join(" "), "DESYNC UNRESOLVED RESOLVED", "{log:?}");
        let (asked, words, log) = run(true, "x");
        assert!(asked >= 5 && words.join(" ") == "DESYNC UNRESOLVED DESYNC", "still nobody: open, and asked on: {log:?}");
        let (_, words, log) = run(true, "body at 9");
        assert_eq!(words.join(" "), "DESYNC UNRESOLVED DESYNC SYNCED", "{log:?}");
        assert!(log.last().unwrap().contains(" after 4.00 s"), "one stretch, from its start: {log:?}");
        assert_eq!(run(true, "x, old client").1.join(" "), "DESYNC UNRESOLVED", "an older client's word there proves nothing");
    }

    /// nav-helgen-party-gate, 26 Dec, headless: the ledger files 60 facts under CELL; the game has one of them, 000E248E, in OTHER. It digests as the
    /// client does (at once on a change, at most every 0.25 s, else every 1.5 s) and answers with what is asked and what it shows there.
    /// `changes`: (when, value); `takes`: how long its engine is behind the server (None: it never puts it on); `mute`: it answers nothing of OTHER.
    fn elsewhere(on: bool, stamps: bool, changes: &[(f64, i32)], takes: Option<f64>, mute: bool) -> (Tracker, Vec<String>) {
        elsewhere_busy(on, stamps, changes, takes, mute, 0.0)
    }
    /// `busy`: until then what the game shows of another thing in CELL changes four times a second (its digests do too).
    fn elsewhere_busy(on: bool, stamps: bool, changes: &[(f64, i32)], takes: Option<f64>, mute: bool, busy: f64) -> (Tracker, Vec<String>) {
        const BIG: u32 = 0xE248E;
        let mut p = own_world();
        let mut t = Tracker { unresolved_on: true, cell_silent_on: true, explained_owed: true, ask_due: true, ask_explained: true, span_on: true, stamps_on: stamps, elsewhere_on: on, ..Default::default() };
        let small: Vec<(&str, u32, i32)> = (1..60).map(|i| ("enable", 0xC0000 + i, 1)).collect();
        let all = |p: &mut Pipe, v: i32, at: f64| {
            for &(_, s, _) in &small {
                p.set_authority("enable", s, 1, at, CELL, 0);
            }
            p.set_authority("enable", BIG, v, at, CELL, 0);
        };
        all(&mut p, 1 - changes[0].1, 60.0);
        p.take_changes();
        let (mut sent, mut hash_was, mut ack) = (0.0, String::new(), 0);
        let mut shows = (1 - changes[0].1, 60.0, None::<(f64, i32, f64)>);
        for tick in 100 * 54..120 * 54 {
            let now = tick as f64 / 54.0;
            for &(at, v) in changes.iter().filter(|c| c.0 <= now && c.0 > now - 1.0 / 54.0) {
                p.set_authority("enable", BIG, v, at, CELL, 0);
            }
            tell(&mut p, &mut t, now);
            if let Some(&(at, v)) = changes.iter().rev().find(|c| takes.is_some_and(|d| c.0 + d <= now)) {
                if shows.0 != v {
                    shows = (v, at + takes.unwrap(), Some((now - 0.02, shows.0, shows.1)));
                }
            }
            if changes.iter().any(|c| c.0 + 0.08 <= now) { // (told and put on in one frame, as the games' logs have it: one digest for both)
                ack = p.seq();
            }
            let big = [("enable", BIG, shows.0)];
            let mut here = small.clone();
            if now > 105.0 && now < busy {
                here.truncate(59 - (now * 4.0) as usize % 2); // (a thing that comes and goes there)
            }
            let d = dig_in(&p, ack, &[(CELL, &here), (OTHER, &big)]);
            if now - sent >= 1.5 || (d != hash_was && now - sent >= 0.25) {
                (sent, hash_was) = (now, d.clone());
                t.on_dig(2, &d, now, &mut p);
            }
            for (_, ask) in t.drain_asks(now, &p) {
                let there = ask.starts_with(&format!("{OTHER:08X}"));
                assert!(ask.split(' ').count() <= 1 + KEYS_PER_ASK && (there || !ask.contains("000E248E")), "past the 48 an ask names");
                if there && mute && now > 105.0 {
                    continue;
                }
                let entries: Vec<String> = if there { vec![format!("enable:{BIG:08X}={}/{}", shows.0, p.fact("enable", BIG).unwrap().0)] } else { small.iter().map(|s| format!("enable:{:08X}=1/1", s.1)).collect() };
                let was = shows.2.map_or("-,-,-".to_string(), |o| format!("{:.3},{},{:.3}", o.0, o.1, o.2));
                let stamp = if there && stamps { format!(" ~enable:{BIG:08X}@{:.3},{was}", shows.1) } else { String::new() };
                t.on_dv(2, &format!("{} {}{stamp}", &ask[..8], entries.join(" ")), now + 0.01, &mut p);
            }
        }
        let log = t.log.iter().filter(|l| l.contains("000E248E") && !l.contains("ELSEWHERE")).cloned().collect();
        (t, log)
    }
    fn after(l: &str) -> f64 {
        l.split(" after ").nth(1).unwrap().split(' ').next().unwrap().parse().unwrap()
    }

    #[test]
    fn r1058_a_thing_the_game_has_in_another_cell_is_asked_there() {
        // 107.310: the walls of 000D9622 go off; the game has it so 0.08 s later
        let one = [(107.31, 0)];
        let (_, log) = elsewhere(false, true, &one, Some(0.08), false);
        assert!(log.len() == 1 && log[0].contains("SHOWN #2 enable 000E248E after 1.") && after(&log[0]) > 1.5, "off: the run's own line: {log:?}");
        for stamps in [true, false] {
            let (t, log) = elsewhere(true, stamps, &one, Some(0.08), false);
            assert!(log.is_empty() && t.stats.shown_fast >= 1 && t.stats.unshown == 0 && t.pending.values().all(|p| p.is_empty()), "on time reads on time: {log:?}");
            assert_eq!(t.log.iter().filter(|l| l.contains("ELSEWHERE #2 enable 000E248E: shown in cell 000133C7, filed under 000133C6")).count(), 1, "said once: {:?}", t.log);
        }
        // nav-helgen-shut-exits, 26 Dec, 134.037: that cell's digest still changed for 0.87 s, and each change put the 1.5 s off again: 2.37 and 2.39 s
        let two = [(107.31, 1)];
        let (_, log) = elsewhere_busy(false, true, &two, Some(0.02), false, 108.18);
        assert!(log.len() == 1 && log[0].contains("SHOWN") && (2.2..2.5).contains(&after(&log[0])), "off: {log:?}");
        let (_, log) = elsewhere_busy(true, true, &two, Some(0.02), false, 108.18);
        assert!(log.is_empty(), "on: {log:?}");
        // the 24 walls on, off and on again inside a second
        let (_, log) = elsewhere(true, true, &[(106.46, 1), (107.01, 0), (107.46, 1)], Some(0.08), false);
        let ended: Vec<&String> = log.iter().filter(|l| l.contains(" after ")).collect();
        assert!(ended.iter().all(|l| after(l) < 0.6) && log.iter().filter(|l| l.contains("DESYNC")).count() == ended.iter().filter(|l| l.contains("SYNCED")).count(), "{log:?}");
    }

    #[test]
    fn r1058_a_thing_shown_late_in_another_cell_reads_late() {
        // shown 3 s late: before, SHOWN at the next digest of a cell that holds no word of it, while the player still saw it wrong
        let one = [(107.31, 0)];
        let (_, log) = elsewhere(false, true, &one, Some(3.0), false);
        assert!(log.iter().any(|l| l.contains("SHOWN") && after(l) < 2.0), "off: said to be shown: {log:?}");
        for stamps in [true, false] {
            let (_, log) = elsewhere(true, stamps, &one, Some(3.0), false);
            assert!(log[0].contains("DESYNC #2 enable 000E248E: shows 1, server 0") && log[0].contains("since 107.310"), "{log:?}");
            assert!(log.iter().filter(|l| l.contains(" after ")).all(|l| (2.95..3.4).contains(&after(l))) && log.last().unwrap().contains(" after "), "3 s late reads 3 s late: {log:?}");
        }
        // never put on
        let (t, log) = elsewhere(false, true, &one, None, false);
        assert!(t.wrong.is_empty() || log.iter().any(|l| l.contains("SHOWN")), "off: said to be shown: {log:?}");
        let (t, log) = elsewhere(true, true, &one, None, false);
        assert!(t.wrong.len() == 1 && !log.iter().any(|l| l.contains("SHOWN") || l.contains("SYNCED")), "open to the end: {log:?}");
        // it says nothing of that cell
        let (t, log) = elsewhere(true, true, &one, Some(0.08), true);
        assert!(t.wrong.len() == 1 && log.len() == 1 && log[0].contains("shows no answer, server 0 since 107.310"), "silence is no proof: {log:?}");
    }

    #[test]
    fn r1050_the_stamps_wire() {
        let p = format!("{CELL:08X} enable:FD00007C=0/0 door:000000D9=1/1 ~enable:FD00007C@32.563,32.356,1,32.356 ~door:000000D9@2.000,-,-,- ~door:D8@x,1,1,1 ~door:D7@1,2");
        assert_eq!(parse_dv(&p).unwrap().1.len(), 2, "a server without this reads the entries as ever");
        let s = parse_stamps(&p);
        assert_eq!(s.len(), 2, "{s:?}");
        assert_eq!(s[&("enable".to_string(), PRIEST)], Stamp { first: 32.563, other: Some((32.356, Some(1))), run: Some(32.356) });
        assert_eq!(s[&("door".to_string(), 0xD9)], Stamp { first: 2.0, other: None, run: None });
        assert_eq!(parse_stamps(&format!("{CELL:08X} ~enable:000000E1@3,2,x,1"))[&("enable".to_string(), 0xE1)].other, Some((2.0, Some(NOBODY))));
        assert_eq!(parse_stamps(&format!("{CELL:08X} ~enable:000000E1@3,2,-,1"))[&("enable".to_string(), 0xE1)].other, Some((2.0, None)));
    }

    /// The load window. stall-mq101-368-soldiers, 26 Dec, #3: rejoined the fresh server in the last run's world at 0.3 s, no body there for a character
    /// of this run's, its save loaded at 7.9 s. Compared from then on: still nobody there is a desync, from the moment it was in the world.
    #[test]
    fn r1050_a_game_is_compared_from_the_moment_it_is_in_the_servers_world() {
        let run = |on: bool, body_at: f64| {
            let mut p = own_world();
            p.set_authority("enable", HEADSMAN, 1, 0.1, CELL, 0);
            p.take_changes();
            let mut t = Tracker { unresolved_on: true, cast_on: true, ask_explained: true, span_on: true, stamps_on: true, in_world_on: on, ..Default::default() };
            t.joined(3, true, 0.3);
            let mut now = 0.4;
            while now < 16.0 {
                if now > 7.9 && t.outside().contains(&3) {
                    t.entered(3, 7.9);
                }
                if !(3.8..7.5).contains(&now) { // (its loading screen)
                    let here = now >= body_at;
                    let shows: &[(&str, u32, i32)] = if here { &[("enable", HEADSMAN, 1)] } else { &[] };
                    // (the old world is another cell)
                    t.on_dig(3, &dig_in(&p, 1, &[(CELL, shows)]), now, &mut p);
                    for _ in t.drain_asks(now, &p) {
                        t.on_dv(3, &format!("{CELL:08X} enable:{HEADSMAN:08X}={}/1", if here { "1" } else { "x" }), now, &mut p);
                    }
                }
                now += 0.5;
            }
            t.log
        };
        let took = |log: &[String]| -> Vec<f64> { log.iter().filter(|l| l.contains(" SYNCED #3")).map(|l| l.split(" after ").nth(1).unwrap().split(' ').next().unwrap().parse().unwrap()).collect() };
        let off = run(false, 7.9);
        assert!(took(&off)[0] > 7.0, "off: the old world's screen is held against the game: {off:?}");
        let on = run(true, 7.9);
        assert!(on.len() == 1 && on[0].contains("INWORLD #3 after 7.60 s"), "{on:?}");
        let real = run(true, 12.0);
        assert!((3.9..=4.6).contains(&took(&real)[0]), "still nobody there 4 s into the world: a desync, from its start: {real:?}");
    }

    /// (r1121) probe-r891-idle-marker on 460b, 24 Dec, #2, a new game: its loading screen goes, it digests once in the world, then its own character
    /// creation (RaceSex Menu, which pauses the game) is up for 9.6 s. The cart's horse leaves its box behind that menu and the server's script
    /// enables 000B8EE1. `~load@` tells the loading screen only: a game that is silent behind that menu is late by all of it (desync_bar.py fails
    /// it past 1.5 s). `held`: the same fact set after the menu.
    #[test]
    fn r1121_a_change_behind_character_creation_is_shown_late() {
        const BOX_ON: u32 = 0xB_8EE1;
        let run = |held: bool| {
            let mut p = own_world();
            let mut t = Tracker { unresolved_on: true, cast_on: true, ask_due: true, ask_explained: true, explained_owed: true, span_on: true, stamps_on: true, in_world_on: true, came_in_on: true, elsewhere_on: true, ..Default::default() };
            t.joined(2, false, 60.0);
            t.on_dig(2, &dig_in(&p, 0, &[(CELL, &[])]), 72.0, &mut p); // (the main menu's last)
            t.entered(2, 75.4);
            t.on_dig(2, &(dig_in(&p, 0, &[(CELL, &[])]) + " ~load@72.900,75.350"), 75.5, &mut p);
            let at = if held { 85.6 } else { 75.645 };
            let mut set = false;
            let mut now = 75.55;
            while now < 90.0 {
                if !set && now >= at {
                    p.set_authority("enable", BOX_ON, 1, at, CELL, 0);
                    tell(&mut p, &mut t, at);
                    set = true;
                }
                if now > 85.15 { // (the menu went at 85.15: it applies and shows what it was told in its first frames)
                    let shows: &[(&str, u32, i32)] = if set && now > at + 0.05 { &[("enable", BOX_ON, 1)] } else { &[] };
                    t.on_dig(2, &dig_in(&p, shows.len() as u64, &[(CELL, shows)]), now, &mut p);
                }
                now += 0.1;
            }
            assert!(set);
            t.log
        };
        let late = |l: &[String]| l.iter().filter(|l| l.contains(" SHOWN #2 enable 000B8EE1 after ")).map(|l| l.rsplit(" after ").next().unwrap().split(' ').next().unwrap().parse::<f64>().unwrap()).collect::<Vec<_>>();
        let today = run(false);
        assert!(late(&today).len() == 1 && (9.0..10.0).contains(&late(&today)[0]), "{today:?}");
        assert!(late(&run(true)).iter().all(|s| *s < 0.5), "set after the menu: nothing late");
    }

    // ---- (r1056) the server's own spawns are compared: SK_SPAWNS_IN_DIGEST ------------------------------------------------------------

    const HROTHGAR: u32 = 0x8_7764;
    const PHANTOM: u32 = 0xFE00_0001;

    /// 467's stall-mq105-80-push, 26 Dec, on the server's clock: High Hrothgar holds nothing the games digest until the first phantom falls. Each
    /// game kills its copy within 0.07 s of the word (`deathrelay:  (FF000EE1) died elsewhere: killed here (loaded); dead now: true`), digests at
    /// once and every 1.5 s, and answers what it is asked. `shows(game)`: its word for the phantom (`-`: build 467's, whatever was on its screen).
    fn push_trial(on: bool, shows: impl Fn(u16) -> &'static str, until: f64, mut then: impl FnMut(f64, &mut Pipe)) -> Tracker {
        let mut p = own_world();
        let mut t = Tracker { unresolved_on: true, cast_on: true, spawns_on: on, cell_silent_on: true, cell_off_on: true, ask_due: true, ask_explained: true, explained_owed: true, span_on: true, stamps_on: true, in_world_on: true, follow_on: true, ..Default::default() };
        for g in [1u16, 2, 3] {
            t.on_dig(g, &dig_in(&p, 0, &[(HROTHGAR, &[])]), 60.0, &mut p);
        }
        p.set_authority("death", PHANTOM, 1, 61.02, HROTHGAR, HROTHGAR);
        tell(&mut p, &mut t, 61.02);
        let mut now = 61.093;
        while now < until {
            then(now, &mut p);
            for g in [1u16, 2, 3] {
                let v = shows(g).parse().ok().map(|v: i32| ("death", PHANTOM, v));
                t.on_dig(g, &dig_in(&p, 1, &[(HROTHGAR, v.as_slice())]), now, &mut p);
            }
            for (g, q) in t.drain_asks(now, &p) {
                assert!(q.starts_with("00087764"), "{q}");
                let asked = if q.contains("death:FE000001") || shows(g).parse::<i32>().is_ok() { format!(" death:FE000001={}/1", shows(g)) } else { String::new() };
                t.on_dv(g, &format!("00087764{asked}"), now, &mut p);
            }
            now += 1.5;
        }
        t.drain_asks(until, &p);
        t
    }

    #[test]
    fn r1056_the_push_trials_fallen_phantom_is_compared_on_every_screen() {
        // build 467's games: the run's own line, word for word
        let old = push_trial(true, |_| "-", 76.111, |_, _| {});
        assert!(old.log.contains(&"76.111 DESYNC #1 cell 00087764: shows none of the 1 facts the server holds there (death FE000001) since 61.093: attached there, and never compared".to_string()), "{:?}", old.log);
        assert_eq!((old.stats.blank_cells, old.stats.unshown), (3, 3), "all three, and none was ever seen to show it");
        // the game says what it shows: compared at its first digest, shown in time, not a word
        let new = push_trial(true, |_| "1", 90.0, |_, _| {});
        assert!(new.log.is_empty(), "{:?}", new.log);
        assert_eq!((new.stats.blank_cells, new.stats.shown_fast, new.stats.unshown, new.stats.mismatched), (0, 3, 0, 0));
    }

    #[test]
    fn r1056_a_phantom_that_stands_or_is_gone_on_one_screen_is_a_desync_that_names_the_game() {
        for (word, said) in [("0", "shows 0, server 1"), ("x", "shows nobody, server 1")] {
            let t = push_trial(true, |g| if g == 2 { word } else { "1" }, 70.0, |_, _| {});
            let d: Vec<&String> = t.log.iter().filter(|l| l.contains(" DESYNC ")).collect();
            assert!(d.len() == 1 && d[0].contains(&format!("DESYNC #2 death FE000001: {said}")) && !d[0].contains("missing rule"), "{word}: {:?}", t.log);
            assert!(t.wrong.len() == 1, "and it stays wrong");
            // off: nothing it says of it is read, and the cell is as silent as on 467 (the bar is no looser)
            let off = push_trial(false, |g| if g == 2 { word } else { "1" }, 80.0, |_, _| {});
            assert!(!off.log.iter().any(|l| l.contains("death FE000001: shows")), "{:?}", off.log);
        }
        let off = push_trial(false, |_| "x", 80.0, |_, _| {});
        assert_eq!(off.log.iter().filter(|l| l.contains("attached there, and never compared")).count(), 3, "{:?}", off.log);
    }

    /// The server takes a spawn away for good (a conjured creature, dead and faded): no game has it, and no cell owes it.
    #[test]
    fn r1056_a_body_the_server_took_away_is_owed_to_no_screen() {
        let gone = std::cell::Cell::new(false);
        let away = |now: f64, p: &mut Pipe| {
            if now > 65.0 && !gone.replace(true) {
                let l = crate::storyfacts::taken_away(p, PHANTOM).expect("its death was filed in the cell");
                assert_eq!(l, "spawn FE000001 is taken out of every game: 1 facts of it filed nowhere (SK_SPAWNS_IN_DIGEST)");
                assert_eq!(p.fact("death", PHANTOM).map(|f| f.0), Some(1), "it is dead all the same");
                assert!(crate::storyfacts::taken_away(p, PHANTOM).is_none(), "once");
            }
        };
        let t = push_trial(true, |_| if gone.get() { "x" } else { "1" }, 90.0, away);
        assert!(gone.get() && t.log.is_empty() && t.stats.blank_cells == 0, "{:?}", t.log);
        // without the server's word on it, the same screens are wrong for ever (what the filing is for)
        let n = std::cell::Cell::new(0);
        let t = push_trial(true, |_| if n.get() > 3 { "x" } else { "1" }, 90.0, |_, _| n.set(n.get() + 1));
        assert_eq!(t.log.iter().filter(|l| l.contains("DESYNC") && l.contains("death FE000001: shows nobody, server 1")).count(), 3, "{:?}", t.log);
    }

    /// The question was on its way when the server took it away: the answer `x` is what the server has now.
    #[test]
    fn r1056_an_answer_that_crosses_the_despawn_is_no_desync() {
        let mut p = own_world();
        p.set_authority("death", PHANTOM, 1, 2.0, HROTHGAR, HROTHGAR);
        let mut t = Tracker { spawns_on: true, unresolved_on: true, ..Default::default() };
        t.on_dig(1, &dig_in(&p, 1, &[(HROTHGAR, &[])]), 2.5, &mut p);
        assert_eq!(t.drain_asks(2.5, &p).len(), 1);
        crate::storyfacts::taken_away(&mut p, PHANTOM).unwrap();
        t.on_dv(1, "00087764 death:FE000001=x/1", 2.6, &mut p);
        assert!(t.log.is_empty(), "{:?}", t.log);
        // (a placed thing and a quest's created character are no spawns)
        p.set_authority("death", GUARD, 1, 3.0, HROTHGAR, HROTHGAR);
        assert!(crate::storyfacts::taken_away(&mut p, GUARD).is_none() && crate::storyfacts::taken_away(&mut p, HEADSMAN).is_none());
    }
}
