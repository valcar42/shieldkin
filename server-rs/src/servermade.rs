//! (r1015, 2026-12-24, class AC) What a player DOES to a character: the server's word on it, the same whether the character was placed in
//! the plugins or made by the server at run time (NetId `FE......`; each game's own copy of it has another id, `FF......`, that means
//! nothing to anyone else). The wire names it by its NetId (client `npcs::ListId`); `Spot` is what the server's own tables have on it
//! (main.rs `act_target`), so an id no table has is nobody and is refused.
//!
//! - **Provoke** (`provoke`): the offending gesture (client Gestures.cpp) held at an NPC. Until r1015 the gesturing player's engine
//!   started the NPC's combat itself (`StartCombat`): one game ran a character, on one screen. Now the game asks (`shieldkin.coop provoke
//!   <id> #<n>`) and the server decides; its own fight (fights.rs `start_crime`: the provoker alone) is what every screen shows. No blow
//!   fell, so there is no crime and no bounty.
use std::collections::BTreeMap;

/// `SK_SERVER_PROVOKE` (r1015, 12-24; default ON, `=0` off): the server answers a game's `provoke`. Off: it is ignored, nothing fights.
pub fn provoke_on() -> bool {
    std::env::var("SK_SERVER_PROVOKE").map_or(true, |v| v != "0")
}

fn on(name: &str) -> bool {
    std::env::var(name).map_or(true, |v| v != "0")
}
/// `SK_MADE_TALK` (r1015, 12-24; default ON, `=0` off): a talk that names its person by a NetId is the server's conversation. Off: refused.
pub fn talk_on() -> bool {
    on("SK_MADE_TALK")
}
/// `SK_MADE_PRESS` (r1015, 12-24; default ON, `=0` off): a press on a server-made character runs its OnActivate here. Off: refused.
pub fn press_on() -> bool {
    on("SK_MADE_PRESS")
}
/// `SK_MADE_GIFT` (r1015, 12-24; default ON, `=0` off): a gift to a server-made character is taken. Off: refused.
pub fn gift_on() -> bool {
    on("SK_MADE_GIFT")
}
/// `SK_MADE_LOOT` (r1015, 12-24; default ON, `=0` off): the body of a server-made character has a loot key. Off: refused.
pub fn loot_on() -> bool {
    on("SK_MADE_LOOT")
}
/// `SK_MADE_POCKET` (r1015, 12-24; default ON, `=0` off): a server-made character is a pickpocket's target. Off: not judged.
pub fn pocket_on() -> bool {
    on("SK_MADE_POCKET")
}

/// `SK_MADE_ONE_BODY` (r1083, 12-27; default ON, `=0` off, as before): the story reference `made_ref` gives a server-made character when a
/// player acts on it (r1015) is a second name of the one body, the NetId's, and never a character of its own: made for a dead body it is
/// dead (its scripts and conditions read that), and the kept list holds no body under it (`second_name`). Off, build 472's
/// `fight-armed-bandit`: a dead wolf FE00E781 was pressed, the story made FD000089 for the press, alive and at no place, and when the
/// fight gave the corpse back ten seconds on the server KEPT FD000089 "at (0, 0, 0) in 00000000, no server driver".
pub fn one_body_on() -> bool {
    std::env::var("SK_MADE_ONE_BODY").map_or(true, |v| v.trim() != "0") // (r1083, 12-27) default on; 0: off
}

/// `SK_JOIN_SPAWN_PLACE` (r1091, 12-27; default ON, `=0` off, as before): a joining or resumed game is told each character the server made under
/// a NetId where it is now (`spawn_at`). Off: where it was first made, so that game puts a body there while the character is somewhere else
/// (r1024 already did this for a story-event quest's characters, main.rs `radiant_refresh`).
pub fn join_place_on() -> bool {
    std::env::var("SK_JOIN_SPAWN_PLACE").map_or(true, |v| v.trim() != "0") // (r1091, 12-27) default on; 0: off
}

/// (r1091) A kSpawn message (fights.rs `encode_spawn`; Protocol.h Spawn: type u16, NetId, base, space, x, y, z, yaw, kit) with its place changed,
/// everything else kept. One too short to hold a place comes back as it is.
pub fn spawn_at(bytes: &[u8], space: u32, pos: [f32; 3]) -> Vec<u8> {
    let mut v = bytes.to_vec();
    if let Some(at) = v.get_mut(10..26) {
        at[..4].copy_from_slice(&space.to_le_bytes());
        for (i, c) in pos.iter().enumerate() {
            at[4 + 4 * i..8 + 4 * i].copy_from_slice(&c.to_le_bytes());
        }
    }
    v
}

/// (r1083) Whether the story's `r` is only a name of a server-made body: `paired`, a NetId stands for it (main.rs `story_spawns`), and no
/// quest made it (`maker`: `Model::created_maker`). A quest's created character the server fights is that quest's own and is judged as
/// before; the NetId's body is judged under the NetId, so one alive with no driver is still said by the no-game-run bar.
pub fn second_name(on: bool, r: u32, paired: bool, maker: Option<u32>) -> bool {
    on && r >> 24 == 0xFD && paired && maker.is_none()
}

/// A character the server made, by either of its kinds of id: a NetId (FExxxxxx), or the story's own number of one a quest created
/// (FDxxxxxx, story.rs `is_story_made`). An act on one is judged the same whichever names it (main.rs `act_target`).
pub fn made(id: u32) -> bool {
    matches!(id >> 24, 0xFD | 0xFE)
}

/// (r1056) A spawn's NetId (FExxxxxx): the server's own, or one a player's game announced (Protocol.h MakeNetId).
pub fn net_id(id: u32) -> bool {
    id >> 24 == 0xFE
}

/// A number the next run of the server gives to another character: a NetId of the server's own counter (fights.rs `SERVER_NETID`), or the
/// story's (story.rs `bodies_record`: the next run numbers them anew). What a ledger kept under it is not the next one's.
pub fn of_this_run(id: u32) -> bool {
    id >> 16 == 0xFE00 || id >> 24 == 0xFD
}

/// A loot request (`shieldkin.arb req <pid> <seq> <class> <key>`) on a character the server made: (seq, key, its NetId).
pub fn loot_request(payload: &str) -> Option<(&str, &str, u32)> {
    let w: Vec<&str> = payload.split_whitespace().collect();
    let [_, seq, _, key] = w[..] else { return None };
    let id = u32::from_str_radix(key.strip_prefix("cont:")?, 16).ok()?;
    made(id).then_some((seq, key, id))
}

/// `payload` with every word that is the id `from` replaced by `to` (a conversation's `<npc>` words: the games know the NetId).
pub fn renamed(payload: &str, from: u32, to: u32) -> String {
    let from = format!("{from:08X}");
    payload.split(' ').map(|w| if w == from { format!("{to:08X}") } else { w.to_string() }).collect::<Vec<_>>().join(" ")
}

/// How far (units) a provoker may stand from where the server has the NPC. The client's `gesture.range` is 140 (the dev line's three
/// times that, 420); the rest is the poses' lag. A server bound, not the engine's.
pub const PROVOKE_REACH: f32 = 512.0;
/// The least time (s) between two provocations of one player: the gesture is held 1 s. A server bound against a flood.
pub const PROVOKE_GAP: f64 = 0.9;
/// How long (s) an answered request's number is remembered (a resend comes well inside it).
const SEEN_KEEP: f64 = 120.0;

/// A character as the server's own tables have it.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Spot {
    /// its NPC_ record
    pub base: u32,
    pub space: u32,
    pub pos: [f32; 3],
}

/// Whether a player at (`space`, `pos`) is within `reach` of `s`.
pub fn within(s: &Spot, space: u32, pos: [f32; 3], reach: f32) -> Result<(), String> {
    if s.space != space {
        return Err(format!("it is in {:08X}, the player in {space:08X}", s.space));
    }
    let d = s.pos.iter().zip(pos).map(|(a, b)| (a - b).powi(2)).sum::<f32>().sqrt();
    if d <= reach { Ok(()) } else { Err(format!("it is {d:.0} from the player (reach {reach})")) }
}

/// `<id hex> #<n>`.
pub fn parse_provoke(payload: &str) -> Option<(u32, u32)> {
    let mut w = payload.split_whitespace();
    let id = u32::from_str_radix(w.next()?, 16).ok().filter(|&f| f != 0)?;
    let n = w.next()?.strip_prefix('#')?.parse().ok()?;
    w.next().is_none().then_some((id, n))
}

/// What the server knows when a provocation is judged.
#[derive(Clone, Debug)]
pub struct Provoked {
    /// None: no table of the server's has the target
    pub at: Option<Spot>,
    pub space: u32,
    pub pos: [f32; 3],
    /// the asker is downed, or the party is voting
    pub player_out: bool,
    pub dead: bool,
    /// the party's ally in a fight, or a player's conjured creature
    pub ally: bool,
    /// the story holds it (its scene, its package) or the region's sim drives it: not taken from it for a gesture
    pub held: bool,
}

#[derive(Default)]
pub struct Provocations {
    last: BTreeMap<u16, f64>,
    seen: BTreeMap<(u16, u32), f64>,
    pub fights: u64,
    pub refused: u64,
}

impl Provocations {
    /// Is this request new (its number not answered yet, the player not flooding)? Err: why not.
    pub fn first(&mut self, player: u16, n: u32, now: f64) -> Result<(), &'static str> {
        self.seen.retain(|_, t| now - *t <= SEEN_KEEP);
        if self.seen.contains_key(&(player, n)) {
            return Err("answered already (a resend)");
        }
        if self.last.get(&player).is_some_and(|t| now - t < PROVOKE_GAP) {
            return Err("too soon after the last");
        }
        self.seen.insert((player, n), now);
        self.last.insert(player, now);
        Ok(())
    }

    /// A player's connection id is given up: another player may get it.
    pub fn forget(&mut self, player: u16) {
        self.last.remove(&player);
        self.seen.retain(|k, _| k.0 != player);
    }
}

/// Does the target turn on its provoker? Err: why not.
pub fn provoke(p: &Provoked) -> Result<(), String> {
    let Some(at) = &p.at else { return Err("no character of the server's has that id".into()) };
    if at.base == 0 || at.base == crate::crime::PLAYER_NPC {
        return Err("a player's body, or no record the server knows".into());
    }
    if p.player_out {
        return Err("the player is down, or the party is voting".into());
    }
    if p.dead {
        return Err("it is dead".into());
    }
    if p.ally {
        return Err("the party's ally".into());
    }
    if p.held {
        return Err("the story or the region's sim holds it: it lets the insult go".into());
    }
    within(at, p.space, p.pos, PROVOKE_REACH)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn asked() -> Provoked {
        Provoked { at: Some(Spot { base: 0x1347A, space: 0x3C, pos: [0.0; 3] }), space: 0x3C, pos: [120.0, 0.0, 0.0], player_out: false, dead: false, ally: false, held: false }
    }

    #[test]
    fn r1083_only_the_name_an_act_gave_a_server_made_body_is_no_character_of_its_own() {
        const WOLF: u32 = 0xFD00_0089;
        assert!(second_name(true, WOLF, true, None), "the pressed wolf's: its body is the NetId's");
        assert!(!second_name(false, WOLF, true, None), "SK_MADE_ONE_BODY=0: the old fault");
        assert!(!second_name(true, WOLF, true, Some(0x3372B)), "a quest's created character the server fights is judged as before");
        assert!(!second_name(true, WOLF, false, None), "one with no NetId is a character of its own");
        assert!(!second_name(true, 0xFE00_E781, true, None) && !second_name(true, 0x9_B0DD, true, None), "a NetId's body and a placed one always count");
    }

    #[test]
    fn r1015_a_provoked_character_turns_on_its_provoker_only_by_the_servers_rule() {
        assert_eq!(provoke(&asked()), Ok(()));
        let no = |f: &dyn Fn(&mut Provoked)| {
            let mut p = asked();
            f(&mut p);
            provoke(&p).is_err()
        };
        assert!(no(&|p| p.at = None), "an id no table of the server's has (a game's own FF id)");
        assert!(no(&|p| p.at.as_mut().unwrap().base = crate::crime::PLAYER_NPC), "a player's body");
        assert!(no(&|p| p.at.as_mut().unwrap().base = 0));
        assert!(no(&|p| p.dead = true) && no(&|p| p.ally = true) && no(&|p| p.held = true) && no(&|p| p.player_out = true));
        assert!(no(&|p| p.space = 0x3D), "another space");
        assert!(no(&|p| p.pos[0] = PROVOKE_REACH + 1.0), "a modified client's reach");
    }

    #[test]
    fn r1015_a_loot_request_names_a_made_body_and_a_conversation_is_told_by_the_net_id() {
        assert_eq!(loot_request("aaaaaaaa11111111 4 ownc cont:FE000001"), Some(("4", "cont:FE000001", 0xFE00_0001)));
        for other in ["aaaaaaaa11111111 4 ownc cont:00039655", "aaaaaaaa11111111 4 own item:FE000001", "aaaaaaaa11111111 4 ownc", "a 4 ownc cont:FF000800"] {
            assert_eq!(loot_request(other), None, "{other}");
        }
        assert_eq!(renamed("3 1 FD000002 000A0001 000A0002", 0xFD00_0002, 0xFE00_0001), "3 1 FE000001 000A0001 000A0002");
        assert_eq!(loot_request("aaaaaaaa11111111 4 cont cont:FD000035"), Some(("4", "cont:FD000035", 0xFD00_0035)), "a quest's created one too");
        assert!(made(0xFD00_0035) && made(0xFE00_0001) && !made(0x1_3485) && !made(0xFF00_0800) && !made(0xFC00_0001));
        assert!(of_this_run(0xFD00_0035), "the next run numbers a quest's characters anew");
        assert!(of_this_run(0xFE00_E796) && !of_this_run(0xFE01_0001) && !of_this_run(0x1_3485));
    }

    #[test]
    fn r1091_a_joiner_is_told_a_spawn_at_the_place_given_and_nothing_else_of_it_changes() {
        let mut first = crate::fights::encode_spawn(0xFE00_0001, 0x1_E79C, 0x3C, [-1744.0, -75668.0, 2957.0], 1.0);
        *first.last_mut().unwrap() = 1; // (one thing worn: a summoned one's kit stays)
        first.extend(0x1_2EB7u32.to_le_bytes());
        let mut want = crate::fights::encode_spawn(0xFE00_0001, 0x1_E79C, 0x1_526A, [-4154.0, -75700.5, 2960.0], 1.0);
        *want.last_mut().unwrap() = 1;
        want.extend(0x1_2EB7u32.to_le_bytes());
        assert_eq!(spawn_at(&first, 0x1_526A, [-4154.0, -75700.5, 2960.0]), want);
        assert_eq!(spawn_at(&first[..20], 0x3C, [0.0; 3]), first[..20], "a message with no whole place is left alone");
    }

    #[test]
    fn r1015_a_request_is_parsed_whole_and_answered_once() {
        assert_eq!(parse_provoke("FE000001 #7"), Some((0xFE00_0001, 7)));
        for bad in ["", "FE000001", "FE000001 7", "0 #7", "xyz #7", "FE000001 #x", "FE000001 #7 8"] {
            assert_eq!(parse_provoke(bad), None, "{bad:?}");
        }
        let mut p = Provocations::default();
        assert!(p.first(1, 7, 10.0).is_ok());
        assert!(p.first(1, 7, 12.0).is_err(), "a resend");
        assert!(p.first(2, 7, 10.1).is_ok(), "another player's own number");
        assert!(p.first(2, 8, 10.2).is_err(), "a flood");
        assert!(p.first(2, 9, 11.2).is_ok());
        p.forget(1);
        assert!(p.first(1, 7, 12.1).is_ok(), "the id is another player's now");
    }
}
