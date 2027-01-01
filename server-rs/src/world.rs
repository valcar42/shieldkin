//! Shared world state (sk/net/World.h): the latest state of each reference a game shared (doors, locks, two-state
//! activators, puzzle pillars, claw doors), kept for late joiners and the campaign, and which of two load-door trips
//! at once the party takes (the first; the other player follows it).

use std::collections::{BTreeMap, BTreeSet};
use std::path::PathBuf;

pub const NS: &str = "shieldkin.world";
const STATES: [&str; 4] = ["SetOpen", "Door", "Rotor", "Solved"];
pub const FOLLOW: &str = "Follow";
/// Server -> a game that came back on an older save: the party's last load door trip, for it to follow once.
pub const REJOIN: &str = "Rejoin";
/// Another player's trip to somewhere else this soon after the party's is dropped (they follow the first).
pub const FOLLOW_WINDOW: f64 = 10.0;

/// A ModEvent from the server (sender `from`, to the one game it is sent to), as the games decode it.
pub fn encode(from: u16, name: &str, payload: &str) -> Vec<u8> {
    let mut v = Vec::new();
    v.extend(20u16.to_le_bytes());
    v.extend(from.to_le_bytes());
    v.extend(0xFFFFu16.to_le_bytes());
    for s in [NS, name, payload] {
        v.extend((s.len() as u16).to_le_bytes());
        v.extend(s.as_bytes());
    }
    v
}

/// The Rejoin event for a game coming back: the party's last trip (door used, door it came out of), if there has been one.
pub fn rejoin_event(from: u16, trip: Option<(u32, u32)>) -> Option<Vec<u8>> {
    trip.map(|(door, arrival)| encode(from, REJOIN, &format!("{door:08X} {arrival:08X}")))
}

/// A ModEvent's fields (sk::net::Encode(ModEvent): type, sender, target, then three u16-length strings).
pub struct ModEvent {
    pub sender: u16,
    pub ns: String,
    pub name: String,
    pub payload: String,
    /// The stamp (docs/design/delivery.md): the server tick it happened at and the sender's sequence number; 0 when unstamped.
    pub tick: u32,
    pub seq: u32,
}

pub fn decode(d: &[u8]) -> Option<ModEvent> {
    let u16_at = |o: usize| d.get(o..o + 2).map(|b| u16::from_le_bytes([b[0], b[1]]));
    if u16_at(0)? != 20 {
        return None;
    }
    let sender = u16_at(2)?;
    let mut o = 6;
    let mut strs = Vec::new();
    for _ in 0..3 {
        let n = u16_at(o)? as usize;
        strs.push(String::from_utf8_lossy(d.get(o + 2..o + 2 + n)?).into_owned());
        o += 2 + n;
    }
    let payload = strs.pop()?;
    let name = strs.pop()?;
    let ns = strs.pop()?;
    let u32_at = |o: usize| d.get(o..o + 4).map(|b| u32::from_le_bytes([b[0], b[1], b[2], b[3]]));
    let (tick, seq) = (u32_at(o).unwrap_or(0), u32_at(o + 4).unwrap_or(0));
    Some(ModEvent { sender, ns, name, payload, tick, seq })
}

fn first_hex(s: &str) -> Option<u32> {
    u32::from_str_radix(s.split_whitespace().next()?, 16).ok().filter(|&f| f != 0)
}

#[derive(Debug, PartialEq)]
pub enum Verdict {
    Relay,
    /// To everyone, the sender too: every game then sets the states in the server's order (two players at one door
    /// at once end with the same door everywhere, the later one's).
    RelayAll,
    Drop(String),
    /// The event lost to a fact it must not override (`one_pull`, `act2_settle`): not relayed, and the sender is sent the held fact instead.
    Correct(Vec<u8>),
    /// (`one_pull`) A two-state activator's new state, to every game but the one that told it: its engine already shows it, or a
    /// newer state, and its own earlier reading sent back would be set over that (mq-run round 212).
    RelayOthers,
    /// (`one_pull`) What the server already holds: not news, nothing sent, nothing for the story.
    Same,
    /// (round 324, `Shared::set_by_vm`) A report, with no player's use behind it, of another value than the server's VM set: not
    /// relayed, nothing for the story; the sender is sent the held state. The flag: the first for this reference and value (log it).
    VmCorrect(Vec<u8>, bool),
}

/// (`one_pull`) Another game's opposite report of a two-state activator this soon after one was accepted is refused: one pull,
/// one state (a default2StateActivator takes 1-2 s to swing; the race of two pulls ends with the first's).
pub const ACT2_HOLD: f64 = 5.0;

#[derive(Default)]
pub struct Shared {
    states: BTreeMap<(String, u32), Vec<u8>>, // (name, form) -> the latest event about it (as relayed)
    follow: Option<(f64, u16, u32)>,          // the party's latest trip: when, who, the arrival door
    last_trip: Option<(u32, u32)>,            // ... and its load door and the arrival door (a respawn's place)
    path: Option<PathBuf>,
    /// (`one_pull`) who set each SetOpen fact last, and when. (r882: --door-facts, the NPC-marked door rule, is retired: r880 category 7)
    last_by: BTreeMap<(String, u32), (f64, u16, bool)>,
    /// (mq-run round 212, `SK_ACT2_ONE_PULL=0` off, default on in main) A game's `SetOpen` (a gate, a bridge: a two-state activator):
    /// a report of what the server holds is dropped, another game's opposite report within `ACT2_HOLD` is refused (its sender is
    /// told the held state), and an accepted one goes to the other games only, never back to its sender. batch-1202-0611 leg 3: the
    /// host's one pull of lever 000AA8C3 had its game tell gate 0003B9F1 shut (the script's isOpen before the swing), open, then
    /// shut; the server sent each back to the host too, whose game set its own stale "shut" over its opening gate and told that
    /// again: 3-4 flips a pull on every screen and on the story's isOpen, the gate ending shut.
    pub one_pull: bool,
    /// (mq-run round 286, `SK_ACT2_SETTLE`, default on with `one_pull`) a game's `SetOpen` that reverses the held state, not its player's own
    /// pull (third token `p`), within the object's settle time of it being set (statepipe::act2_settle: its animation still runs) is a
    /// reading taken mid-animation: refused, whoever sent it (its sender is told the held state). batch-1202-1033 2bfe5bbf: Bjorn's game
    /// opened Karthspire's drawbridge 0004EFBA (11.333 s), read it shut 6.3 s later and told it; the three games relayed it ten times.
    pub act2_settle: bool,
    pub act2_settle_refused: u64,
    pub act2_same: u64,
    pub act2_refused: u64,
    /// (mq-run round 324, `SK_ACT2_VM_OWNS`) the two-state activators whose state the server's VM set by a script's Activate
    /// (`set_by_vm`): a game's `SetOpen` of another value with no player's use behind it (third token not `p`) is not relayed; its
    /// sender alone is sent the server's state (`Verdict::VmCorrect`), whenever it comes. A player's own use: the rules above.
    vm_owned: BTreeSet<u32>,
    vm_logged: BTreeSet<(u32, i32)>,
    pub vm_corrected: u64,
    pub follows: u64,
    pub follows_dropped: u64,
    /// (round 508) (game, form, value): that game was put back to the server's value of the form once (statepipe `unprompted_set_open`);
    /// forgotten when an accepted report changes the form
    put_back: BTreeSet<(u16, u32, i32)>,
}

impl Shared {
    /// Kept in `path` (the campaign's world.txt: one event per line, hex), restored from it.
    pub fn open(path: Option<PathBuf>) -> Shared {
        let mut s = Shared { path, ..Default::default() };
        if let Some(text) = s.path.as_ref().and_then(|p| std::fs::read_to_string(p).ok()) {
            for line in text.lines() {
                let bytes: Option<Vec<u8>> = (0..line.len() / 2).map(|i| u8::from_str_radix(line.get(2 * i..2 * i + 2)?, 16).ok()).collect();
                if let Some(e) = bytes.as_deref().and_then(decode) {
                    if let Some(form) = first_hex(&e.payload) {
                        s.states.insert((e.name, form), bytes.unwrap());
                    }
                }
            }
        }
        s
    }

    pub fn len(&self) -> usize {
        self.states.len()
    }

    pub fn is_empty(&self) -> bool {
        self.states.is_empty()
    }

    /// (round 324) The server's VM set two-state activator `form` open or shut (a script's Activate): held as its latest state (a
    /// joining game's replay carries it), VM-driven from now on. Returns the `SetOpen` to send every game (the legacy world path: the
    /// games whose `[Experimental] StatePipeAct2` is 0 take a two-state activator's state from it, not from the pipeline's `act2`).
    pub fn set_by_vm(&mut self, form: u32, open: bool, now: f64) -> Vec<u8> {
        let bytes = encode(0, "SetOpen", &format!("{form:08X} {}", open as i32));
        let key = ("SetOpen".to_string(), form);
        self.vm_owned.insert(form);
        self.last_by.insert(key.clone(), (now, 0, false));
        self.states.insert(key, bytes.clone());
        self.save();
        bytes
    }

    /// Whether the VM drives `form`'s state (`set_by_vm`).
    pub fn vm_owns(&self, form: u32) -> bool {
        self.vm_owned.contains(&form)
    }

    /// Whether a refusal of `value` for VM-driven `form` is the first (the one log line per reference and value).
    pub fn vm_log_once(&mut self, form: u32, value: i32) -> bool {
        self.vm_logged.insert((form, value))
    }

    /// A world event (already restamped with its sender) at `now` (the story clock): kept, and whether to relay it.
    pub fn on_event(&mut self, bytes: &[u8], now: f64) -> Verdict {
        let Some(e) = decode(bytes) else { return Verdict::Relay };
        if e.ns != NS {
            return Verdict::Relay;
        }
        if STATES.contains(&e.name.as_str()) {
            if let Some(form) = first_hex(&e.payload) {
                if e.name == "SetOpen" && self.vm_owned.contains(&form) {
                    // (round 324) VM-driven: a report of another value with no player's use behind it goes back to its sender only
                    let mut t = e.payload.split_whitespace().skip(1);
                    let (v, player) = (t.next().and_then(|x| x.parse::<i32>().ok()), t.next() == Some("p"));
                    let held = self.states.get(&(e.name.clone(), form));
                    let held_v = held.and_then(|h| decode(h)).and_then(|h| h.payload.split_whitespace().nth(1).and_then(|x| x.parse::<i32>().ok()));
                    if let (false, Some(v), Some(hv), Some(held)) = (player, v, held_v, held) {
                        if v != hv {
                            let held = held.clone();
                            self.vm_corrected += 1;
                            let first = self.vm_log_once(form, v);
                            return Verdict::VmCorrect(held, first);
                        }
                    }
                }
                if self.one_pull && e.name == "SetOpen" {
                    return self.on_set_open(e, form, bytes, now);
                }
                self.put_back.retain(|&(_, f, _)| f != form);
                self.states.insert((e.name, form), bytes.to_vec());
                self.save();
                return Verdict::RelayAll;
            }
            return Verdict::Relay;
        }
        if e.name == FOLLOW {
            let arrival = e.payload.split_whitespace().nth(1).and_then(|t| u32::from_str_radix(t, 16).ok()).unwrap_or(0);
            if let Some((at, by, to)) = self.follow {
                if now - at < FOLLOW_WINDOW && by != e.sender && to != arrival {
                    self.follows_dropped += 1;
                    return Verdict::Drop(format!("#{} went through to {arrival:08X} {:.1} s after #{by}'s trip to {to:08X}: the party follows #{by}", e.sender, now - at));
                }
            }
            self.follow = Some((now, e.sender, arrival));
            if let Some(door) = first_hex(&e.payload).filter(|_| arrival != 0) {
                self.last_trip = Some((door, arrival));
            }
            self.follows += 1;
        }
        Verdict::Relay
    }

    /// `one_pull`'s rule for a game's `SetOpen` (see the field).
    fn on_set_open(&mut self, e: ModEvent, form: u32, bytes: &[u8], now: f64) -> Verdict {
        let value = |p: &str| p.split_whitespace().nth(1).and_then(|t| t.parse::<i32>().ok());
        let key = (e.name, form);
        if let (Some(v), Some(held)) = (value(&e.payload), self.states.get(&key)) {
            if value(&decode(held).map(|h| h.payload).unwrap_or_default()) == Some(v) {
                self.act2_same += 1;
                return Verdict::Same;
            }
            if let Some(&(at, by, _)) = self.last_by.get(&key) {
                let player = e.payload.split_whitespace().nth(2) == Some("p");
                if self.act2_settle && !player && (0.0..crate::statepipe::act2_settle(form)).contains(&(now - at)) {
                    self.act2_settle_refused += 1;
                    return Verdict::Correct(held.clone());
                }
                if by != e.sender && now - at < ACT2_HOLD {
                    self.act2_refused += 1;
                    return Verdict::Correct(held.clone());
                }
            }
        }
        let npc = e.payload.split_whitespace().nth(3) == Some("n");
        self.last_by.insert(key.clone(), (now, e.sender, npc));
        self.put_back.retain(|&(_, f, _)| f != form);
        self.states.insert(key, bytes.to_vec());
        self.save();
        // (r984: the player's own hand; an NPC's or a causer-less report is refused before this, statepipe.rs `unprompted_set_open`)
        // defers-to-game: main::mod_event::player-input
        Verdict::RelayOthers
    }

    /// (round 508) The held `SetOpen` state of `form` (an accepted report's, or the campaign's file's), if any.
    pub fn held_open(&self, form: u32) -> Option<i32> {
        let held = self.states.get(&("SetOpen".to_string(), form))?;
        decode(held)?.payload.split_whitespace().nth(1)?.parse().ok()
    }

    /// (round 508) Whether `game` is to be put back to `value` of `form` now: once per value until the form changes (no loop).
    pub fn put_back_once(&mut self, game: u16, form: u32, value: i32) -> bool {
        self.put_back.insert((game, form, value))
    }

    /// (r883, SK_PLACED_OPEN_ANSWERED) The game loaded a save: its save may have put every door back, so each put-back is owed once more
    /// (savetruth.rs's rule: once per game per load, not once ever).
    pub fn loaded(&mut self, game: u16) {
        self.put_back.retain(|&(g, _, _)| g != game);
    }

    /// The party's last load door trip: the door used and the door on the other side, where it was brought in (a respawn's place).
    pub fn last_arrival(&self) -> Option<(u32, u32)> {
        self.last_trip
    }

    /// What a joining game is told: every reference's latest state.
    pub fn replay(&self) -> impl Iterator<Item = &Vec<u8>> {
        self.states.values()
    }

    fn save(&self) {
        let Some(p) = self.path.as_ref() else { return };
        let text: String = self.states.values().map(|b| b.iter().map(|x| format!("{x:02x}")).collect::<String>() + "\n").collect();
        let tmp = p.with_extension("txt.new");
        if std::fs::write(&tmp, text).is_ok() {
            let _ = std::fs::rename(&tmp, p);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rejoin_carries_the_last_trip_and_only_when_there_was_one() {
        assert!(rejoin_event(1, None).is_none());
        let e = decode(&rejoin_event(1, Some((0x5DF01, 0xF8237))).unwrap()).unwrap();
        assert_eq!((e.sender, e.ns.as_str(), e.name.as_str(), e.payload.as_str()), (1, NS, REJOIN, "0005DF01 000F8237"));
    }

    fn ev(sender: u16, name: &str, payload: &str) -> Vec<u8> {
        let mut v = Vec::new();
        v.extend(20u16.to_le_bytes());
        v.extend(sender.to_le_bytes());
        v.extend(0xFFFFu16.to_le_bytes());
        for s in [NS, name, payload] {
            v.extend((s.len() as u16).to_le_bytes());
            v.extend(s.as_bytes());
        }
        v
    }

    #[test]
    fn world_latest_state_per_reference_is_replayed() {
        let mut s = Shared::open(None);
        assert_eq!(s.on_event(&ev(1, "Door", "000938F2 1 0"), 1.0), Verdict::RelayAll);
        assert_eq!(s.on_event(&ev(2, "Door", "000938F2 0 0"), 2.0), Verdict::RelayAll); // shut again by another
        assert_eq!(s.on_event(&ev(1, "SetOpen", "000945B8 0"), 3.0), Verdict::RelayAll);
        assert_eq!(s.on_event(&ev(1, "Rotor", "000AA8CB 3"), 4.0), Verdict::RelayAll);
        assert_eq!(s.on_event(&ev(1, "Door", "junk"), 4.5), Verdict::Relay); // (not a state: passed on, not kept)
        assert_eq!(s.on_event(&ev(3, "call", "wait 0 0 0 0 0"), 5.0), Verdict::Relay); // not ours: passes untouched
        let r: Vec<String> = s.replay().map(|b| decode(b).unwrap().payload).collect();
        assert_eq!(r.len(), 3);
        assert!(r.contains(&"000938F2 0 0".to_string()) && !r.contains(&"000938F2 1 0".to_string()));
        assert_eq!(decode(&ev(7, "Solved", "0004E2B9")).unwrap().sender, 7);
        assert!(decode(&[20, 0, 1]).is_none());
    }

    #[test]
    fn doors_two_players_at_once_end_with_the_later_and_survive_duplication_and_a_late_joiner() {
        // (r882: the --door-facts NPC rule is retired; what stays is the ledger's order for players' uses)
        let mut s = Shared::open(None);
        assert_eq!(s.on_event(&ev(1, "Door", "000E29CA 1 0"), 10.0), Verdict::RelayAll);
        assert_eq!(s.on_event(&ev(2, "Door", "000E29CA 0 0"), 10.1), Verdict::RelayAll);
        assert_eq!(s.on_event(&ev(2, "Door", "000E29CA 0 0"), 10.3), Verdict::RelayAll);
        assert_eq!(s.len(), 1);
        let r: Vec<String> = s.replay().map(|b| decode(b).unwrap().payload).collect();
        assert_eq!(r, vec!["000E29CA 0 0".to_string()]);
    }

    /// batch-1202-0611 leg 3 (mqrun-03-mq103b, 06:37:19): the host pulls lever 000AA8C3 once. Its game tells gate 0003B9F1 shut at
    /// +0.08 s (the script's isOpen before the swing), then open at its next look (+1.2 s). Every game sets a told state that differs
    /// from its engine's (Quests.cpp TellWorldStates), after the swing if it is swinging; the host's game also tells any change it
    /// sees while it watches its activation (Doors.cpp Tell, about once a second). Returns every game's gate at the end, the
    /// server's held state, and the story's isOpen changes.
    fn one_pull_run(one_pull: bool) -> ([i32; 3], i32, Vec<i32>) {
        let mut s = Shared::open(None);
        s.one_pull = one_pull;
        let mut engine = [0i32; 3]; // games #1 (the host, who pulls), #2, #3
        let mut pending: [Option<(f64, i32)>; 3] = [None; 3];
        let busy_until = 1.5; // (the host's gate swings open from the pull at 0 to 1.5 s)
        let mut known: Option<i32> = None; // the host's last told
        let mut mail: Vec<(f64, usize, i32)> = Vec::new();
        let mut story: Vec<i32> = Vec::new();
        engine[0] = 1; // the pull: the host's gate is opening
        let mut report = |s: &mut Shared, t: f64, v: i32, mail: &mut Vec<(f64, usize, i32)>, story: &mut Vec<i32>| {
            let to: Vec<usize> = match s.on_event(&ev(1, "SetOpen", &format!("0003B9F1 {v} 0")), t) {
                Verdict::RelayAll => vec![0, 1, 2],
                Verdict::RelayOthers => vec![1, 2],
                Verdict::Correct(b) => {
                    mail.push((t + 0.05, 0, decode(&b).unwrap().payload.split_whitespace().nth(1).unwrap().parse().unwrap()));
                    vec![]
                }
                _ => vec![],
            };
            if !to.is_empty() && story.last() != Some(&v) {
                story.push(v);
            }
            mail.extend(to.into_iter().map(|g| (t + 0.05, g, v)));
        };
        report(&mut s, 0.08, 0, &mut mail, &mut story); // the stale first reading
        known = known.or(Some(0));
        let mut next_look = 1.2;
        for step in 0..1000 {
            let t = step as f64 * 0.01;
            let due: Vec<(f64, usize, i32)> = mail.iter().copied().filter(|m| m.0 <= t).collect();
            mail.retain(|m| m.0 > t);
            for (_, g, v) in due {
                if engine[g] != v {
                    if g == 0 && t < busy_until {
                        pending[g] = Some((busy_until, v)); // (SetOpen on a swinging gate: after the swing)
                    } else {
                        engine[g] = v;
                        pending[g] = None;
                    }
                }
            }
            for g in 0..3 {
                if let Some((at, v)) = pending[g].filter(|p| p.0 <= t) {
                    engine[g] = v;
                    pending[g] = None;
                }
            }
            if t >= next_look {
                next_look += 1.2;
                if known != Some(engine[0]) {
                    known = Some(engine[0]);
                    report(&mut s, t, engine[0], &mut mail, &mut story);
                }
            }
        }
        let held = s.replay().next().map(|b| decode(b).unwrap().payload.split_whitespace().nth(1).unwrap().parse().unwrap()).unwrap_or(-1);
        (engine, held, story)
    }

    #[test]
    fn r212_one_pull_opens_the_gate_once_on_every_screen() {
        // before (the echo to the teller): the host's own stale "shut" came back and was set over its opening gate, which it told
        // again: shut, open, shut on the story's isOpen, and the gate ends shut everywhere (the round-211 log, 3 flips a pull)
        let (games, held, story) = one_pull_run(false);
        assert_eq!((games, held, story), ([0, 0, 0], 0, vec![0, 1, 0]));
        // after: the stale reading goes to the others only (they are shut already), the host's open stands and reaches everyone
        let (games, held, story) = one_pull_run(true);
        assert_eq!((games, held, story), ([1, 1, 1], 1, vec![0, 1]), "one pull opens it once, on every screen and for the scripts");
    }

    #[test]
    fn r212_a_games_echo_of_the_held_state_or_a_race_cannot_toggle_it_back() {
        let mut s = Shared::open(None);
        s.one_pull = true;
        assert_eq!(s.on_event(&ev(1, "SetOpen", "0003B9F1 1 0"), 10.0), Verdict::RelayOthers);
        // the others' games set it as told and tell it back (or resend it): the same state, dropped, nothing for the story
        assert_eq!(s.on_event(&ev(2, "SetOpen", "0003B9F1 1 0"), 10.1), Verdict::Same);
        assert_eq!(s.on_event(&ev(1, "SetOpen", "0003B9F1 1 0"), 10.2), Verdict::Same);
        // #3's game, still showing it shut (its own stale reading, or a second pull at once): refused, told #1's open
        let v = s.on_event(&ev(3, "SetOpen", "0003B9F1 0 0"), 11.0);
        assert!(matches!(&v, Verdict::Correct(b) if decode(b).unwrap().payload == "0003B9F1 1 0" && decode(b).unwrap().sender == 1), "{v:?}");
        assert_eq!((s.act2_same, s.act2_refused), (2, 1));
        assert_eq!(decode(s.replay().next().unwrap()).unwrap().payload, "0003B9F1 1 0");
        // past the hold a pull by anyone is a pull (the lever is a toggle): taken
        assert_eq!(s.on_event(&ev(3, "SetOpen", "0003B9F1 0 0"), 10.0 + ACT2_HOLD + 0.1), Verdict::RelayOthers);
        // a late joiner is replayed the held state
        assert_eq!(decode(s.replay().next().unwrap()).unwrap().payload, "0003B9F1 0 0");
        // doors are not touched by the rule
        assert_eq!(s.on_event(&ev(1, "Door", "000E29CA 1 0"), 20.0), Verdict::RelayAll);
    }

    #[test]
    fn r286_a_slow_bridge_read_mid_animation_is_refused_whoever_reads_it() {
        for on in [true, false] {
            let mut s = Shared::open(None);
            s.one_pull = true;
            s.act2_settle = on;
            // Bjorn (#2) opens Karthspire's drawbridge (its door sink: no cause token); the others' echoes are the same state
            assert_eq!(s.on_event(&ev(2, "SetOpen", "0004EFBA 1 0"), 45.283), Verdict::RelayOthers);
            assert_eq!(s.on_event(&ev(1, "SetOpen", "0004EFBA 1 0"), 45.4), Verdict::Same);
            // 6.3 s later Bjorn's own game reads it shut mid-animation (11.333 s to lower): past ACT2_HOLD, its own sender
            let v = s.on_event(&ev(2, "SetOpen", "0004EFBA 0 0"), 51.599);
            if on {
                assert!(matches!(&v, Verdict::Correct(b) if decode(b).unwrap().payload == "0004EFBA 1 0"), "{v:?}");
                assert_eq!(s.act2_settle_refused, 1);
                // another game's reading at 51.7 too
                assert!(matches!(s.on_event(&ev(3, "SetOpen", "0004EFBA 0 0"), 51.7), Verdict::Correct(_)));
                assert_eq!(decode(s.replay().next().unwrap()).unwrap().payload, "0004EFBA 1 0", "one state: open");
                // a player's own pull is a pull; past the settle time, anyone's report is taken
                let mut t = Shared::open(None);
                t.one_pull = true;
                t.act2_settle = true;
                t.on_event(&ev(2, "SetOpen", "0004EFBA 1 p"), 10.0);
                assert_eq!(t.on_event(&ev(2, "SetOpen", "0004EFBA 0 p"), 13.0), Verdict::RelayOthers);
                assert_eq!(t.on_event(&ev(2, "SetOpen", "0004EFBA 1 0"), 30.0), Verdict::RelayOthers);
                assert_eq!(t.on_event(&ev(2, "SetOpen", "0004EFBA 0 0"), 30.0 + crate::statepipe::act2_settle(0x4EFBA) + 0.1), Verdict::RelayOthers);
            } else {
                assert_eq!(v, Verdict::RelayOthers, "off: the old rule takes the opener's mid-animation read");
            }
        }
    }

    #[test]
    fn world_campaign_file_restores_states() {
        let dir = std::env::temp_dir().join(format!("sk-world-test-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("world.txt");
        let _ = std::fs::remove_file(&path);
        {
            let mut s = Shared::open(Some(path.clone()));
            s.on_event(&ev(1, "Door", "0003FA69 2 0"), 1.0);
            s.on_event(&ev(1, "Solved", "0004E2B9"), 2.0);
            s.on_event(&ev(1, "Follow", "0005DF01 000F8237"), 3.0); // trips aren't state
        }
        let s = Shared::open(Some(path.clone()));
        assert_eq!(s.len(), 2);
        let names: Vec<String> = s.replay().map(|b| decode(b).unwrap().name).collect();
        assert!(names.contains(&"Door".to_string()) && names.contains(&"Solved".to_string()));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn world_first_of_two_trips_at_once_wins() {
        let mut s = Shared::open(None);
        assert_eq!(s.on_event(&ev(1, "Follow", "0005DF01 000F8237"), 10.0), Verdict::Relay);
        // another player through another door 3 s later: dropped (they're pulled after #1)
        assert!(matches!(s.on_event(&ev(2, "Follow", "00025FB2 000909D2"), 13.0), Verdict::Drop(_)));
        // ... through the same door: relayed (nobody's moved twice: they're all there)
        assert_eq!(s.on_event(&ev(3, "Follow", "0005DF01 000F8237"), 14.0), Verdict::Relay);
        // the leader going on through the next door: relayed
        assert_eq!(s.on_event(&ev(3, "Follow", "000F8237 0005DF01"), 15.0), Verdict::Relay);
        // after the window, anyone leads
        assert_eq!(s.on_event(&ev(2, "Follow", "00025FB2 000909D2"), 30.0), Verdict::Relay);
        assert_eq!((s.follows, s.follows_dropped), (4, 1));
        // the party's last trip (a respawn's place) is the latest one taken, never the dropped one
        assert_eq!(s.last_arrival(), Some((0x00025FB2, 0x000909D2)));
        let mut t = Shared::open(None);
        assert_eq!(t.last_arrival(), None);
        t.on_event(&ev(1, "Follow", "0005DF01 000F8237"), 1.0);
        t.on_event(&ev(2, "Follow", "00025FB2 000909D2"), 3.0); // dropped
        assert_eq!(t.last_arrival(), Some((0x0005DF01, 0x000F8237)));
    }
}

#[cfg(test)]
mod act2_vm_tests {
    //! mq-run round 324 (`SK_ACT2_VM_OWNS`): a two-state activator the server's VM set (`Shared::set_by_vm`).
    use super::*;

    const GATE: u32 = 0x0003B9F1;

    fn open_of(b: &[u8]) -> (u16, String) {
        decode(b).map(|e| (e.sender, e.payload)).unwrap()
    }

    #[test]
    fn a_causer_less_report_against_the_vms_state_goes_back_to_its_sender_only() {
        for one_pull in [true, false] {
            let mut s = Shared { one_pull, act2_settle: one_pull, ..Default::default() };
            assert!(!s.vm_owns(GATE));
            let told = s.set_by_vm(GATE, true, 10.0);
            assert_eq!(open_of(&told), (0, format!("{GATE:08X} 1")), "the server's own SetOpen for every game");
            assert!(s.vm_owns(GATE));
            // long after any hold or settle time: a game's own engine says shut, no player's use behind it
            for (k, first) in [(0.0, true), (1.0, false)] {
                match s.on_event(&encode(2, "SetOpen", &format!("{GATE:08X} 0 0")), 500.0 + k) {
                    Verdict::VmCorrect(held, f) => assert_eq!((open_of(&held), f), ((0, format!("{GATE:08X} 1")), first)),
                    v => panic!("{v:?}"),
                }
            }
            assert_eq!(s.vm_corrected, 2);
            match s.on_event(&encode(3, "SetOpen", &format!("{GATE:08X} 0")), 502.0) {
                Verdict::VmCorrect(_, f) => assert!(!f, "another game, the same value: logged already"),
                v => panic!("{v:?}"),
            }
            assert!(s.replay().any(|b| open_of(b) == (0, format!("{GATE:08X} 1"))), "a joining game is told the server's state");
            // the VM shuts it: the new state is the held one, and the old value is now the one refused
            let told = s.set_by_vm(GATE, false, 600.0);
            assert_eq!(open_of(&told), (0, format!("{GATE:08X} 0")));
            assert!(matches!(s.on_event(&encode(2, "SetOpen", &format!("{GATE:08X} 1 0")), 900.0), Verdict::VmCorrect(_, true)));
            assert_eq!(s.replay().filter(|b| decode(b).is_some_and(|e| e.name == "SetOpen")).count(), 1);
            // a player's own use is not this rule's (the rules before take it); another reference is untouched
            let v = s.on_event(&encode(2, "SetOpen", &format!("{GATE:08X} 1 p")), 901.0);
            assert_eq!(v, if one_pull { Verdict::RelayOthers } else { Verdict::RelayAll });
            assert!(!matches!(s.on_event(&encode(2, "SetOpen", "000945B8 1 0"), 902.0), Verdict::VmCorrect(..)));
        }
    }
}
