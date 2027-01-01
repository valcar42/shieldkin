//! (r1099, 12-27) A character that goes through a load door: who has him on the far side, and where he is going behind it.
//!
//! Origin: dev/d474a's travel-far-ivarstead (27 Dec), FAIL on `no-game-run: 5 NPC(s) with no server driver, held standing`: the warlock
//! 000E68B1 and four of his elementals (000E68B5 000E68B6 000E68B7 000E68BA) by the caves 0001527D and 00034955. Their package
//! DefaultMasterPackage 0003EAB9 goes by their linked markers, which are INSIDE the caves (000E68B1's 0006044B in 0001527D), so walking in is
//! the engine's own. Two faults of the server's followed:
//! 1. the schedule read the package's place as its first Location input, the Sandbox leaf's editor location outdoors (`I 0003EAB8 1A Location
//!    loc=3,0,512`), and walked them out again three seconds later (`walks on through a load door to 0000003C`): `SK_DOOR_GOAL`;
//! 2. the region outside judged them on facts nobody had asked the story for (`did not take him at the door: the conditions read what the
//!    server doesn't know: GetActorValue: actor values`: 0004E4BB, first in their list, asks actor value 77), 488 times to the run's end, while
//!    every game near showed the body at the door: `SK_DOOR_FACTS_FIRST`. r849 closed the same order for the regions' queues, r1090 for an
//!    interior's own residents; the doors were left.
//!
//! Neither was any game told where they had gone: `SK_DOOR_TOLD`. And the rule for every other reason a region may refuse one at a door: `SK_DOOR_WAITS`.

fn on(var: &str) -> bool {
    std::env::var(var).map_or(true, |v| v.trim() != "0")
}

/// (r1099, 12-27) `SK_DOOR_FACTS_FIRST` (default on; 0: off, as before): a region asked to take one who came through a load door has the story's
/// facts about him (his actor values, faction ranks, the rest his packages' conditions read) before it judges them.
pub fn facts_first_on() -> bool {
    on("SK_DOOR_FACTS_FIRST") // (r1099, 12-27) default on; 0: off
}

/// (r1099, 12-27) `SK_DOOR_GOAL` (default on; 0: off, as before): one behind a load door with no player there walks on to the place his region
/// was taking him, while his package is still that one. Only where the schedule's own answer for the package is in another space
/// than every place the region's package goes by: elsewhere the schedule's answer stands.
pub fn goal_on() -> bool {
    on("SK_DOOR_GOAL") // (r1099, 12-27) default on; 0: off
}

/// (r1099, 12-27) `SK_DOOR_WAITS` (default on; 0: off, as before): one the far side's region refuses, where a player's game has that place loaded,
/// does not come out there: he waits on this side of the door with the driver he has (or, with no player on this side, unseen on the
/// server's list), and is asked again each second. Before, he was put down on the far side with no driver, a body standing in the games.
/// Not for one on a quest's packages (`Through::stack`): his far side is the story's to give a driver to (interiors.rs `drive`).
pub fn waits_on() -> bool {
    on("SK_DOOR_WAITS") // (r1099, 12-27) default on; 0: off
}

/// (r1099, 12-27) `SK_DOOR_TOLD` (default on; 0: off, as before): one who went through a load door into a space no player's game has loaded is
/// told to every game there in that tick (main.rs `away_dormant`: the puppet list and `shieldkin.npc place`), so each puts its copy away. Before,
/// he only fell out of the puppet list: no game was told where he went until one of them reported the body it still had at the door
/// (behind_door_wire.py: 15 of 15 never told).
pub fn told_on() -> bool {
    on("SK_DOOR_TOLD") // (r1099, 12-27) default on; 0: off
}

/// (r1099, 12-27) `SK_DOOR_FOUND` (default on; 0: off, as before): one behind a load door is taken by the place's region in the tick a player's game
/// has the place loaded. Before, at the next look of once a second: up to a second of a body with no driver beside the one who came in.
pub fn found_on() -> bool {
    on("SK_DOOR_FOUND") // (r1099, 12-27) default on; 0: off
}

/// Where load `door` comes out: (space, place, heading).
pub fn far_side(store: &sk_sim::nav::store::Store, door: u32) -> Option<(u32, [f32; 3], f32)> {
    let d = store.doors.get(&door)?;
    let space = store.worlds.iter().find(|(_, &c)| c == d.dest_cell).map(|(&w, _)| w).or((d.dest_cell == 0xD74).then_some(0x3C)).unwrap_or(d.dest_cell);
    Some((space, d.dest_pos, d.dest_rot_z))
}

/// Of the places a package goes by (`places`: the tree's own starts first), the one to walk on to behind a door that comes out in `dest`,
/// when the schedule has the package's place in `schedule`: the first in `dest`, else the first. None: no place, or the schedule's space is
/// one of theirs (its answer stands).
pub fn goal_of(places: &[(u32, [f32; 3])], dest: u32, schedule: Option<u32>) -> Option<(u32, [f32; 3])> {
    if places.iter().any(|p| Some(p.0) == schedule) {
        return None;
    }
    places.iter().find(|p| p.0 == dest).or(places.first()).copied()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn r1099_the_goal_is_the_regions_only_where_the_schedule_has_another_space() {
        let (cave, out) = ((0x1527D, [1821.5, 517.6, 51.4]), (0x3C, [1.0, 2.0, 3.0]));
        assert_eq!(goal_of(&[cave], 0x1527D, Some(0x3C)), Some(cave), "the warlock's marker in the cave, the schedule's place outdoors");
        assert_eq!(goal_of(&[cave], 0x1527D, Some(0x1527D)), None, "the schedule agrees: its place stands");
        assert_eq!(goal_of(&[out, cave], 0x1527D, None), Some(cave), "the space the door comes out in first");
        assert_eq!(goal_of(&[], 0x1527D, None), None);
    }
}
