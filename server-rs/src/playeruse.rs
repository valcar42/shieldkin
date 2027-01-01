//! (r558) A player's use of a world activator is an INPUT to the server, never a game's result. Leg 03 on build 408 (r557): the party
//! turned Bleak Falls Barrow's pillars and pulled lever 000AA8C3 in their own games; with `Arbitration=0` no claim went out, so the
//! server's VM never heard a press, and the games' own "gate 0003B9F1 open" was refused (round 508 strict world rule): MQ103 stalled.
//!
//! The wire (delivery kind: **event**, one per press, reliable; the client's `[Experimental] PlayerUseInput`):
//!   game -> server  `shieldkin.use` / `press <boot> <seq> <form> <space>`  (hex form/space; `boot` the game's launch id, `seq` from 1)
//!   server -> game  `shieldkin.use` / `ack <boot> <seq> <verdict>`         (the presser alone; `ok`, `dup` or `no:<tag>`)
//! The server judges the press (exactly once per `(boot, seq)`, a placed reference in the presser's space within `USE_NEAR`, a rate
//! limit against a modified client), then runs the reference's OnActivate on its VM (`Story::activated`, the same entry the arbitration
//! grant uses). What that does (a pillar's face, a gate's open) goes to every game as the server's facts (`act2_flips` -> `vm_flip`),
//! replayed to a joiner. A player who leaves keeps their high water (a reconnect's resend is still a resend). Two players pressing the same lever in the same tick are two presses, run in arrival order: every game sees the
//! one result the VM reached. A repeat press by the same player 1.5 s later is a new press (the arbitration's 5 s `act` window is not
//! applied here: a pillar is turned by pressing it again).
//!
//! Switch `SK_PLAYER_USE_INPUT` (default on; 0: presses are logged and dropped, as before r558).

use std::collections::BTreeMap;

use crate::statepipe;
use crate::story::{Outcome, Story};

pub const NS: &str = "shieldkin.use";

/// Sustained presses per second a player may make, and the burst on top (a player mashing use is ~4/s; a pillar turn's animation ~1 s).
pub const RATE: f64 = 4.0;
pub const BURST: f64 = 8.0;

pub fn on() -> bool {
    std::env::var("SK_PLAYER_USE_INPUT").map_or(true, |v| v != "0")
}

/// (r941) How long a rotor turns after a press that ran. Its script is in state `busy` for its PlayAnimationAndWait and `busy`'s OnActivate
/// is empty; the server's VM gives that native no time, so the state was never held. A **stand-in**, as puzzles.rs TURN_SECS: the time is in
/// the pillar's animation (not exported). Kept at the low end (a second press 1.5 s later is a press, r558's rule).
pub const ROTOR_TURN: f64 = 1.0;

/// (r941, 22 Dec, the puzzles suite's double press) two players' presses on one pillar at the same moment turned it twice, 1 -> 3, where the
/// engine takes the first and ignores the other. `SK_ROTOR_BUSY=0`: both run, as before.
pub fn rotor_busy_on() -> bool {
    std::env::var("SK_ROTOR_BUSY").map_or(true, |v| v != "0")
}

/// (r1049) How long a gate moves after a press that moved it. The gate's script (default2StateActivator) is in state `busy` for its
/// PlayAnimationAndWait, and `busy`'s OnActivate moves nothing unless `bAllowInterrupt`; the server's VM gives that native no time, so the
/// state was never held. A **stand-in**, as `ROTOR_TURN`: the time is in the gate's animation (not exported). Kept at the same low end.
pub const GATE_MOVES: f64 = 1.0;

/// (r1049, 12-26) two players' pulls on a gate's chain at the same moment opened the gate and shut it, where the engine's gate takes the first
/// and ignores the other. `SK_GATE_BUSY=0`: both run, as before. Default on.
pub fn gate_busy_on() -> bool {
    std::env::var("SK_GATE_BUSY").map_or(true, |v| v != "0") // (r1049, 12-26)
}

/// (r1049) The gates a press on `form` moves and nothing else (`Model::over_gates`), none of which its script lets be interrupted; else none.
fn gates_of(story: &Story, form: u32) -> Vec<u32> {
    let m = story.model();
    if !m.over_gates(form) {
        return Vec::new();
    }
    let kids = story.activate_children_of(form);
    let interrupts = |k: u32| {
        let base = m.world.refs.get(&k).map_or(0, |x| x.base);
        [k, base].iter().filter_map(|f| m.world.props.get(f)).flat_map(|p| p.values()).find_map(|q| q.get("ballowinterrupt")).is_some_and(|v| v.truthy())
    };
    if kids.iter().any(|&k| interrupts(k)) {
        return Vec::new();
    }
    kids
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Press {
    pub boot: u32,
    pub seq: u32,
    pub form: u32,
    pub space: u32,
}

pub fn parse(name: &str, payload: &str) -> Option<Press> {
    if name != "press" {
        return None;
    }
    let mut it = payload.split_whitespace();
    let boot = it.next()?.parse().ok()?;
    let seq = it.next()?.parse().ok()?;
    let form = u32::from_str_radix(it.next()?, 16).ok()?;
    let space = u32::from_str_radix(it.next().unwrap_or("0"), 16).ok()?;
    Some(Press { boot, seq, form, space })
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Verdict {
    /// a new, valid press: the server runs it
    Run,
    /// a press already judged (a resend, or an older launch's): nothing again
    Dup,
    /// refused: (tag, why)
    Refused(&'static str, &'static str),
}

impl Verdict {
    pub fn wire(&self) -> String {
        match self {
            Verdict::Run => "ok".into(),
            Verdict::Dup => "dup".into(),
            Verdict::Refused(tag, _) => format!("no:{tag}"),
        }
    }
}

#[derive(Debug, Default, Clone)]
struct Seen {
    boot: u32,
    last: u32,
    tokens: f64,
    at: f64,
}

/// Every player's presses: the exactly-once high water per launch and the rate bucket.
#[derive(Debug, Default)]
pub struct Uses {
    seen: BTreeMap<u16, Seen>,
    pub ran: u64,
    pub refused: u64,
    pub dups: u64,
    /// (r586) rotors turning on the server's VM at a press: their face told once they rest (`faces_due`)
    pub turning: std::collections::BTreeSet<u32>,
    /// (r941) rotor -> when the turn of its last press that ran ends (`ROTOR_TURN`), whoever pressed; (r1049) a gate -> its move (`GATE_MOVES`)
    pub rests_at: BTreeMap<u32, f64>,
}

impl Uses {
    /// Judge `p` from `player`: `placed` the story's answer for the reference (None: no world data), `me` the player's (space, pos).
    pub fn judge(&mut self, player: u16, p: &Press, placed: Option<Option<(u32, [f32; 3])>>, me: Option<(u32, [f32; 3])>, now: f64) -> Verdict {
        let s = self.seen.entry(player).or_insert_with(|| Seen { boot: p.boot, last: 0, tokens: BURST, at: now });
        if p.boot < s.boot || (p.boot == s.boot && p.seq <= s.last) {
            self.dups += 1;
            return Verdict::Dup;
        }
        if p.boot > s.boot {
            // the game relaunched: a new sequence (the rate bucket carries over)
            s.boot = p.boot;
            s.last = 0;
        }
        s.last = p.seq;
        s.tokens = (s.tokens + (now - s.at).max(0.0) * RATE).min(BURST);
        s.at = now;
        if s.tokens < 1.0 {
            self.refused += 1;
            return Verdict::Refused("rate", "more presses than a player makes");
        }
        s.tokens -= 1.0;
        if let Some(why) = statepipe::near_check(placed, me, p.space) {
            self.refused += 1;
            return Verdict::Refused("check", why);
        }
        self.ran += 1;
        Verdict::Run
    }
}

/// The whole of a press, as main.rs runs it: judged, and on `Run` the reference's OnActivate on the server's VM at `now`. The flips it
/// queues are the caller's to send (`act2_flips`).
pub fn press(uses: &mut Uses, story: Option<&mut Story>, player: u16, p: &Press, me: Option<(u32, [f32; 3])>, now: f64) -> (Verdict, Option<Outcome>) {
    let Some(story) = story else {
        return (Verdict::Refused("nostory", "no story on this server"), None);
    };
    let mut v = uses.judge(player, p, Some(story.placed_ref(p.form)), me, now);
    if v == Verdict::Run && rotor_busy_on() && story.script_states(p.form).iter().any(|(_, st)| st.starts_with("position")) {
        if uses.rests_at.get(&p.form).is_some_and(|&t| now < t) {
            uses.ran -= 1;
            uses.refused += 1;
            v = Verdict::Refused("busy", "it still turns from the last press (its script's busy state takes no press)");
        } else {
            uses.rests_at.insert(p.form, now + ROTOR_TURN);
        }
    }
    if v == Verdict::Run && gate_busy_on() {
        let gates = gates_of(story, p.form);
        if gates.iter().any(|g| uses.rests_at.get(g).is_some_and(|&t| now < t)) {
            uses.ran -= 1;
            uses.refused += 1;
            v = Verdict::Refused("busy", "its gate still moves from the last press (the gate's busy state takes no activation)");
        } else {
            uses.rests_at.extend(gates.into_iter().map(|g| (g, now + GATE_MOVES)));
        }
    }
    let mut out = (v == Verdict::Run).then(|| story.activated(p.form, now));
    // (r975) a placed book's press is its read: the engine's OnRead too (ownevents.rs Family::Read)
    if let (Some(o), Some(read)) = (out.as_mut(), (v == Verdict::Run).then(|| story.placed_book_read(p.form, now)).flatten()) {
        o.absorb(read);
    }
    (v, out)
}

/// (r975, 12-23, `SK_ROTOR_FACT_ONLY`, default on) A pillar's or a ring's turn is told once, as its face (`tell_face`): the script's own
/// PlayAnimationAndWait for it goes to no game, whose own script plays the turn when it shows the face (Doors.cpp `ActivateAsTold`). Told both
/// ways, the second Trigger0N finds the graph already turned, and Turned0N, which that script waits for in `busy`, does not come again.
/// 0: both, as before.
pub fn withhold_turns(story: &Story, out: &mut Outcome) -> usize {
    if std::env::var("SK_ROTOR_FACT_ONLY").is_ok_and(|v| v == "0") {
        return 0; // (r975, 12-23)
    }
    let n = out.calls.len();
    out.calls.retain(|c| !(c.native.eq_ignore_ascii_case("ObjectReference.PlayAnimationAndWait") && story.rotor_face(c.target).is_some()));
    n - out.calls.len()
}

/// (r975, 12-23, `SK_PRESS_MESSAGE`, default on) What a press's scripts do for the one who pressed, taken out of what every game is told:
/// the messages its run showed at once (the keyhole's "you lack the claw"), and a container it opens for them (a caravan's chest behind its
/// dummy, ActivateLinkedChestDummyScript: Activate by the player on a CONT, a menu on that player's screen). The engine shows both on the
/// machine that pressed; before, every game did. 0: as before.
pub fn take_answers(story: &Story, out: &mut Outcome) -> Vec<crate::story::Call> {
    if std::env::var("SK_PRESS_MESSAGE").is_ok_and(|v| v == "0") {
        return Vec::new(); // (r975, 12-23)
    }
    let w = &story.model().world;
    let chest = |c: &crate::story::Call| {
        c.native.eq_ignore_ascii_case("ObjectReference.Activate")
            && matches!(c.args.first(), Some(crate::net::CmdArg::Form(crate::papyrus::model::PLAYER_REF, _)))
            && w.refs.get(&c.target).and_then(|r| w.types.get(&r.base)).is_some_and(|t| t == "CONT")
    };
    let (own, rest) = std::mem::take(&mut out.calls).into_iter().partition(|c| c.native.eq_ignore_ascii_case("Message.Show") || chest(c));
    out.calls = rest;
    own
}

// (12-14, Codex) Only the server's completed keyhole script sets solved under press input.
pub fn keyhole_solved_on() -> bool {
    std::env::var("SK_KEYHOLE_SOLVED").map_or(true, |v| v != "0")
}

/// (r586) After a press, the server's face of a rotor (a puzzle pillar, a claw ring) to every game: the `rotor` fact, ledgered and
/// replayed to a joiner. Leg 03 on build 411 (batch-1211-0057): each game turned its own copy and the others' by the old world `Rotor`
/// relay, re-reporting each relayed turn as its own press (5 presses became 15, the server's faces never the solve). Now the server's
/// VM holds the one face: a game's own turn is its prediction, put right by this fact (client StatePipe -> Doors.cpp `WantPuzzle`).
/// While the pillar turns (`busy`) nothing is told yet: `Uses::turning` keeps it, and `faces_due` tells it once it rests.
pub fn tell_face(uses: &mut Uses, story: &crate::story::Story, pipe: Option<&mut statepipe::Pipe>, form: u32, now: f64) -> Vec<statepipe::Out> {
    let Some(pipe) = pipe else { return Vec::new() };
    match story.rotor_face(form) {
        None => {
            // A keyhole leaves busy for done, not positionNN. Only this script's
            // done state is the face Doors.cpp reads. A failed try can return to idle.
            if keyhole_solved_on() {
                if let Some((_, state)) = story.script_states(form).into_iter().find(|(script, _)| script == "hallofstorieskeyholescript") {
                    uses.turning.remove(&form);
                    if state == "done" && !pipe.get(0, "solved", form).is_some_and(|e| e.value == 1) {
                        let (cell, space) = story.place_of(form);
                        return pipe.set_authority("solved", form, 1, now, cell, space).0;
                    }
                    return Vec::new();
                }
            }
            // (r610) a button that turns its activate children (the oculory's armillary and hub): their faces
            let mut outs = Vec::new();
            for kid in story.activate_children_of(form) {
                if kid != form && story.oculory_face(kid).is_some() {
                    outs.extend(tell_face(uses, story, Some(&mut *pipe), kid, now));
                }
            }
            outs
        }
        Some(0) => {
            uses.turning.insert(form);
            Vec::new()
        }
        Some(face) => {
            uses.turning.remove(&form);
            if pipe.get(0, "rotor", form).is_some_and(|e| e.value == face) {
                return Vec::new();
            }
            let (cell, space) = story.place_of(form);
            pipe.seed_authority("rotor", form, face, now, cell, space).0
        }
    }
}

/// (r586) The rotors that were turning at a press, told once they rest (main.rs, each pass while any turn).
pub fn faces_due(uses: &mut Uses, story: &crate::story::Story, mut pipe: Option<&mut statepipe::Pipe>, now: f64) -> Vec<statepipe::Out> {
    let forms: Vec<u32> = uses.turning.iter().copied().collect();
    let mut outs = Vec::new();
    for f in forms {
        outs.extend(tell_face(uses, story, pipe.as_deref_mut(), f, now));
    }
    outs
}

/// (r1005) The log's line for each keyhole `outs` tells every game is solved: the keyhole's script is latent (`busy` at the press, `done`
/// about a second later), so the fact is told by `faces_due`, not at the press, and that path said nothing (dev/r1000, 24 Dec: the fact
/// was told, seq 225 of r1000c-rings-off, and the log showed only the press).
pub fn solved_lines(outs: &[statepipe::Out]) -> Vec<String> {
    let told = outs.iter().filter(|o| o.name == "set" && o.to.is_none());
    told.filter_map(|o| {
        let mut w = o.payload.split_whitespace();
        (w.next() == Some("solved")).then_some(())?;
        let form = w.next()?;
        (w.next() == Some("1")).then(|| format!("use: {form} solved on the server: told every game"))
    })
    .collect()
}

/// (r1005) Whether the server's data places a claw door's keyhole at `form` (HallofStoriesKeyholeScript on its base or on itself).
pub fn is_keyhole(story: &Story, form: u32) -> bool {
    const SCRIPT: &str = "hallofstorieskeyholescript";
    let w = &story.model().world;
    let has = |f: u32| w.scripts.get(&f).is_some_and(|v| v.iter().any(|x| x.eq_ignore_ascii_case(SCRIPT)));
    has(form) || w.refs.get(&form).is_some_and(|r| has(r.base)) || story.script_states(form).iter().any(|(s, _)| s == SCRIPT)
}

/// (r1005, 12-24, `SK_SOLVED_RELAY_REFUSED`, default on; 0: relayed and kept, as before) A game's world `Solved` relay on a keyhole of the
/// server's: refused while presses are input, never relayed, never kept for a joiner. Solved is the server's `solved` fact (`tell_face`).
/// Before, the presser's game told its own Solved over the server's to the others (dev/r1000, 24 Dec: "Solved 1 0 here: told the others").
pub fn solved_relay_refused(name: &str, payload: &str, keyhole: impl Fn(u32) -> bool) -> Option<u32> {
    solved_relay_refused_when(!std::env::var("SK_SOLVED_RELAY_REFUSED").is_ok_and(|v| v == "0"), name, payload, keyhole) // (r1005, 12-24)
}

/// `solved_relay_refused` with the switch given.
pub fn solved_relay_refused_when(on: bool, name: &str, payload: &str, keyhole: impl Fn(u32) -> bool) -> Option<u32> {
    if !on || name != "Solved" {
        return None;
    }
    let form = u32::from_str_radix(payload.split_whitespace().next()?, 16).ok()?;
    keyhole(form).then_some(form)
}

/// (r586) A game's world `Rotor` relay (the pre-r558 path: its engine's turn told to the others) on a rotor the server holds: refused
/// while presses are input (`on()`), never relayed; Some(the pillar). The relay counted nothing on the server and gave each game its
/// own faces; a second path beside the press input is not kept.
pub fn rotor_relay_refused(name: &str, payload: &str, holds: impl Fn(u32) -> bool) -> Option<u32> {
    if name != "Rotor" {
        return None;
    }
    let form = u32::from_str_radix(payload.split_whitespace().next()?, 16).ok()?;
    holds(form).then_some(form)
}

#[cfg(test)]
mod tests {
    use super::*;

    const LEVER: u32 = 0xAA8C3;
    const CELL: u32 = 0x371DE;
    const AT: [f32; 3] = [5002.0, -903.0, -754.0];

    fn pr(boot: u32, seq: u32) -> Press {
        Press { boot, seq, form: LEVER, space: CELL }
    }

    #[test]
    fn parse_reads_a_press() {
        assert_eq!(parse("press", "77 3 000AA8C3 000371DE"), Some(pr(77, 3)));
        assert_eq!(parse("press", "77 3 000AA8C3"), Some(Press { space: 0, ..pr(77, 3) }));
        assert!(parse("ack", "77 3 ok").is_none() && parse("press", "x 3 000AA8C3 0").is_none());
    }

    #[test]
    fn exactly_once_per_launch_and_quick_repeats_count() {
        let mut u = Uses::default();
        let (placed, me) = (Some(Some((CELL, AT))), Some((CELL, [AT[0] + 100.0, AT[1], AT[2]])));
        assert_eq!(u.judge(1, &pr(10, 1), placed, me, 0.0), Verdict::Run);
        assert_eq!(u.judge(1, &pr(10, 1), placed, me, 0.1), Verdict::Dup, "a resend counts once");
        assert_eq!(u.judge(1, &pr(10, 2), placed, me, 1.5), Verdict::Run, "a second press 1.5 s later counts");
        assert_eq!(u.judge(2, &pr(5, 1), placed, me, 1.5), Verdict::Run, "another player's own sequence");
        assert_eq!(u.judge(1, &pr(11, 1), placed, me, 2.0), Verdict::Run, "a relaunch starts a new sequence");
        assert_eq!(u.judge(1, &pr(10, 3), placed, me, 2.1), Verdict::Dup, "an older launch's press is stale");
    }

    #[test]
    fn refuses_far_other_space_unplaced_and_a_flood() {
        let mut u = Uses::default();
        let placed = Some(Some((CELL, AT)));
        let far = Some((CELL, [AT[0] + statepipe::USE_NEAR + 1.0, AT[1], AT[2]]));
        assert!(matches!(u.judge(1, &pr(1, 1), placed, far, 0.0), Verdict::Refused("check", _)));
        assert!(matches!(u.judge(1, &pr(1, 2), placed, Some((0x3C, AT)), 0.0), Verdict::Refused("check", _)));
        assert!(matches!(u.judge(1, &pr(1, 3), Some(None), Some((CELL, AT)), 0.0), Verdict::Refused("check", _)));
        let mut ran = 0;
        for k in 0..40 {
            if u.judge(2, &pr(1, k + 1), placed, Some((CELL, AT)), 0.01 * k as f64) == Verdict::Run {
                ran += 1;
            }
        }
        assert!(ran <= BURST as usize + 2, "a modified client's flood is cut to the burst: {ran}");
    }
}
