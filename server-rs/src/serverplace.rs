//! (r1075, 12-27) Where the SERVER has a character: one order of its own sources, asked before anything else.
//!
//! No game owns an NPC (norun.rs), so a row of main.rs `npc_owners` is never a game's report any more: only `Owners::keep` and `move_kept`
//! write one, always with owner 0 and no `last_report`. Such a row is where the server last KEPT the character: right while it is kept,
//! old once a driver took it, and missing for a character that always had a driver. So a site that asks "a report?" (`last_report`,
//! `owner != 0`) is answered no for ever, and one that takes `space`/`pos` may take an old place. The other half of the class reads the
//! story model's place alone (`Story::ref_place`), which follows the story's moves, load doors, escorts and flights, not a character a
//! region walks about its cell. out/reports/r1075/owners-audit.md has every site; tests/r1075_owner_reads.rs pins them.
use std::collections::BTreeMap;

pub type At = (u32, [f32; 3]);
pub type Places = BTreeMap<u32, At>;

/// The server's bodies by form: the first of `parts` that has one decides (main.rs `server_bodies`: `npc_server_place`'s order).
pub fn merge(parts: impl IntoIterator<Item = Vec<(u32, u32, [f32; 3])>>) -> Places {
    let mut out = Places::new();
    for (f, s, p) in parts.into_iter().flatten().filter(|b| b.1 != 0) {
        out.entry(f).or_insert((s, p));
    }
    out
}

/// The server's own place first; `old`: what the site read before (all it reads with its switch off).
pub fn first(on: bool, server: Option<At>, old: Option<At>) -> Option<At> {
    server.filter(|p| on && p.0 != 0).or(old)
}

/// A player's blow on a party foe (main.rs `on_hit`): the reach is measured, and the foe known, where the server has it. Off: a foe the
/// story holds that was never kept is "which no game has reported" and every blow on it is refused; one kept before is measured at its
/// old spot. Not a character the inn's sim drives: its blows are the sim's own (`blow_seen`).
pub fn hit_on() -> bool {
    std::env::var("SK_HIT_SERVER_PLACE").map_or(true, |v| v.trim() != "0") // (r1075, 12-27: a blow on a foe is judged where the server has it)
}

/// `SK_SCRIPT_KILL_LEFT_PLACE` (default on; 0: off, as r1147 had it): one a script kills while no driver has him lies where his region left him (his cell
/// unloaded, or behind a load door), not at the story's record of his place, which no region's walk moves. Read in the code, seen in no run.
pub fn kill_left_on() -> bool {
    std::env::var("SK_SCRIPT_KILL_LEFT_PLACE").map_or(true, |v| v.trim() != "0") // (r1163, 12-30) default on; 0: off
}

/// Where one a script killed lies (main.rs `script_killed`): the server's body, else where his region left him (`left`), else the story's record.
pub fn dead_at(on: bool, body: Option<At>, left: Option<At>, story: Option<At>) -> Option<At> {
    body.or(left.filter(|_| on)).or(story)
}

/// A pickpocket's reach, and where a caught victim's fight starts. Off: the story model's place, so one a region walked away from its
/// placed spot cannot be pickpocketed ("N from the thief").
pub fn pocket_on() -> bool {
    std::env::var("SK_POCKET_SERVER_PLACE").map_or(true, |v| v.trim() != "0") // (r1075, 12-27: a pocket is reached where the server has its owner)
}

/// The kept characters are bodies for the story's trigger volumes. Off: one its driver let go inside a volume is told to have left it,
/// and enters it again when a driver takes it back.
pub fn trig_kept_on() -> bool {
    std::env::var("SK_TRIG_KEPT_NPCS").map_or(true, |v| v.trim() != "0") // (r1075, 12-27: a kept character stays in the trigger volume it stands in)
}

/// The kept characters are in a shout's reach. Off: a shout passes through them.
pub fn shout_kept_on() -> bool {
    std::env::var("SK_SHOUT_KEPT_NPCS").map_or(true, |v| v.trim() != "0") // (r1075, 12-27: a shout reaches a kept character)
}

/// The space a package's seat is judged in is the one the story has the NPC in. Off: the space the plugin placed it in, so one the story
/// moved (Hadvar, placed at Helgen, in Alvor's house) is never held in a seat there.
pub fn seat_space_on() -> bool {
    std::env::var("SK_SEAT_STORY_SPACE").map_or(true, |v| v.trim() != "0") // (r1075, 12-27: a seat is judged in the space the story has the NPC in)
}

/// A story NPC's Hello is timed from its body. Off: from the story model's place, wherever a region has walked it since.
pub fn hello_on() -> bool {
    std::env::var("SK_HELLO_SERVER_PLACE").map_or(true, |v| v.trim() != "0") // (r1075, 12-27: a story NPC says Hello from where the server has it)
}

/// A forced greet is decided from the body of an NPC a region runs or the server keeps, and a greet lost with its holder's game may be
/// said again. Off: `greet_places`' first argument alone.
pub fn greet_on() -> bool {
    std::env::var("SK_GREET_DRIVEN_PLACE").map_or(true, |v| v.trim() != "0") // (r1075, 12-27: a forced greet starts from where the server has its NPC)
}

/// The witnesses indoors stand where the server has them. Off: where the story model has them, for one a region walks its placed spot.
pub fn detect_on() -> bool {
    std::env::var("SK_DETECT_SERVER_PLACE").map_or(true, |v| v.trim() != "0") // (r1075, 12-27: a witness indoors sees from where the server has it)
}

/// A dialogue line's conditions (GetDistance) read the server's bodies. Off: every kept row, old ones too.
pub fn talk_on() -> bool {
    std::env::var("SK_TALK_SERVER_POSITIONS").map_or(true, |v| v.trim() != "0") // (r1075, 12-27: a line's conditions read where the server has its NPCs)
}

/// A crime's guards come from the characters the server has now. Off: from every kept row, so a guard who has gone home since (dormant in
/// another cell) is taken into the thief's fight at the spot he was once kept at.
pub fn crime_kept_on() -> bool {
    std::env::var("SK_CRIME_KEPT_ONLY").map_or(true, |v| v.trim() != "0") // (r1075, 12-27: a crime's guards stand where the server has them now)
}

/// (`crime_kept_on`) Is this row a candidate: the character is kept there now (`kept`), or the switch is off.
pub fn crime_row(on: bool, kept: bool) -> bool {
    kept || !on
}

/// (`seat_space_on`) `story`: the space the story has the NPC in now; `placed`: the plugin's.
pub fn seat_space(on: bool, story: Option<u32>, placed: u32) -> u32 {
    story.filter(|&s| on && s != 0).unwrap_or(placed)
}

/// (`greet_on`) What `ForceGreets::pass` reads as each greeter's position. `old`: `greet_reports`'. Every greeter the server has a body
/// for gets an entry (its key also says it may greet again, round 301): the body's position while it is in the space the story has it
/// in; one the story itself holds (`story_held`) keeps the story's place, which its scene's or walk's goal is written to.
pub fn greet_places(on: bool, mut old: BTreeMap<u32, [f32; 3]>, greeters: impl IntoIterator<Item = u32>, bodies: &Places, story_held: impl Fn(u32) -> bool, story: impl Fn(u32) -> Option<At>) -> BTreeMap<u32, [f32; 3]> {
    if !on {
        return old;
    }
    for f in greeters {
        let Some(&(space, pos)) = bodies.get(&f) else { continue };
        match story(f) {
            Some((s, p)) if s != space || story_held(f) => old.insert(f, p),
            _ => old.insert(f, pos),
        };
    }
    old
}

/// (`talk_on`) What a line's conditions read as positions. `rows`: every kept row, old or not.
pub fn talk_positions(on: bool, rows: impl IntoIterator<Item = (u32, [f32; 3])>, bodies: &Places) -> BTreeMap<u32, [f32; 3]> {
    if on { bodies.iter().map(|(&f, b)| (f, b.1)).collect() } else { rows.into_iter().collect() }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::hits::{Hit, Hits, Verdict, FLAG_FOE};

    const TAMRIEL: u32 = 0x3C;
    const ALVORS: u32 = 0x0001_3480;

    #[test]
    fn r1075_the_first_server_source_decides_and_an_unknown_space_is_none() {
        let m = merge([vec![(1, TAMRIEL, [1.0; 3])], vec![(1, TAMRIEL, [9.0; 3]), (2, 0, [2.0; 3])], vec![(2, ALVORS, [3.0; 3])]]);
        assert_eq!((m[&1], m[&2]), ((TAMRIEL, [1.0; 3]), (ALVORS, [3.0; 3])));
        assert_eq!(first(true, Some((0, [1.0; 3])), Some((TAMRIEL, [2.0; 3]))), Some((TAMRIEL, [2.0; 3])));
    }

    /// A story-held bandit no server list ever kept, struck from 90 units; and one kept 1,300 units off before the story took it.
    #[test]
    fn r1075_a_blow_on_a_foe_lands_where_the_server_has_it() {
        let hit = || Hit { target: 0x0003_9FC1, dmg: 12.0, kind: 'm', base: 9.0, flags: FLAG_FOE, src: 0, power: 0.0 };
        let (me, body) = ((TAMRIEL, [22_000.0, -46_000.0, 0.0]), Some((TAMRIEL, [22_090.0, -46_000.0, 0.0])));
        for (row, on, lands) in [(None, true, true), (None, false, false), (Some((TAMRIEL, [23_300.0, -46_000.0, 0.0])), true, true), (Some((TAMRIEL, [23_300.0, -46_000.0, 0.0])), false, false)] {
            let at = first(on, body, row);
            let v = Hits::default().check(1.0, 1, Some(me), at, at.is_some(), hit());
            assert_eq!(matches!(v, Verdict::Relay(_)), lands, "row {row:?}, on {on}: {v:?}");
        }
    }

    /// Hadvar: the plugin has him at Helgen (Tamriel), the story in Alvor's house; his package's chair is there.
    #[test]
    fn r1075_a_seat_is_judged_in_the_space_the_story_has_the_npc_in() {
        let ok = |on| crate::forcegreet::seat_hold(0x0001_3481, ALVORS, seat_space(on, Some(ALVORS), TAMRIEL), None, true).is_ok();
        assert!(ok(true) && !ok(false));
        assert_eq!(seat_space(true, None, TAMRIEL), TAMRIEL, "the story has no place: the plugin's");
    }

    /// A greeter a region walked 900 units from its placed spot, in no kept row; one the story holds; one in another space than its body.
    #[test]
    fn r1075_a_greet_reads_the_servers_body() {
        let bodies = merge([vec![(1, ALVORS, [900.0, 0.0, 0.0]), (2, ALVORS, [50.0, 0.0, 0.0]), (3, TAMRIEL, [7.0, 0.0, 0.0])]]);
        let story = |f: u32| Some((ALVORS, [f as f32, 0.0, 0.0]));
        let at = |on| greet_places(on, BTreeMap::new(), [1, 2, 3, 4], &bodies, |f| f == 2, story);
        assert_eq!(at(true), BTreeMap::from([(1, [900.0, 0.0, 0.0]), (2, [2.0, 0.0, 0.0]), (3, [3.0, 0.0, 0.0])]));
        assert!(at(false).is_empty(), "off: no entry, so the pass measures 1 from its placed spot and never lets a lost greet be said again");
    }

    #[test]
    fn r1075_a_lines_conditions_read_the_body_not_an_old_row() {
        let bodies = merge([vec![(1, TAMRIEL, [500.0, 0.0, 0.0])]]);
        let rows = || [(1, [0.0; 3])];
        assert_eq!((talk_positions(true, rows(), &bodies)[&1][0], talk_positions(false, rows(), &bodies)[&1][0]), (500.0, 0.0));
    }

    /// A pocket: the villager stands 60 from the thief, 1,400 from the spot the plugin placed him at (pickpocket.rs REACH).
    #[test]
    fn r1075_a_pocket_is_reached_where_its_owner_stands() {
        let (thief, body, placed) = ([1000.0f32, 0.0, 0.0], Some((TAMRIEL, [1060.0, 0.0, 0.0])), Some((TAMRIEL, [2400.0, 0.0, 0.0])));
        let d = |on| (first(on, body, placed).unwrap().1[0] - thief[0]).abs();
        assert!(d(true) <= crate::pickpocket::REACH && d(false) > crate::pickpocket::REACH);
    }

    /// A Whiterun guard kept at the gate, then dormant in the barracks: his row still says the gate.
    #[test]
    fn r1075_a_guard_who_went_home_answers_no_crime_from_his_old_spot() {
        use crate::norun::{Kept, Owners, Path};
        let (guard, gate) = (0x000D_1987, [19_000.0, -7_400.0, -3_600.0]);
        let mut o = Owners::new();
        o.keep(guard, Kept { space: TAMRIEL, pos: gate, yaw: 0.0, furniture: 0, since: 1.0, path: Path::FirstClaim, from: 1 });
        let cands = |o: &Owners, on| o.iter().filter(|(&f, _)| crime_row(on, o.keeps(f))).count();
        assert_eq!(cands(&o, true), 1, "kept there: he answers");
        o.drop_kept(|f| f == guard);
        assert_eq!((cands(&o, true), cands(&o, false), o[&guard].pos), (0, 1, gate));
    }

    /// A villager his region let go inside MQ101's box 000B817D: kept there, he has not left it, and a shout there reaches him.
    #[test]
    fn r1075_a_kept_character_stays_in_its_volume_and_in_a_shouts_reach() {
        use crate::storytrig::Triggers;
        let (npc, volume, inside) = (0x0001_3482, 0x000B_817D, [18_074.9, -81_334.2, 8_400.0]);
        for on in [true, false] {
            let mut t = Triggers::new(&[(volume, TAMRIEL, [18_074.9, -81_334.2, 8_467.9], [0.0; 3], ([634.48, 284.36, 275.97], false))]);
            assert_eq!(t.npc_pose(npc, TAMRIEL, inside, |_| true).len(), 1, "his region walks him in");
            // his region lets him go there: kept, no driver
            let kept: Vec<_> = if on { vec![(npc, TAMRIEL, inside)] } else { Vec::new() };
            let bodies = crate::storytrig::bodies(kept.clone(), &[], &Default::default(), true, |_| false);
            let present = bodies.iter().map(|b| b.0).collect();
            let left = t.npcs_kept(&present);
            assert_eq!(left.len(), usize::from(!on), "on {on}: he never left it: {left:?}");
            assert_eq!(crate::voice::targets(TAMRIEL, &kept, &[], &[]).len(), usize::from(on), "on {on}: in the shout's reach");
        }
    }
}
