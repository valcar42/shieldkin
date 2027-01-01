//! Divergence detection: one game's world quietly differing from the server's. Each game reports the story's
//! state in its own world every 1.5 s (kWorldState: the references the story has touched, the doors and activators
//! near its player, the running quests' stages, its player's controls); each report is compared with the server's
//! ledger where it has a fact, else with what most games show (`reference`; 2026-11-07: no game is the reference, the
//! world host's included). A difference that lasts longer than the grace period is a divergence, logged once when it starts and once
//! when it clears. (The tower wall open only where Alduin really perched, doors open in one game and shut in
//! another: found many minutes later when a bot got stuck, before this.)
//!
//! What may differ: each player's own position and seat (never reported), anything only one of the two games has
//! (a reference in memory in one, a door near one player only), a pose or position while it is still moving (an
//! animation mid-play, a cart on its way), the health of a player, a trigger volume (it fires, and a set-stage
//! trigger disables itself, in the game where someone walked in: the stage reaches everyone through the server),
//! where a body lies (each game's physics drops it), the POV-switch control (VR has only first person; the host's
//! own race menu leaves it off), and the quests a game's story manager starts (radiant: it fills their aliases from
//! that game's own event, so no other game can start them from a stage; m6d: the host's Companions quests CR01-08).

use crate::net::{world_flag as f, WorldRef, WorldState};
use std::collections::{BTreeMap, BTreeSet};

/// What a difference is about.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum Subject {
    Ref(u32),
    Quest(u32),
    Player, // the reporting game's own player (its controls, compared with the host's player)
}

/// One field that differs between the host's world and a game's.
#[derive(Clone, Debug, PartialEq)]
pub struct Diff {
    pub subject: Subject,
    pub field: &'static str,
    pub host: String,
    pub client: String,
}

/// A game's latest report, with which of its references moved since its report before (positions of moving
/// things aren't compared: they're expected to be at different points of the same path for a moment).
#[derive(Clone, Debug, Default)]
pub struct Report {
    pub state: WorldState,
    pub moving: BTreeSet<u32>,
}

impl Report {
    /// The next report from the same game.
    pub fn next(prev: Option<&Report>, state: WorldState) -> Report {
        let mut moving = BTreeSet::new();
        if let Some(p) = prev {
            let before: BTreeMap<u32, &WorldRef> = p.state.refs.iter().map(|r| (r.form, r)).collect();
            for r in &state.refs {
                if before.get(&r.form).is_some_and(|b| dist(b.pos, r.pos) > 1.0) {
                    moving.insert(r.form);
                }
            }
        }
        Report { state, moving }
    }
}

/// How far apart a reference may be in two games before it's a divergence (game units).
#[derive(Clone, Copy, Debug)]
pub struct Tolerance {
    pub pos: f32,
    pub actor_pos: f32, // NPCs follow their authority's game through interpolation
}

impl Default for Tolerance {
    fn default() -> Self {
        Tolerance { pos: 64.0, actor_pos: 256.0 }
    }
}

fn dist(a: [f32; 3], b: [f32; 3]) -> f32 {
    ((a[0] - b[0]).powi(2) + (a[1] - b[1]).powi(2) + (a[2] - b[2]).powi(2)).sqrt()
}

fn open_text(o: u8) -> Option<&'static str> {
    match o {
        1 | 2 => Some("open"), // opening: it's on its way (a still-opening one has the grace period to finish)
        3 | 4 => Some("closed"),
        _ => None,
    }
}

const CONTROLS: [&str; 8] = ["move", "look", "fight", "activate", "jump", "sneak", "menu", "pov"];
const POV: u8 = 1 << 7;

/// The controls groups enabled, by name ("none" if none).
pub fn controls_text(c: u8) -> String {
    let on: Vec<&str> = CONTROLS.iter().enumerate().filter(|(k, _)| c & (1 << k) != 0).map(|(_, n)| *n).collect();
    if on.is_empty() { "none".into() } else { on.join(",") }
}

fn yes(b: bool, y: &str, n: &str) -> String {
    (if b { y } else { n }).to_string()
}

fn ref_diffs(h: &WorldRef, c: &WorldRef, h_moving: bool, c_moving: bool, same_frame: bool, tol: Tolerance, out: &mut Vec<Diff>) {
    let s = Subject::Ref(h.form);
    let mut d = |field: &'static str, host: String, client: String| out.push(Diff { subject: s, field, host, client });
    let (hf, cf) = (h.flags, c.flags);
    let flag = |x: u8, bit: u8| x & bit != 0;
    if flag(hf, f::DISABLED) != flag(cf, f::DISABLED) {
        d("enabled", yes(flag(hf, f::DISABLED), "disabled", "enabled"), yes(flag(cf, f::DISABLED), "disabled", "enabled"));
        return; // (the rest of a disabled reference isn't there to compare)
    }
    if flag(hf, f::DISABLED) {
        return;
    }
    let dead = flag(hf, f::DEAD) || flag(cf, f::DEAD);
    for (bit, field, y, n) in [(f::DESTROYED, "destroyed", "destroyed", "intact"), (f::DEAD, "dead", "dead", "alive"), (f::LOCKED, "locked", "locked", "unlocked")] {
        if flag(hf, bit) != flag(cf, bit) {
            d(field, yes(flag(hf, bit), y, n), yes(flag(cf, bit), y, n));
        }
    }
    if let (Some(ho), Some(co)) = (open_text(h.open), open_text(c.open)) {
        if ho != co {
            d("open", ho.into(), co.into());
        }
    }
    let loaded = flag(hf, f::LOADED) && flag(cf, f::LOADED);
    if loaded && h.pose != 0 && c.pose != 0 && h.pose != c.pose {
        d("pose", format!("{:08X}", h.pose), format!("{:08X}", c.pose));
    }
    if loaded && !dead && flag(hf, f::ACTOR) && flag(cf, f::ACTOR) && h.furniture != c.furniture {
        let t = |x: u32| if x == 0 { "none".to_string() } else { format!("{x:08X}") };
        d("furniture", t(h.furniture), t(c.furniture));
    }
    let limit = if flag(hf, f::ACTOR) || flag(cf, f::ACTOR) { tol.actor_pos } else { tol.pos };
    // (Unloaded, a copy is wherever its game last left it: m6e's Elenwen and Tullius in the extras' Helgen while
    // their players were still at the cart road. One the authority has near a player is fetched: Npcs.cpp.)
    // (Positions are in the coordinates of a worldspace or of an interior cell, and an interior reuses them: with the
    // two players in different spaces, a copy loaded in each game sits in that game's own space, so the two numbers
    // are not in one frame: qMQ203ay/ayy, Esbern (-130400,5408,-8096) against (128824,-2272,2944).)
    if loaded && !dead && !h_moving && !c_moving && same_frame && dist(h.pos, c.pos) > limit {
        let p = |v: [f32; 3]| format!("({:.0},{:.0},{:.0})", v[0], v[1], v[2]);
        d("position", p(h.pos), p(c.pos));
    }
}

/// The server's facts about one reference (the state pipeline's ledger, statepipe.rs): `None` where it has none.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Facts {
    pub open: Option<bool>,
    pub locked: Option<bool>,
    pub enabled: Option<bool>,
    pub dead: Option<bool>,
    pub furniture: Option<u32>,
}

/// The value most of `vals` hold (more than half of them), if any.
fn majority<T: PartialEq + Copy>(vals: &[T]) -> Option<T> {
    vals.iter().copied().find(|v| vals.iter().filter(|x| *x == v).count() * 2 > vals.len())
}

/// What a game's report is compared with (2026-11-07: no game is the reference, the host's included; "Aren't they ALL guests to the
/// server?"). Where the server's ledger has a fact (a door's open state, a lock, enabled, dead, an actor's furniture, a story quest's stage),
/// the ledger's value. Everything the server has no fact for (a pose, a position, a destroyed flag, the player's controls) is compared with
/// what MOST games show (`peers`: the other games' fresh reports): a value only one game of three has is that game's divergence; two games
/// that differ have no majority, and nothing is compared. With one game, only the ledger's facts are compared.
pub fn reference(own: &Report, peers: &[&Report], facts: &dyn Fn(u32) -> Facts, stages: &BTreeMap<u32, u16>, tol: Tolerance) -> Report {
    let mut r = own.clone();
    let mut all: Vec<&Report> = vec![own];
    all.extend(peers.iter().copied());
    r.state.controls = majority(&all.iter().map(|x| x.state.controls).collect::<Vec<_>>()).unwrap_or(own.state.controls);
    r.state.essential = majority(&all.iter().map(|x| x.state.essential).collect::<Vec<_>>()).unwrap_or(own.state.essential);
    let mut quests: BTreeMap<u32, u16> = own.state.quests.iter().copied().collect();
    quests.extend(stages.iter().map(|(&q, &s)| (q, s)));
    r.state.quests = quests.into_iter().collect();
    r.moving = peers.iter().flat_map(|p| p.moving.iter().copied()).collect();
    let maps: Vec<(u32, BTreeMap<u32, &WorldRef>)> = peers.iter().map(|p| (p.state.space, p.state.refs.iter().map(|x| (x.form, x)).collect())).collect();
    let space = own.state.space;
    for rr in r.state.refs.iter_mut() {
        let mine = rr.clone();
        let mut vals: Vec<&WorldRef> = vec![&mine];
        let mut framed: Vec<&WorldRef> = vec![&mine];
        for (sp, m) in &maps {
            if let Some(x) = m.get(&mine.form) {
                vals.push(x);
                if *sp == 0 || space == 0 || *sp == space {
                    framed.push(x);
                }
            }
        }
        for bit in [f::DESTROYED, f::LOCKED, f::DEAD, f::DISABLED] {
            if let Some(on) = majority(&vals.iter().map(|x| x.flags & bit != 0).collect::<Vec<_>>()) {
                rr.flags = if on { rr.flags | bit } else { rr.flags & !bit };
            }
        }
        if let Some(o) = majority(&vals.iter().filter_map(|x| open_text(x.open)).collect::<Vec<_>>()) {
            if open_text(mine.open).is_some() && open_text(mine.open) != Some(o) {
                rr.open = if o == "open" { 1 } else { 3 };
            }
        }
        let loaded: Vec<&WorldRef> = vals.iter().copied().filter(|x| x.flags & f::LOADED != 0).collect();
        // (mq-run round 372) A pose is compared among the games in this game's space only, as positions are (`framed`): a game in another
        // interior may still carry the reference as loaded (the engine keeps the interior it left buffered) with the pose it had when that
        // player left, and nothing is drawn there (sc-act2-script-away: gate 000F823B, Bjorn away while the party opened it).
        if let Some(p) = majority(&framed.iter().filter(|x| x.flags & f::LOADED != 0 && x.pose != 0).map(|x| x.pose).collect::<Vec<_>>()) {
            if mine.pose != 0 {
                rr.pose = p;
            }
        }
        if let Some(fu) = majority(&loaded.iter().filter(|x| x.flags & f::ACTOR != 0).map(|x| x.furniture).collect::<Vec<_>>()) {
            rr.furniture = fu;
        }
        let limit = if mine.flags & f::ACTOR != 0 { tol.actor_pos } else { tol.pos };
        let near = |a: [f32; 3]| framed.iter().filter(|x| dist(x.pos, a) <= limit).count();
        if let Some(best) = framed.iter().map(|x| x.pos).max_by_key(|&p| near(p)) {
            if near(best) * 2 > framed.len() && dist(best, mine.pos) > limit {
                rr.pos = best;
            }
        }
        let fa = facts(mine.form);
        if let Some(o) = fa.open {
            rr.open = if o { 1 } else { 3 };
        }
        for (v, bit) in [(fa.locked, f::LOCKED), (fa.dead, f::DEAD), (fa.enabled.map(|e| !e), f::DISABLED)] {
            if let Some(on) = v {
                rr.flags = if on { rr.flags | bit } else { rr.flags & !bit };
            }
        }
        if let (Some(fu), true) = (fa.furniture, mine.flags & f::ACTOR != 0) {
            rr.furniture = fu;
        }
    }
    r
}

/// Where a difference's reference value came from: `server` (the ledger has a fact of it) or `most` (what most games show).
pub fn source(d: &Diff, facts: &dyn Fn(u32) -> Facts, stages: &BTreeMap<u32, u16>) -> &'static str {
    let fa = match d.subject {
        Subject::Ref(r) => facts(r),
        Subject::Quest(q) => return if stages.contains_key(&q) { "server" } else { "most" },
        Subject::Player => return "most",
    };
    let has = match d.field {
        "open" => fa.open.is_some(),
        "locked" => fa.locked.is_some(),
        "dead" => fa.dead.is_some(),
        "enabled" => fa.enabled.is_some(),
        "furniture" => fa.furniture.is_some(),
        _ => false,
    };
    if has { "server" } else { "most" }
}

/// Every difference between the reference (`reference`: the server's ledger, else most games) and a game's report. `story` holds
/// the quests the server runs (only theirs are compared: other quests are each game's own, tutorials and the like).
pub fn diff(host: &Report, client: &Report, story: &BTreeSet<u32>, tol: Tolerance) -> Vec<Diff> {
    diff_with(host, client, story, tol, Downed::default())
}

/// Which of the two players the server has downed (bleeding out: the engine takes their activate and jump controls).
#[derive(Clone, Copy, Debug, Default)]
pub struct Downed {
    pub host: bool,
    pub client: bool,
}

const ACTIVATE_JUMP: u8 = (1 << 3) | (1 << 4);

/// `diff`, knowing who is downed. Controls are each player's own: a downed player has no activate or jump, which the
/// other players' games rightly still have (qMQ204ay/ayy: 44 of 44 controls divergences were the one player down).
pub fn diff_with(host: &Report, client: &Report, story: &BTreeSet<u32>, tol: Tolerance, down: Downed) -> Vec<Diff> {
    let mut out = Vec::new();
    // Positions mean something only in one space: unknown (0) is taken as the same, as before.
    let (hs, cs) = (host.state.space, client.state.space);
    let same_frame = hs == 0 || cs == 0 || hs == cs;
    let theirs: BTreeMap<u32, &WorldRef> = client.state.refs.iter().map(|r| (r.form, r)).collect();
    for h in host.state.refs.iter().filter(|r| r.flags & f::TRIGGER == 0) {
        if let Some(c) = theirs.get(&h.form).filter(|c| c.flags & f::TRIGGER == 0) {
            ref_diffs(h, c, host.moving.contains(&h.form), client.moving.contains(&h.form), same_frame, tol, &mut out);
        }
    }
    let (hq, cq): (BTreeMap<u32, u16>, BTreeMap<u32, u16>) = (host.state.quests.iter().copied().collect(), client.state.quests.iter().copied().collect());
    for &q in story {
        let text = |s: Option<&u16>| s.map_or("not running".to_string(), |s| s.to_string());
        let (h, c) = (hq.get(&q), cq.get(&q));
        if h != c {
            out.push(Diff { subject: Subject::Quest(q), field: "stage", host: text(h), client: text(c) });
        }
    }
    let skip = POV | if down.host || down.client { ACTIVATE_JUMP } else { 0 };
    let (hc, cc) = (host.state.controls & !skip, client.state.controls & !skip);
    if hc != cc {
        out.push(Diff { subject: Subject::Player, field: "controls", host: controls_text(hc), client: controls_text(cc) });
    }
    if host.state.essential != client.state.essential {
        let t = |e: bool| yes(e, "essential", "mortal");
        out.push(Diff { subject: Subject::Player, field: "essential", host: t(host.state.essential), client: t(client.state.essential) });
    }
    out
}

/// A divergence starting (it outlasted the grace period) or clearing.
#[derive(Clone, Debug, PartialEq)]
pub enum Change {
    Started { client: u16, diff: Diff, since: f64 },
    Cleared { client: u16, diff: Diff, lasted: f64, why: &'static str }, // diff: the values when last seen
}

struct Track {
    since: f64,
    logged: bool,
    last: Diff,
}

/// How long a game may go without a report before the time it was silent stops counting towards a difference
/// (it was paused: its player's own race menu held Bjorn's game 14 s in m6d, then three things it had not yet
/// caught up on were logged at once and matched 1.5 s later). Three report intervals.
const SILENT: f64 = 4.5;

/// --door-facts: how long a door's open/closed difference must last before it is logged and reconciled (two 1.5 s reports).
pub const DOOR_GRACE: f64 = 3.0;

/// Differences seen per game, until they clear or outlast the grace period.
pub struct Detector {
    pub grace: f64,
    /// (--door-facts) a shorter grace for the `open` field of doors: a swing takes under two report intervals, so a door that still
    /// differs after `DOOR_GRACE` is a difference, not a swing in progress.
    pub open_grace: Option<f64>,
    tracks: BTreeMap<(u16, Subject, &'static str), Track>,
    seen_at: BTreeMap<u16, f64>, // each game's last comparison
    pub started: u64,
    pub cleared: u64,
}

impl Detector {
    pub fn new(grace: f64) -> Detector {
        Detector { grace, open_grace: None, tracks: BTreeMap::new(), seen_at: BTreeMap::new(), started: 0, cleared: 0 }
    }

    /// A game's differences from the host right now (everything not in `diffs` matches again). A difference
    /// that changes value (a stage further on in both, another furniture) starts its grace period again: each
    /// step of a story that moves faster than the reports is a new difference, not an old one lasting.
    /// (A position isn't: something left behind is seen at a new place every report.)
    pub fn observe(&mut self, client: u16, now: f64, diffs: Vec<Diff>) -> Vec<Change> {
        let mut out = Vec::new();
        let mut seen = BTreeSet::new();
        let silent = self.seen_at.insert(client, now).is_some_and(|t| now - t > SILENT);
        for d in diffs {
            let key = (client, d.subject, d.field);
            seen.insert(key);
            let t = self.tracks.entry(key).or_insert_with(|| Track { since: now, logged: false, last: d.clone() });
            if !t.logged && (silent || (d.field != "position" && (t.last.host != d.host || t.last.client != d.client))) {
                t.since = now;
            }
            t.last = d;
            let grace = if t.last.field == "open" { self.open_grace.unwrap_or(self.grace) } else { self.grace };
            if !t.logged && now - t.since >= grace {
                t.logged = true;
                self.started += 1;
                out.push(Change::Started { client, diff: t.last.clone(), since: t.since });
            }
        }
        let gone: Vec<_> = self.tracks.keys().filter(|k| k.0 == client && !seen.contains(*k)).copied().collect();
        for k in gone {
            out.extend(self.clear(k, now, "matches again"));
        }
        out
    }

    /// A game left (or the host changed): its open divergences clear.
    pub fn forget(&mut self, client: Option<u16>, now: f64, why: &'static str) -> Vec<Change> {
        let keys: Vec<_> = self.tracks.keys().filter(|k| client.is_none_or(|c| k.0 == c)).copied().collect();
        keys.into_iter().filter_map(|k| self.clear(k, now, why)).collect()
    }

    fn clear(&mut self, key: (u16, Subject, &'static str), now: f64, why: &'static str) -> Option<Change> {
        let t = self.tracks.remove(&key)?;
        t.logged.then(|| {
            self.cleared += 1;
            Change::Cleared { client: key.0, diff: t.last, lasted: now - t.since, why }
        })
    }

    /// Whether this difference has outlasted the grace period and is open now.
    pub fn is_open(&self, client: u16, subject: Subject, field: &'static str) -> bool {
        self.tracks.get(&(client, subject, field)).is_some_and(|t| t.logged)
    }

    /// Divergences still open: (client, subject, field, since).
    pub fn open(&self) -> Vec<(u16, Subject, &'static str, f64)> {
        self.tracks.iter().filter(|(_, t)| t.logged).map(|(k, t)| (k.0, k.1, k.2, t.since)).collect()
    }
}

/// What the server does about a divergence on a reference the story touched: tell the diverged game the host's state.
#[derive(Clone, Debug, PartialEq)]
pub enum Fix {
    /// Engine calls for the diverged game only: (native, target, args). Unlock comes before open.
    Calls(Vec<(&'static str, u32, Vec<crate::net::CmdArg>)>),
    /// Nothing to send, and why (logged).
    Skip(&'static str),
}

/// The fix for one difference on a reference: the host's state is the world's (the story's outcome ran there), so the
/// diverged game is told to match it. Doors: lock / open to match. An actor dead in the diverged game only is
/// resurrected there, even where that game is the NPC's owner (a story-touched NPC must live: the Story Guardian's rule,
/// and a death reported by an owner never reaches a host that has the actor unloaded); dead on the host only, it is killed.
/// Everything else (positions, poses, furniture, stages) has its own mechanism and is not touched here.
pub fn plan_fix(d: &Diff) -> Fix {
    use crate::net::CmdArg::{Bool, Form};
    let Subject::Ref(r) = d.subject else { return Fix::Skip("not a reference") };
    match d.field {
        "locked" => Fix::Calls(vec![("ObjectReference.Lock", r, vec![Bool(d.host == "locked"), Bool(false)])]),
        "open" => {
            let mut v = Vec::new();
            if d.host == "open" {
                v.push(("ObjectReference.Lock", r, vec![Bool(false), Bool(false)])); // (a locked door doesn't open for SetOpen)
            }
            v.push(("ObjectReference.SetOpen", r, vec![Bool(d.host == "open")]));
            Fix::Calls(v)
        }
        "dead" if d.host == "alive" => Fix::Calls(vec![("Actor.Resurrect", r, vec![])]),
        "dead" => Fix::Calls(vec![("Actor.Kill", r, vec![Form(0, "Actor".into())])]),
        _ => Fix::Skip("no reconciliation for this field"),
    }
}

/// The loop guard: a fix is sent at most `MAX_TRIES` times per game, reference and field, `RETRY` seconds apart, and
/// then given up on (logged once) until the difference clears. A game that undoes the fix every time (a script of its
/// own, a bot) cannot make the server and the game fight forever.
pub struct Reconciler {
    tries: BTreeMap<(u16, Subject, &'static str), (u32, f64)>,
    pub sent: u64,
    pub gave_up: u64,
}

pub const MAX_TRIES: u32 = 3;
pub const RETRY: f64 = 15.0;

#[derive(Clone, Debug, PartialEq)]
pub enum Attempt {
    Send(u32), // the nth try
    Wait,      // too soon after the last
    GiveUp,    // the limit has just been reached (once)
    Over,      // already given up
}

impl Reconciler {
    pub fn new() -> Reconciler {
        Reconciler { tries: BTreeMap::new(), sent: 0, gave_up: 0 }
    }

    /// Whether to send a fix now for a divergence that is open.
    pub fn attempt(&mut self, client: u16, subject: Subject, field: &'static str, now: f64) -> Attempt {
        let e = self.tries.entry((client, subject, field)).or_insert((0, f64::NEG_INFINITY));
        if e.0 > MAX_TRIES {
            return Attempt::Over;
        }
        if now - e.1 < RETRY {
            return Attempt::Wait;
        }
        if e.0 == MAX_TRIES {
            e.0 += 1;
            self.gave_up += 1;
            return Attempt::GiveUp;
        }
        *e = (e.0 + 1, now);
        self.sent += 1;
        Attempt::Send(e.0)
    }

    /// The difference cleared (or the game left): its count starts over.
    pub fn cleared(&mut self, client: u16, subject: Subject, field: &'static str) {
        self.tries.remove(&(client, subject, field));
    }

    pub fn forget(&mut self, client: Option<u16>) {
        self.tries.retain(|k, _| client.is_some_and(|c| k.0 != c));
    }
}

impl Default for Reconciler {
    fn default() -> Self {
        Self::new()
    }
}

/// A divergence.log line: `<t> DIVERGED|CLEARED <player> <subject> <field> <by>=<v> <player>=<v> ...` (`by`: `server`, the ledger's fact, or `most`, what most games show). `who` names
/// the game, `what` the subject (with its editor id or name), `last` the story's last command about it.
pub fn line(t: f64, c: &Change, who: &str, what: &str, last: &str, by: &str) -> String {
    match c {
        Change::Started { diff, since, .. } => {
            format!("{t:.3} DIVERGED {who} {what} {}: {by}={} {who}={} (since {since:.1}); last story command: {last}", diff.field, diff.host, diff.client)
        }
        Change::Cleared { diff, lasted, why, .. } => {
            format!("{t:.3} CLEARED {who} {what} {} after {lasted:.1} s ({why}; was {by}={} {who}={})", diff.field, diff.host, diff.client)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const WALL: u32 = 0x0006CF54;
    const DOOR: u32 = 0x0001F1E5;
    const MQ101: u32 = 0x0003372B;

    fn wall(pose: u32) -> WorldRef {
        WorldRef { form: WALL, flags: f::LOADED, pose, pos: [14990.0, -83300.0, 9000.0], ..Default::default() }
    }

    fn door(open: u8, flags: u8) -> WorldRef {
        WorldRef { form: DOOR, flags: f::LOADED | flags, open, pos: [100.0, 200.0, 300.0], ..Default::default() }
    }

    fn report(refs: Vec<WorldRef>, quests: Vec<(u32, u16)>, controls: u8) -> Report {
        Report { state: WorldState { refs, quests, controls, essential: true, health: 1.0, ..Default::default() }, moving: BTreeSet::new() }
    }

    fn story() -> BTreeSet<u32> {
        [MQ101].into()
    }

    #[test]
    fn says_which_field_differs() {
        let host = report(vec![wall(0xAAAA0001), door(1, 0)], vec![(MQ101, 150)], 0xFF);
        let same = diff(&host, &host.clone(), &story(), Tolerance::default());
        assert!(same.is_empty(), "{same:?}");
        let extra = report(vec![wall(0xBBBB0002), door(3, 0)], vec![(MQ101, 140)], 0xFF & !1);
        let d = diff(&host, &extra, &story(), Tolerance::default());
        let fields: Vec<(Subject, &str)> = d.iter().map(|d| (d.subject, d.field)).collect();
        assert_eq!(fields, vec![(Subject::Ref(WALL), "pose"), (Subject::Ref(DOOR), "open"), (Subject::Quest(MQ101), "stage"), (Subject::Player, "controls")]);
        assert_eq!((d[1].host.as_str(), d[1].client.as_str()), ("open", "closed"));
        assert_eq!((d[2].host.as_str(), d[2].client.as_str()), ("150", "140"));
        assert_eq!(d[3].client, "look,fight,activate,jump,sneak,menu", "the move group is off (and POV isn't compared)");
        assert!(diff(&host, &report(vec![wall(0xAAAA0001), door(1, 0)], vec![(MQ101, 150)], 0x7F), &story(), Tolerance::default()).is_empty(), "POV only");
    }

    /// (r960) A game reports the quests that run in it at stage 0 too, so "running at 0" and "not running" are two answers, each compared.
    #[test]
    fn a_quest_running_at_stage_0_is_compared_and_a_stopped_one_is_not_running() {
        let stages: BTreeMap<u32, u16> = [(MQ101, 0)].into();
        let against = |own: &Report| diff(&reference(own, &[], &|_| Facts::default(), &stages, Tolerance::default()), own, &story(), Tolerance::default());
        assert!(against(&report(vec![], vec![(MQ101, 0)], 0)).is_empty(), "both run it at 0");
        let d = against(&report(vec![], vec![], 0));
        assert_eq!((d[0].field, d[0].host.as_str(), d[0].client.as_str()), ("stage", "0", "not running"), "a real one: the server runs it, the game does not");
        // the server holds it stopped (its view leaves it out, main.rs): a game still running it diverges at any stage, one that stopped it does not
        let stopped = report(vec![], vec![], 0);
        for stage in [0, 1000] {
            let d = diff(&stopped, &report(vec![], vec![(MQ101, stage)], 0), &story(), Tolerance::default());
            assert_eq!((d[0].host.as_str(), d[0].client.as_str()), ("not running", stage.to_string().as_str()));
        }
        assert!(diff(&stopped, &stopped.clone(), &story(), Tolerance::default()).is_empty());
    }

    #[test]
    fn the_reference_is_the_ledger_then_most_games_and_never_one_game() {
        let none = |_: u32| Facts::default();
        let t = Tolerance::default();
        let st = story();
        let stages: BTreeMap<u32, u16> = [(MQ101, 150)].into();
        let (a, b, c) = (report(vec![door(1, 0)], vec![(MQ101, 150)], 0xFF), report(vec![door(1, 0)], vec![(MQ101, 150)], 0xFF), report(vec![door(3, 0)], vec![(MQ101, 150)], 0x7F & !1));
        // three games, one odd: the odd one diverges from most; the two agreeing do not
        let r = reference(&c, &[&a, &b], &none, &stages, t);
        let d = diff(&r, &c, &st, t);
        let fields: Vec<&str> = d.iter().map(|d| d.field).collect();
        assert_eq!(fields, vec!["open", "controls"], "{d:?}");
        assert_eq!(source(&d[0], &none, &stages), "most");
        assert!(diff(&reference(&a, &[&b, &c], &none, &stages, t), &a, &st, t).is_empty());
        // two games that differ: no majority, nothing without a fact is compared ...
        assert!(diff(&reference(&a, &[&c], &none, &stages, t), &a, &st, t).iter().all(|d| d.field != "open"));
        // ... but the ledger's fact is: the game that shows it shut diverges from the server, with one game or three
        let shut = |_: u32| Facts { open: Some(true), ..Default::default() };
        let d = diff(&reference(&c, &[], &shut, &stages, t), &c, &st, t);
        assert_eq!((d[0].field, d[0].host.as_str(), d[0].client.as_str()), ("open", "open", "closed"));
        assert_eq!(source(&d[0], &shut, &stages), "server");
        // the ledger outranks most games: all three show it closed, the ledger has it open: every one diverges (the server's model)
        let cs = [report(vec![door(3, 0)], vec![], 0), report(vec![door(3, 0)], vec![], 0)];
        assert_eq!(diff(&reference(&c, &[&cs[0], &cs[1]], &shut, &stages, t), &c, &st, t)[0].field, "open");
        // a story quest's stage is the server's quest ledger
        let behind = report(vec![], vec![(MQ101, 140)], 0xFF);
        let d = diff(&reference(&behind, &[], &none, &stages, t), &behind, &st, t);
        assert_eq!((d[0].field, d[0].host.as_str()), ("stage", "150"));
        assert_eq!(source(&d[0], &none, &stages), "server");
        // enabled, dead, locked and an actor's seat from the ledger
        let gone = |_: u32| Facts { enabled: Some(false), ..Default::default() };
        assert_eq!(diff(&reference(&a, &[], &gone, &stages, t), &a, &st, t)[0].field, "enabled");
    }

    #[test]
    fn triggers_and_bodies_are_each_games_own() {
        // A set-stage trigger disabled where it fired; a body that fell elsewhere and the furniture it left.
        let trig = |flags: u8| WorldRef { form: 0x000C1F83, flags: f::LOADED | f::TRIGGER | flags, pos: [1.0, 2.0, 3.0], ..Default::default() };
        let body = |x: f32, furniture: u32| WorldRef { form: 0x000F94A8, flags: f::LOADED | f::ACTOR | f::DEAD, pos: [x, 0.0, 0.0], furniture, ..Default::default() };
        let host = report(vec![trig(f::DISABLED), body(17400.0, 0x000AA7D2)], vec![], 0);
        let c = report(vec![trig(0), body(14376.0, 0)], vec![], 0);
        assert!(diff(&host, &c, &story(), Tolerance::default()).is_empty());
        // ... but dead in one game only is a divergence.
        let alive = report(vec![WorldRef { flags: f::LOADED | f::ACTOR, ..body(17400.0, 0) }], vec![], 0);
        assert_eq!(diff(&host, &alive, &story(), Tolerance::default())[0].field, "dead");
    }

    #[test]
    fn expected_differences_are_not_divergences() {
        let host = report(vec![wall(0xAAAA0001), door(2, 0)], vec![(MQ101, 150), (0x0001000A, 5)], 0xFF);
        // A pose still moving (0), a door still opening, a quest that's this game's own, a reference only one game
        // has, health: none of them count.
        let mut c = report(vec![wall(0), door(1, 0), WorldRef { form: 0x00099999, ..Default::default() }], vec![(MQ101, 150), (0x0001000A, 9)], 0xFF);
        c.state.health = 0.1;
        assert!(diff(&host, &c, &story(), Tolerance::default()).is_empty());
        // Unloaded 3D: no pose to compare.
        let unloaded = report(vec![WorldRef { flags: 0, ..wall(0xCCCC0003) }], vec![(MQ101, 150)], 0xFF);
        assert!(diff(&host, &unloaded, &story(), Tolerance::default()).is_empty());
        // A disabled reference differs only in that.
        let gone = report(vec![WorldRef { flags: f::DISABLED, ..wall(0) }], vec![(MQ101, 150)], 0xFF);
        let d = diff(&host, &gone, &story(), Tolerance::default());
        assert_eq!(d.len(), 1);
        assert_eq!((d[0].field, d[0].host.as_str(), d[0].client.as_str()), ("enabled", "enabled", "disabled"));
    }

    #[test]
    fn positions_count_once_things_stop() {
        let host = report(vec![door(0, 0)], vec![], 0);
        let host = report(vec![door(0, 0)], vec![], 0);
        let moved = |x: f32, flags: u8| report(vec![WorldRef { pos: [x, 200.0, 300.0], ..door(0, flags) }], vec![], 0);
        let unloaded = report(vec![WorldRef { flags: 0, pos: [400.0, 200.0, 300.0], ..door(0, 0) }], vec![], 0);
        assert!(diff(&host, &unloaded, &story(), Tolerance::default()).is_empty(), "not loaded there");
        let t = Tolerance::default();
        assert!(diff(&host, &moved(150.0, 0), &story(), t).is_empty(), "within 64 units");
        assert_eq!(diff(&host, &moved(400.0, 0), &story(), t)[0].field, "position");
        assert!(diff(&host, &moved(300.0, f::ACTOR), &story(), t).is_empty(), "an NPC may lag its authority");
        // Moving in this game (a cart on its way): not compared until it stops.
        let first = Report::next(None, moved(400.0, 0).state);
        let second = Report::next(Some(&first), moved(600.0, 0).state);
        assert!(second.moving.contains(&DOOR));
        assert!(diff(&host, &second, &story(), t).is_empty());
        let stopped = Report::next(Some(&second), moved(600.0, 0).state);
        assert_eq!(diff(&host, &stopped, &story(), t).len(), 1);
    }

    #[test]
    fn round372_a_pose_is_compared_among_the_games_in_one_space_only() {
        // sc-act2-script-away: two games in the keep show the gate open (one pose); the third is in another interior and still reports the
        // gate loaded with the pose it had when its player left.
        let none = |_: u32| Facts::default();
        let (t, st, stages) = (Tolerance::default(), story(), BTreeMap::new());
        let mut a = report(vec![wall(0xAAAA0001)], vec![], 0xFF);
        let mut b = a.clone();
        let mut away = report(vec![wall(0xBBBB0002)], vec![], 0xFF);
        // spaces unknown (0): compared as before
        assert_eq!(diff(&reference(&away, &[&a, &b], &none, &stages, t), &away, &st, t)[0].field, "pose");
        a.state.space = 0x5DE;
        b.state.space = 0x5DE;
        away.state.space = 0x7152;
        assert!(diff(&reference(&away, &[&a, &b], &none, &stages, t), &away, &st, t).is_empty(), "another space: its pose is not compared with theirs");
        assert!(diff(&reference(&a, &[&b, &away], &none, &stages, t), &a, &st, t).is_empty(), "nor theirs with its");
        // back in the keep with the old pose: a real difference again
        away.state.space = 0x5DE;
        assert_eq!(diff(&reference(&away, &[&a, &b], &none, &stages, t), &away, &st, t)[0].field, "pose");
        // one game there shows another pose than the other, the third away: no majority of the two, nothing compared
        let mut odd = report(vec![wall(0xCCCC0003)], vec![], 0xFF);
        odd.state.space = 0x5DE;
        away.state.space = 0x7152;
        assert!(diff(&reference(&odd, &[&a, &away], &none, &stages, t), &odd, &st, t).is_empty());
    }

    #[test]
    fn positions_in_different_spaces_are_not_compared() {
        let mut host = report(vec![WorldRef { form: 0x00019DFD, flags: f::LOADED | f::ACTOR, pos: [4200.0, 4312.0, 8424.0], ..Default::default() }], vec![], 0);
        let mut c = report(vec![WorldRef { form: 0x00019DFD, flags: f::LOADED | f::ACTOR, pos: [-131680.0, 5744.0, -7192.0], ..Default::default() }], vec![], 0);
        let t = Tolerance::default();
        assert_eq!(diff(&host, &c, &story(), t)[0].field, "position", "space unknown: compared as before");
        host.state.space = 0x3C;
        c.state.space = 0x3C;
        assert_eq!(diff(&host, &c, &story(), t)[0].field, "position", "one space: a real difference");
        c.state.space = 0x7152;
        assert!(diff(&host, &c, &story(), t).is_empty(), "two spaces: not one frame");
        // ... and everything else of the reference is still compared.
        c.state.refs[0].flags |= f::DEAD;
        assert_eq!(diff(&host, &c, &story(), t)[0].field, "dead");
    }

    #[test]
    fn a_downed_player_has_no_activate_or_jump_and_that_is_their_own() {
        let host = report(vec![], vec![], 0x7F);
        let bleeding = report(vec![], vec![], 0x7F & !((1 << 3) | (1 << 4)));
        let t = Tolerance::default();
        assert_eq!(diff(&host, &bleeding, &story(), t)[0].field, "controls", "nobody down: still a divergence");
        assert!(diff_with(&host, &bleeding, &story(), t, Downed { host: false, client: true }).is_empty(), "the game's player is down");
        assert!(diff_with(&bleeding, &host, &story(), t, Downed { host: true, client: false }).is_empty(), "the host's player is down");
        // The other groups are still compared while down.
        let moving_off = report(vec![], vec![], 0x7F & !((1 << 3) | (1 << 4) | 1));
        let d = diff_with(&host, &moving_off, &story(), t, Downed { host: false, client: true });
        assert_eq!(d[0].client, "look,fight,sneak,menu");
    }

    #[test]
    fn a_story_quest_missing_in_one_game_diverges() {
        let host = report(vec![], vec![(MQ101, 150)], 0);
        let d = diff(&host, &report(vec![], vec![], 0), &story(), Tolerance::default());
        assert_eq!((d[0].host.as_str(), d[0].client.as_str()), ("150", "not running"));
    }

    #[test]
    fn logs_once_after_the_grace_period_and_once_when_it_clears() {
        let mut det = Detector::new(3.0);
        let wall_diff = || Diff { subject: Subject::Ref(WALL), field: "pose", host: "AAAA0001".into(), client: "BBBB0002".into() };
        assert!(det.observe(2, 10.0, vec![wall_diff()]).is_empty(), "first seen");
        assert!(det.observe(2, 11.5, vec![wall_diff()]).is_empty(), "within the grace period");
        let c = det.observe(2, 13.0, vec![wall_diff()]);
        assert_eq!(c, vec![Change::Started { client: 2, diff: wall_diff(), since: 10.0 }]);
        assert!(det.observe(2, 14.5, vec![wall_diff()]).is_empty(), "logged once");
        assert!(det.observe(3, 14.6, vec![]).is_empty(), "another game's report doesn't clear it");
        assert_eq!(det.open().len(), 1);
        let c = det.observe(2, 16.0, vec![]);
        assert!(matches!(&c[..], [Change::Cleared { client: 2, lasted, why: "matches again", .. }] if (*lasted - 6.0).abs() < 1e-9));
        assert!(det.open().is_empty());
        assert_eq!((det.started, det.cleared), (1, 1));
    }

    #[test]
    fn door_facts_a_door_open_difference_is_logged_on_the_short_grace_and_others_keep_the_long_one() {
        let open = Diff { subject: Subject::Ref(DOOR), field: "open", host: "closed".into(), client: "open".into() };
        let locked = Diff { subject: Subject::Ref(DOOR), field: "locked", host: "locked".into(), client: "unlocked".into() };
        let mut det = Detector::new(6.0);
        det.open_grace = Some(DOOR_GRACE);
        assert!(det.observe(3, 10.0, vec![open.clone(), locked.clone()]).is_empty());
        let c = det.observe(3, 13.0, vec![open.clone(), locked.clone()]);
        assert_eq!(c, vec![Change::Started { client: 3, diff: open.clone(), since: 10.0 }], "the open difference after 3 s, the lock not yet");
        assert_eq!(det.observe(3, 16.0, vec![open.clone(), locked.clone()]).len(), 1, "the lock after 6 s");
        let mut slow = Detector::new(6.0); // (off: both wait 6 s, as qMQ301b's 7.9 s)
        slow.observe(3, 10.0, vec![open.clone()]);
        assert!(slow.observe(3, 13.0, vec![open.clone()]).is_empty());
    }

    #[test]
    fn time_a_game_was_silent_and_a_new_value_start_the_grace_period_again() {
        let mut det = Detector::new(3.0);
        let stage = |h: &str, c: &str| Diff { subject: Subject::Quest(MQ101), field: "stage", host: h.into(), client: c.into() };
        assert!(det.observe(2, 10.0, vec![stage("12", "0")]).is_empty());
        // Paused 14 s in its own race menu: what it hadn't caught up on yet is new.
        assert!(det.observe(2, 24.0, vec![stage("15", "12")]).is_empty(), "silent");
        assert!(det.observe(2, 25.5, vec![stage("20", "15")]).is_empty(), "a step further on in both");
        assert!(det.observe(2, 27.0, vec![stage("20", "15")]).is_empty());
        assert_eq!(det.observe(2, 28.5, vec![stage("20", "15")]).len(), 1, "the same step for 3 s");
        // Something left behind is seen at a new place every report: one difference.
        let pos = |x: i32| Diff { subject: Subject::Ref(DOOR), field: "position", host: format!("({x},0,0)"), client: "(0,0,0)".into() };
        assert!(det.observe(3, 10.0, vec![pos(100)]).is_empty());
        assert!(det.observe(3, 11.5, vec![pos(200)]).is_empty());
        assert_eq!(det.observe(3, 13.0, vec![pos(300)]).len(), 1);
    }

    #[test]
    fn a_blip_shorter_than_the_grace_period_is_never_logged() {
        let mut det = Detector::new(3.0);
        let d = Diff { subject: Subject::Ref(DOOR), field: "open", host: "open".into(), client: "closed".into() };
        assert!(det.observe(2, 1.0, vec![d.clone()]).is_empty());
        assert!(det.observe(2, 2.5, vec![]).is_empty(), "cleared before it counted: nothing to log");
        assert!(det.observe(2, 4.0, vec![d.clone()]).is_empty(), "a new difference starts its own grace period");
        assert!(det.observe(2, 5.5, vec![d.clone()]).is_empty());
        assert_eq!(det.observe(2, 7.0, vec![d]).len(), 1);
        let left = det.forget(Some(2), 8.0, "left");
        assert!(matches!(&left[..], [Change::Cleared { why: "left", .. }]));
        assert_eq!(det.started, 1);
    }

    #[test]
    fn log_lines_name_the_game_ref_field_values_and_last_command() {
        let c = Change::Started { client: 3, diff: Diff { subject: Subject::Ref(WALL), field: "pose", host: "AAAA0001".into(), client: "BBBB0002".into() }, since: 10.0 };
        let l = line(13.0, &c, "Freya(#3)", "ref 0006CF54 'DragonTowerHole01'", "12.000 Debug.SendAnimationEvent 0006CF54 'Open'", "server");
        assert_eq!(
            l,
            "13.000 DIVERGED Freya(#3) ref 0006CF54 'DragonTowerHole01' pose: server=AAAA0001 Freya(#3)=BBBB0002 (since 10.0); last story command: 12.000 Debug.SendAnimationEvent 0006CF54 'Open'"
        );
        let c = Change::Cleared { client: 3, diff: Diff { subject: Subject::Player, field: "controls", host: "move".into(), client: "none".into() }, lasted: 4.5, why: "matches again" };
        assert_eq!(line(20.0, &c, "Bjorn(#2)", "player", "-", "most"), "20.000 CLEARED Bjorn(#2) player controls after 4.5 s (matches again; was most=move Bjorn(#2)=none)");
    }

    #[test]
    fn fixes_tell_the_game_the_hosts_state() {
        let d = |field: &'static str, h: &str, c: &str| Diff { subject: Subject::Ref(DOOR), field, host: h.into(), client: c.into() };
        use crate::net::CmdArg::Bool;
        assert_eq!(plan_fix(&d("locked", "locked", "unlocked")), Fix::Calls(vec![("ObjectReference.Lock", DOOR, vec![Bool(true), Bool(false)])]));
        assert_eq!(plan_fix(&d("locked", "unlocked", "locked")), Fix::Calls(vec![("ObjectReference.Lock", DOOR, vec![Bool(false), Bool(false)])]));
        assert_eq!(plan_fix(&d("open", "closed", "open")), Fix::Calls(vec![("ObjectReference.SetOpen", DOOR, vec![Bool(false)])]));
        match plan_fix(&d("open", "open", "closed")) {
            Fix::Calls(c) => assert_eq!(c.iter().map(|x| x.0).collect::<Vec<_>>(), ["ObjectReference.Lock", "ObjectReference.SetOpen"], "unlock first"),
            f => panic!("{f:?}"),
        }
        assert_eq!(plan_fix(&d("dead", "alive", "dead")), Fix::Calls(vec![("Actor.Resurrect", DOOR, vec![])]));
        assert!(matches!(plan_fix(&d("dead", "dead", "alive")), Fix::Calls(c) if c[0].0 == "Actor.Kill"));
        assert!(matches!(plan_fix(&d("position", "a", "b")), Fix::Skip(_)));
        let q = Diff { subject: Subject::Quest(MQ101), field: "stage", host: "1".into(), client: "2".into() };
        assert!(matches!(plan_fix(&q), Fix::Skip(_)));
    }

    #[test]
    fn a_fix_the_game_keeps_undoing_is_given_up_on() {
        let mut r = Reconciler::new();
        let s = Subject::Ref(DOOR);
        assert_eq!(r.attempt(2, s, "locked", 100.0), Attempt::Send(1));
        assert_eq!(r.attempt(2, s, "locked", 105.0), Attempt::Wait);
        assert_eq!(r.attempt(2, s, "locked", 116.0), Attempt::Send(2));
        assert_eq!(r.attempt(3, s, "locked", 116.0), Attempt::Send(1), "another game has its own count");
        assert_eq!(r.attempt(2, s, "locked", 132.0), Attempt::Send(3));
        assert_eq!(r.attempt(2, s, "locked", 148.0), Attempt::GiveUp);
        assert_eq!(r.attempt(2, s, "locked", 200.0), Attempt::Over);
        assert_eq!((r.sent, r.gave_up), (4, 1));
        r.cleared(2, s, "locked");
        assert_eq!(r.attempt(2, s, "locked", 300.0), Attempt::Send(1), "cleared: starts over");
    }
}
