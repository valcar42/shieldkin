//! (r921) Where a server-run NPC looks, and when its body turns to what it looks at: decided here, once, from the server's state, and
//! told to every game as `ShieldKin.Show` kind 7 (present.rs `look`), so every screen shows the same (docs/re/AI.md section 30; the
//! client's half is Npcs.cpp `InstallLookGuards`, [Experimental] PuppetLookServer). Before this each game's engine chose from its own
//! view: its own player first, and only the talker's game turned the NPC to its speaker.
//!
//! The rules are the engine's, as decompiled (SkyrimVR.exe 1.4.15, `Actor::ProcessTracking` +0x615EC0 and its callees):
//! - **Order**: the engine looks at its highest set head-track slot: dialogue (4) over combat (3) over default (0). So: the player the
//!   NPC is in a conversation with; else its fight's target; else its default target.
//! - **Default** (+0x616D90 / +0x60F4D0): a candidate is eligible within `fAIMaxHeadTrackDistance` 400 units, within 120 degrees
//!   either side of the NPC's heading (180 when it already is the target), and detected (level >= 1); the pick is made on a 1.0 s tick
//!   (`fUpdateDelaySecondsMin:HeadTracking`; the engine's is a random 1.0..1.5: the server rolls no dice for a look) once the
//!   `fAIHoldDefaultHeadTrackTimer` 5 s hold of the last pick has run out and while no talk or fight holds the head; a pick that finds
//!   nobody leaves the target it had (the engine does not clear the slot); a target the NPC no longer detects, or one gone from its
//!   space, is cleared. A conversation's end leaves its player as the default target with the hold armed (+0x680C40's default hold).
//! - **The body turn** (+0x616900, +0x70F5C0): only to a dialogue (non-default) target, not in a fight, not seated, not dead, and only
//!   when the heading is more than `fDefaultAngleTolerance` 5 degrees off the bearing to it.
//!
//! NOT the engine's: with one player the engine's default is "the player when eligible"; with several the server keeps the one it holds
//! while eligible and otherwise takes the **nearest** eligible (the engine's score is a constant: it has no nearest). Open: script /
//! scene / procedure look targets, NPCs looking at NPCs outside a fight, the path look-ahead point (AI.md 30's list).
//!
//! Delivery (docs/design/delivery.md): a look is **state**, a stream on the reliable channel: the word is sent to every game of the NPC's
//! space when it changes ("nothing" too: it clears) and sent again every `REFRESH_S` while it is not "nothing"; a game holds the latest
//! word per NPC, loaded or not, for `TTL_S` and puts it on the NPC whenever it is there. So a game that joins, comes back or streams the
//! NPC in later has the word within `REFRESH_S`, and a word whose sender went quiet decays to "nothing" on every game.
//!
//! The heading: the turned yaw replaces the NPC's yaw in the outgoing NPC batch (`set_yaw`; the stream that already carries place and
//! heading), for as long as the turn stands; the region's own heading shows again after (it "turns back"). The region's sim keeps its
//! own heading for its senses (open).
//!
//! SK_LOOK_SERVER=0: off (no word is sent, no yaw is changed; each game's engine looks as before).
use std::collections::BTreeMap;

/// `fAIMaxHeadTrackDistance` (+0x60F4D0).
pub const MAX_DIST: f32 = 400.0;
/// The cone either side of the heading, rad: 120 degrees (+0x60F4D0's 2.0943952), all round for the target already held.
pub const CONE: f32 = 2.094_395_2;
pub const CONE_HELD: f32 = std::f32::consts::PI;
/// `fAIHoldDefaultHeadTrackTimer`, s.
pub const HOLD_S: f64 = 5.0;
/// `fUpdateDelaySecondsMin:HeadTracking`, s.
pub const PICK_EVERY_S: f64 = 1.0;
/// `fDefaultAngleTolerance` 5 degrees, rad (+0x70F5C0).
pub const TURN_TOL: f32 = 5.0 * 0.017_453_292;
/// A standing word is sent again this often (s), and a game keeps a word this long without hearing it again (s).
pub const REFRESH_S: f64 = 2.0;
pub const TTL_S: f32 = 6.0;
/// A player's body as a target on the wire: `PLAYER | id` (the `target` fact's own encoding, fights.rs PLAYER_TARGET).
pub const PLAYER: u32 = crate::fights::PLAYER_TARGET;

/// (r982, 12-23) SK_LOOK_STORY_ACTORS=0: an actor a story scene holds (storyactors.rs) gets no look word and is not turned to its
/// speaker, as before (build 459: Lucan, taken by 00038386, looked at nobody through three talks in puppet-look-servers).
pub fn story_actors_on() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var("SK_LOOK_STORY_ACTORS").map_or(true, |v| v != "0"))
}

/// (r921, 2026-12-21) SK_LOOK_SERVER=0: the server decides no look and turns no body to a speaker (no kind-7 word is sent, the batch's
/// heading is the region's own): each game's engine looks where it chooses from its own view, as before r921. Default on.
pub fn on() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    // (r921, 2026-12-21) default on; =0 off
    *ON.get_or_init(|| std::env::var("SK_LOOK_SERVER").map_or(true, |v| v != "0"))
}

#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Target {
    Nothing,
    /// a player (their own character on their screen, their body on the others')
    Player(u16),
    Npc(u32),
    Point([f32; 3]),
}

/// The engine's head-track slot the target sits in (HEAD_TRACK_TYPE).
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Why {
    Default = 0,
    Combat = 3,
    Dialogue = 4,
}

#[derive(Clone, Copy, PartialEq, Debug)]
pub struct Look {
    pub target: Target,
    pub why: Why,
    /// the heading the body is turned to (rad, 0 north, clockwise), when it turns
    pub turn: Option<f32>,
}

pub const NOTHING: Look = Look { target: Target::Nothing, why: Why::Default, turn: None };

/// A server-run NPC as its batch has it.
#[derive(Clone, Copy, Debug)]
pub struct Npc {
    pub form: u32,
    pub pos: [f32; 3],
    pub yaw: f32,
    pub dead: bool,
    pub fighting: bool,
    pub seated: bool,
}

/// A player in the NPC's space; `detected`: the NPC's detection of them is at least 1 (not known: seen).
#[derive(Clone, Copy, Debug)]
pub struct Seen {
    pub id: u16,
    pub pos: [f32; 3],
    pub detected: bool,
}

/// The engine's polar angle of the way from `from` to `to` (NiPoint3::GetPolarAngle: atan2(x, y); 0 north, clockwise).
pub fn bearing(from: [f32; 3], to: [f32; 3]) -> f32 {
    (to[0] - from[0]).atan2(to[1] - from[1])
}

/// `a` brought into -pi..pi.
pub fn wrap(a: f32) -> f32 {
    let tau = std::f32::consts::TAU;
    let r = a.rem_euclid(tau);
    if r > std::f32::consts::PI {
        r - tau
    } else {
        r
    }
}

fn dist2(a: [f32; 3], b: [f32; 3]) -> f32 {
    (0..3).map(|i| (a[i] - b[i]) * (a[i] - b[i])).sum()
}

/// +0x60F4D0: may `npc` look at `c` by default? `held`: `c` already is its target.
pub fn eligible(npc: &Npc, c: &Seen, held: bool) -> bool {
    c.detected && dist2(npc.pos, c.pos) <= MAX_DIST * MAX_DIST && wrap(bearing(npc.pos, c.pos) - npc.yaw).abs() <= if held { CONE_HELD } else { CONE }
}

/// The default pick among the players: the held one while eligible, else the nearest eligible (ties: the lower id).
pub fn pick(npc: &Npc, players: &[Seen], held: Option<u16>) -> Option<u16> {
    if let Some(h) = players.iter().find(|p| Some(p.id) == held) {
        if eligible(npc, h, true) {
            return held;
        }
    }
    players.iter().filter(|p| eligible(npc, p, false)).min_by(|a, b| dist2(npc.pos, a.pos).total_cmp(&dist2(npc.pos, b.pos)).then(a.id.cmp(&b.id))).map(|p| p.id)
}

/// The heading the body turns to for a dialogue target at `at`: none while seated, fighting or dead, or within the tolerance.
pub fn turn_to(npc: &Npc, at: [f32; 3]) -> Option<f32> {
    let b = bearing(npc.pos, at);
    (!npc.dead && !npc.fighting && !npc.seated && wrap(b - npc.yaw).abs() > TURN_TOL).then_some(b)
}

/// Two words a game would show the same way (a turn within the tolerance of the one told is not a new word).
pub fn same(a: &Look, b: &Look) -> bool {
    a.target == b.target
        && a.why == b.why
        && match (a.turn, b.turn) {
            (Some(x), Some(y)) => wrap(x - y).abs() <= TURN_TOL,
            (None, None) => true,
            _ => false,
        }
}

struct Held {
    look: Look,
    default: Option<u16>,
    talker: Option<u16>,
    hold_until: f64,
    next_pick: f64,
    sent: Look,
    sent_at: f64,
    seen: f64,
}

/// Every server-run NPC's look, kept between passes.
#[derive(Default)]
pub struct Looks {
    npcs: BTreeMap<u32, Held>,
    pub words: u64,
}

impl Looks {
    /// One pass over a space's NPC batch at `now`: `talkers` the player each NPC is in a conversation with, `fights` each fighting
    /// NPC's target. Returns the words to send to that space's games now (the changes, and the standing words due again).
    pub fn pass(&mut self, now: f64, npcs: &[Npc], players: &[Seen], talkers: &BTreeMap<u32, u16>, fights: &BTreeMap<u32, Target>) -> Vec<(u32, Look)> {
        let mut out = Vec::new();
        for n in npcs {
            let h = self.npcs.entry(n.form).or_insert(Held { look: NOTHING, default: None, talker: None, hold_until: now, next_pick: now, sent: NOTHING, sent_at: now, seen: now });
            h.seen = now;
            let here = |id: u16| players.iter().find(|p| p.id == id);
            let talker = talkers.get(&n.form).copied().filter(|&t| here(t).is_some());
            // a conversation's end leaves its player in the default slot with the hold armed
            if let (Some(was), None) = (h.talker, talker) {
                h.default = Some(was);
                h.hold_until = now + HOLD_S;
            }
            h.talker = talker;
            // the default target is cleared when its player is gone or no longer detected
            if h.default.is_some_and(|d| !here(d).is_some_and(|p| p.detected)) {
                h.default = None;
            }
            let fight = fights.get(&n.form).copied().filter(|t| *t != Target::Nothing);
            if now >= h.next_pick {
                h.next_pick = now + PICK_EVERY_S;
                if talker.is_none() && fight.is_none() && now >= h.hold_until {
                    if let Some(p) = pick(n, players, h.default) {
                        h.default = Some(p);
                        h.hold_until = now + HOLD_S;
                    }
                }
            }
            let look = if n.dead {
                NOTHING
            } else if let Some(t) = talker {
                Look { target: Target::Player(t), why: Why::Dialogue, turn: here(t).and_then(|p| turn_to(n, p.pos)) }
            } else if let Some(t) = fight {
                Look { target: t, why: Why::Combat, turn: None }
            } else if let Some(p) = h.default {
                Look { target: Target::Player(p), why: Why::Default, turn: None }
            } else {
                NOTHING
            };
            h.look = look;
            if !same(&h.sent, &look) || (look.target != Target::Nothing && now - h.sent_at >= REFRESH_S) {
                h.sent = look;
                h.sent_at = now;
                self.words += 1;
                out.push((n.form, look));
            }
        }
        // an NPC no batch has named for a while is forgotten (its word decays on the games by its TTL)
        self.npcs.retain(|_, h| now - h.seen <= TTL_S as f64);
        out
    }

    pub fn look(&self, form: u32) -> Option<Look> {
        self.npcs.get(&form).map(|h| h.look)
    }

    /// The heading `form`'s body is turned to now, if it is.
    pub fn yaw(&self, form: u32) -> Option<f32> {
        self.npcs.get(&form).and_then(|h| h.look.turn)
    }
}

/// The target as the wire's one number (the `target` fact's encoding): `PLAYER | id`, an NPC's form, 0.
pub fn target_value(t: Target) -> u32 {
    match t {
        Target::Player(id) => PLAYER | id as u32,
        Target::Npc(f) => f,
        Target::Nothing | Target::Point(_) => 0,
    }
}

/// ... and back from a fight's told target (fights.rs `target_of`).
pub fn target_of_value(v: u32) -> Target {
    match v {
        0 => Target::Nothing,
        v if v & 0xFF00_0000 == PLAYER => Target::Player((v & 0xFFFF) as u16),
        v => Target::Npc(v),
    }
}

const HEAD: usize = 12; // kNpcBatch: type u16, tick u32, space u32, count u16
const ENTRY: usize = 23; // form u32, pos 3 x f32, yaw i16, flags u8, furniture u32

/// The NPCs of an encoded NPC batch (simhost.rs `encode_npc_batch`), in order; None when the bytes are not one.
pub fn batch_npcs(b: &[u8]) -> Option<Vec<Npc>> {
    if b.len() < HEAD || (b.len() - HEAD) % ENTRY != 0 || u16::from_le_bytes([b[10], b[11]]) as usize != (b.len() - HEAD) / ENTRY {
        return None;
    }
    let f = |o: usize| f32::from_le_bytes([b[o], b[o + 1], b[o + 2], b[o + 3]]);
    Some(
        b[HEAD..]
            .chunks_exact(ENTRY)
            .enumerate()
            .map(|(i, e)| {
                let o = HEAD + i * ENTRY;
                let flags = e[18];
                Npc {
                    form: u32::from_le_bytes([e[0], e[1], e[2], e[3]]),
                    pos: [f(o + 4), f(o + 8), f(o + 12)],
                    yaw: i16::from_le_bytes([e[16], e[17]]) as f32 / 32767.0 * std::f32::consts::PI,
                    dead: flags & 1 != 0,     // kNpcDead
                    fighting: flags & 2 != 0, // kNpcCombat
                    seated: u32::from_le_bytes([e[19], e[20], e[21], e[22]]) != 0,
                }
            })
            .collect(),
    )
}

/// Writes `yaw` as the heading of the batch's `index`-th NPC.
pub fn set_yaw(b: &mut [u8], index: usize, yaw: f32) {
    let o = HEAD + index * ENTRY + 16;
    if o + 2 <= b.len() {
        b[o..o + 2].copy_from_slice(&crate::simhost::pack_yaw(yaw).to_le_bytes());
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn npc(yaw_deg: f32) -> Npc {
        Npc { form: 0x1347A, pos: [0.0, 0.0, 0.0], yaw: yaw_deg.to_radians(), dead: false, fighting: false, seated: false }
    }
    fn at(id: u16, bearing_deg: f32, dist: f32) -> Seen {
        let b = bearing_deg.to_radians();
        Seen { id, pos: [dist * b.sin(), dist * b.cos(), 0.0], detected: true }
    }

    /// The decompiled numbers: 400 units, 120 degrees either side (180 for the held target), detected.
    #[test]
    fn r921_eligible_is_the_engines_distance_cone_and_detection() {
        let n = npc(0.0);
        assert!(eligible(&n, &at(1, 0.0, 400.0), false) && !eligible(&n, &at(1, 0.0, 400.5), false), "400 units, not more");
        assert!(eligible(&n, &at(1, 119.0, 100.0), false) && eligible(&n, &at(1, -119.0, 100.0), false), "inside 120 degrees either side");
        assert!(!eligible(&n, &at(1, 121.0, 100.0), false) && !eligible(&n, &at(1, 180.0, 100.0), false), "outside the cone");
        assert!(eligible(&n, &at(1, 121.0, 100.0), true) && eligible(&n, &at(1, 180.0, 100.0), true), "all round for the target it holds");
        assert!(!eligible(&n, &Seen { detected: false, ..at(1, 0.0, 100.0) }, false), "an undetected player is not looked at");
        // the heading counts: the NPC facing east sees what is east of it
        assert!(eligible(&npc(90.0), &at(1, 200.0, 100.0), false) && !eligible(&npc(90.0), &at(1, -40.0, 100.0), false));
        assert_eq!((MAX_DIST, HOLD_S, PICK_EVERY_S), (400.0, 5.0, 1.0));
        assert!((CONE - 120f32.to_radians()).abs() < 1e-6 && (TURN_TOL - 5f32.to_radians()).abs() < 1e-6);
    }

    /// Several players: the held one while eligible (even behind), else the nearest eligible; nobody eligible: nobody.
    #[test]
    fn r921_pick_keeps_the_held_player_else_takes_the_nearest() {
        let n = npc(0.0);
        let ps = [at(1, 30.0, 300.0), at(2, -20.0, 150.0), at(3, 170.0, 50.0)];
        assert_eq!(pick(&n, &ps, None), Some(2), "the nearest in the cone (3 is nearer but behind)");
        assert_eq!(pick(&n, &ps, Some(1)), Some(1), "the held one stays");
        assert_eq!(pick(&n, &ps, Some(3)), Some(3), "a held one behind stays (180 degrees)");
        assert_eq!(pick(&n, &[at(1, 0.0, 900.0)], Some(1)), None, "out of reach: no pick");
        assert_eq!(pick(&n, &[at(4, 10.0, 100.0), at(2, -10.0, 100.0)], None), Some(2), "a tie goes to the lower id, whatever the order");
    }

    /// The order is the engine's slot order: a talk over a fight over the default; a dead NPC looks at nothing.
    #[test]
    fn r921_a_talker_then_a_fight_then_the_default() {
        let ps = [at(1, 10.0, 100.0), at(2, 90.0, 200.0), at(3, -60.0, 300.0)];
        let mut l = Looks::default();
        let n = npc(0.0);
        let (none, calm): (BTreeMap<u32, u16>, BTreeMap<u32, Target>) = Default::default();
        // nobody talks: the nearest eligible player, the same word whoever asks
        let w = l.pass(0.0, &[n], &ps, &none, &calm);
        assert_eq!(w, vec![(n.form, Look { target: Target::Player(1), why: Why::Default, turn: None })]);
        // player 2 talks: the NPC looks at 2 and its body turns to 2's bearing (90 degrees, east)
        let talk: BTreeMap<u32, u16> = [(n.form, 2)].into();
        let w = l.pass(0.1, &[n], &ps, &talk, &calm);
        assert_eq!(w.len(), 1);
        assert_eq!((w[0].1.target, w[0].1.why), (Target::Player(2), Why::Dialogue));
        assert!((w[0].1.turn.unwrap() - 90f32.to_radians()).abs() < 1e-4, "turned to its speaker");
        assert!((l.yaw(n.form).unwrap() - 90f32.to_radians()).abs() < 1e-4);
        // a fight's target while it talks: the talk still wins; without the talk the fight's target, no turn
        let fight: BTreeMap<u32, Target> = [(n.form, Target::Npc(0xABC))].into();
        assert!(l.pass(0.2, &[n], &ps, &talk, &fight).is_empty(), "no new word: the talk holds the head");
        let w = l.pass(0.3, &[Npc { fighting: true, ..n }], &ps, &none, &fight);
        assert_eq!(w, vec![(n.form, Look { target: Target::Npc(0xABC), why: Why::Combat, turn: None })]);
        assert_eq!(l.yaw(n.form), None, "turned back: the batch's own heading shows again");
        // dead: nothing, told once (it clears)
        let w = l.pass(0.4, &[Npc { dead: true, ..n }], &ps, &talk, &calm);
        assert_eq!(w, vec![(n.form, NOTHING)]);
        assert!(l.pass(0.5, &[Npc { dead: true, ..n }], &ps, &talk, &calm).is_empty(), "nothing is not repeated");
    }

    /// The body turns only past the 5-degree tolerance, and never seated or in a fight.
    #[test]
    fn r921_the_turn_is_past_five_degrees_standing_and_calm() {
        let n = npc(0.0);
        assert_eq!(turn_to(&n, at(1, 4.0, 100.0).pos), None, "within the tolerance: no turn");
        assert!((turn_to(&n, at(1, 6.0, 100.0).pos).unwrap() - 6f32.to_radians()).abs() < 1e-4);
        assert!((turn_to(&n, at(1, -135.0, 100.0).pos).unwrap() + 135f32.to_radians()).abs() < 1e-4, "behind and left: turned all the way");
        assert_eq!(turn_to(&Npc { seated: true, ..n }, at(1, 90.0, 100.0).pos), None, "a seated NPC turns its head only");
        assert_eq!(turn_to(&Npc { fighting: true, ..n }, at(1, 90.0, 100.0).pos), None);
        // a seated NPC in a talk: looked at, not turned
        let mut l = Looks::default();
        let s = Npc { seated: true, ..n };
        let w = l.pass(0.0, &[s], &[at(1, 90.0, 100.0)], &[(s.form, 1)].into(), &BTreeMap::new());
        assert_eq!(w, vec![(s.form, Look { target: Target::Player(1), why: Why::Dialogue, turn: None })]);
    }

    /// The timers: a pick once a second, a 5 s hold after one, the conversation's player kept 5 s after its end, a standing word sent
    /// again every REFRESH_S (the state reaches a game that arrives later), an unseen or absent target cleared.
    #[test]
    fn r921_the_hold_the_refresh_and_the_clears() {
        let n = npc(0.0);
        let (none, calm): (BTreeMap<u32, u16>, BTreeMap<u32, Target>) = Default::default();
        let mut l = Looks::default();
        // player 1 alone in front: picked at 0
        assert_eq!(l.pass(0.0, &[n], &[at(1, 0.0, 300.0)], &none, &calm).len(), 1);
        // player 2 comes nearer at 1 s: the hold keeps 1 until 5 s
        let both = [at(1, 0.0, 300.0), at(2, 0.0, 100.0)];
        for t in [1.0, 2.5, 4.9] {
            l.pass(t, &[n], &both, &none, &calm);
            assert_eq!(l.look(n.form).unwrap().target, Target::Player(1), "held at {t}");
        }
        // ... and after it the held one is still eligible, so it stays (the engine's 180-degree hold); once 1 walks out of reach, 2
        l.pass(5.1, &[n], &both, &none, &calm);
        assert_eq!(l.look(n.form).unwrap().target, Target::Player(1));
        let w = l.pass(10.2, &[n], &[at(1, 0.0, 900.0), at(2, 0.0, 100.0)], &none, &calm);
        assert_eq!(w.last().unwrap().1.target, Target::Player(2));
        // the standing word is sent again every REFRESH_S and not in between
        let p2 = [at(2, 0.0, 100.0)];
        assert!(l.pass(10.3, &[n], &p2, &none, &calm).is_empty() && l.pass(11.0, &[n], &p2, &none, &calm).is_empty());
        assert_eq!(l.pass(10.25 + REFRESH_S, &[n], &p2, &none, &calm), vec![(n.form, Look { target: Target::Player(2), why: Why::Default, turn: None })]);
        // its target sneaks out of its senses: cleared, and "nothing" is told
        let w = l.pass(13.0, &[n], &[Seen { detected: false, ..p2[0] }], &none, &calm);
        assert_eq!(w, vec![(n.form, NOTHING)]);
        // a talk with 3, then its end: 3 stays the default target for the hold though 2 is nearer
        let ps = [at(2, 0.0, 100.0), at(3, 100.0, 200.0)];
        l.pass(14.0, &[n], &ps, &[(n.form, 3)].into(), &calm);
        assert_eq!(l.look(n.form).unwrap().why, Why::Dialogue);
        let w = l.pass(15.0, &[n], &ps, &none, &calm);
        assert_eq!(w, vec![(n.form, Look { target: Target::Player(3), why: Why::Default, turn: None })], "the talk's end leaves its player, unturned");
        // the talker leaves the space mid-talk: the talk no longer holds the head
        l.pass(16.0, &[n], &ps, &[(n.form, 3)].into(), &calm);
        l.pass(16.1, &[n], &[ps[0]], &[(n.form, 3)].into(), &calm);
        assert_ne!(l.look(n.form).unwrap().target, Target::Player(3));
        // an NPC out of every batch for TTL_S is forgotten
        l.pass(40.0, &[], &ps, &none, &calm);
        assert_eq!(l.look(n.form), None);
    }

    /// (r1109, 12-28) Elenwen (000198BC, MQ101 alias 9) in Helgen's square, the numbers of build 474's story-suite log: taken at (19254, -78172)
    /// and walking her alias Travel 000A9DFE to 000A9DFD at (18856, -77808). Two players 90 units north and south of where she was TAKEN are behind
    /// her once she is on her way and past 400 units at its end: +0x60F4D0 gives no target, so no word is right. The same two beside where
    /// she STANDS: a word at the next pick.
    #[test]
    fn r1109_elenwen_walks_away_from_the_players_and_looks_at_those_beside_her_new_place() {
        let (from, to) = ([19254.0f32, -78172.0, 8476.0], [18855.8f32, -77808.0, 8470.0]);
        let yaw = bearing(from, to);
        let on = |f: f32| Npc { form: 0x198BC, pos: std::array::from_fn(|i| from[i] + (to[i] - from[i]) * f), yaw, dead: false, fighting: false, seated: false };
        let beside = |p: [f32; 3]| [90.0f32, -90.0].map(|d| Seen { id: if d > 0.0 { 4 } else { 5 }, pos: [p[0], p[1] + d, p[2]], detected: true });
        let (none, calm): (BTreeMap<u32, u16>, BTreeMap<u32, Target>) = Default::default();
        let mut l = Looks::default();
        for i in 0..=8 {
            let n = on(0.2 + 0.1 * i as f32);
            assert!(l.pass(i as f64, &[n], &beside(from), &none, &calm).is_empty(), "no word {} units on her way", dist2(n.pos, from).sqrt());
        }
        assert!(beside(from).iter().all(|p| dist2(on(1.0).pos, p.pos) > MAX_DIST * MAX_DIST), "at its end both are out of reach");
        // ... whatever way she faces when she stands, one of the two beside her is in her cone
        for deg in (0..360).step_by(15) {
            let mut l = Looks::default();
            let n = Npc { yaw: wrap((deg as f32).to_radians()), ..on(1.0) };
            let w = l.pass(0.0, &[n], &beside(to), &none, &calm);
            assert!(matches!(w[..], [(0x198BC, Look { target: Target::Player(4 | 5), why: Why::Default, turn: None })]), "facing {deg}: {w:?}");
        }
    }

    /// The batch's bytes: read as the encoder wrote them, and the turned heading written in place.
    #[test]
    fn r921_the_batch_is_read_and_its_heading_rewritten() {
        let npcs = [(0x1347Au32, [10.0f32, -20.0, 30.0], 0.5f32, 0u8, 0u32), (0x13480, [1.0, 2.0, 3.0], -1.0, 3, 0x5555)];
        let mut b = crate::simhost::encode_npc_batch(7, 0x3C, &npcs);
        let got = batch_npcs(&b).expect("a batch");
        assert_eq!(got.len(), 2);
        assert_eq!((got[0].form, got[0].pos, got[0].dead, got[0].fighting, got[0].seated), (0x1347A, [10.0, -20.0, 30.0], false, false, false));
        assert!((got[0].yaw - 0.5).abs() < 1e-3 && (got[1].yaw + 1.0).abs() < 1e-3);
        assert!(got[1].dead && got[1].fighting && got[1].seated);
        set_yaw(&mut b, 1, 2.0);
        let again = batch_npcs(&b).unwrap();
        assert!((again[1].yaw - 2.0).abs() < 1e-3 && (again[0].yaw - 0.5).abs() < 1e-3 && again[1].form == 0x13480);
        assert!(batch_npcs(&b[..b.len() - 1]).is_none() && batch_npcs(&[]).is_none());
        // the wire's target number is the target fact's
        assert_eq!(target_value(Target::Player(3)), 0x7F00_0003);
        assert_eq!(target_of_value(0x7F00_0003), Target::Player(3));
        assert_eq!((target_of_value(0), target_of_value(0x1347A)), (Target::Nothing, Target::Npc(0x1347A)));
    }
}
