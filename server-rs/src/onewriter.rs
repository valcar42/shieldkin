//! (r845, 12-18) One writer for an NPC's place. Each part of the server that moves NPCs streams its own (kNpcBatch): MQ101's ride
//! (carts.rs), the regions (streamnpcs.rs, interiors.rs), the story's puppets (storyactors.rs), the fights (fights.rs) and the inn's
//! sim (simhost.rs). A game draws a puppet where the LAST batch has it, so two parts streaming one NPC show it in two places in turn.
//! Leg 00 (batch-1218-2228/34e66556): the cart horses 000B9DF2 and 000BB971 were the ride's and the exterior alias region's (r628):
//! each game's cart jumped between the road and its start, and the party was never carried.
//! This finds such an NPC from the parts' own lists (the binary says each once: `one writer: ...`); who keeps it is each rule's own
//! (`carts::Ride::keeps`).

use std::collections::BTreeMap;

/// The NPCs two of `writers` (a part's name, the forms it streams) have at once: (form, the first part, the second).
pub fn twice(writers: &[(&'static str, Vec<u32>)]) -> Vec<(u32, &'static str, &'static str)> {
    let mut by: BTreeMap<u32, &'static str> = BTreeMap::new();
    let mut out = Vec::new();
    for (name, forms) in writers {
        for &f in forms {
            match by.get(&f) {
                Some(&first) if first != *name => out.push((f, first, *name)),
                Some(_) => {}
                None => {
                    by.insert(f, *name);
                }
            }
        }
    }
    out
}

/// (r904, 12-21) `SK_FIGHT_ONE_WRITER` (default on; 0: off): an NPC the fights drive is no region's. Its region gives it up in the pass
/// the fight starts, whatever started it. Build 457's probe ambush-wake-server (out/reports/r902/logs/amb): Bleak Falls' draugr
/// 000380B3/B5/B9 sat in their sarcophagi by the region's sim; the trigger box woke them and `fights::story_turned` started their
/// fights without the `npcs.take` every other start has (the detection, a blow, a hunt). `one writer: 000380B3 is streamed by a region
/// and by the fights at once`: every game drew each draugr in its sarcophagus (the region's batch, furniture 0003809A) and out of it
/// (the fights') in turn, and the host's report read `furniture: server=none Clara(#1)=0003809A` for 7.6 s.
pub fn fight_one_writer_on() -> bool {
    std::env::var("SK_FIGHT_ONE_WRITER").map_or(true, |v| v.trim() != "0") // (r904, 12-21)
}

/// (r904, `fight_one_writer_on`) The fights' NPCs a region still drives: each is taken from its region (main.rs `fights_take_regions`).
pub fn fights_take(on: bool, fights: &[u32], region_driven: impl Fn(u32) -> bool) -> Vec<u32> {
    if !on {
        return Vec::new();
    }
    fights.iter().copied().filter(|&f| region_driven(f)).collect()
}

#[cfg(test)]
mod tests {
    #[test]
    fn an_npc_two_parts_stream_is_named_once_a_pair() {
        let w = [("the ride", vec![1, 2]), ("a region", vec![2, 3, 3]), ("the story", vec![4])];
        assert_eq!(super::twice(&w), vec![(2, "the ride", "a region")]);
        assert!(super::twice(&w[1..]).is_empty());
    }

    #[test]
    fn a_region_gives_up_the_npc_a_fight_started_on() {
        use super::{fights_take, twice};
        // (r904) Bleak Falls' ambush: the region's sim holds the three draugr, the story turns them on the party, the fights start
        let (region, fights) = (vec![0x380B3, 0x380B5, 0x380B9, 0x380B7], vec![0x380B3, 0x380B5, 0x380B9, 0xFE00_0001]);
        let driven = |f: u32| region.contains(&f);
        // before (the switch off): nothing is taken, and each is two parts' at once
        assert!(fights_take(false, &fights, driven).is_empty());
        assert_eq!(twice(&[("a region", region.clone()), ("the fights", fights.clone())]).len(), 3);
        // after: the three are taken from the region; one writer each
        let take = fights_take(true, &fights, driven);
        assert_eq!(take, vec![0x380B3, 0x380B5, 0x380B9]);
        let left: Vec<u32> = region.iter().copied().filter(|f| !take.contains(f)).collect();
        assert!(twice(&[("a region", left), ("the fights", fights)]).is_empty());
    }
}
