//! (r847, 12-19) HARD RULE (the owner; CLAUDE.md): the server never lets a player's game run a character, for any reason. The table of who runs each NPC a game
//! reports, and the one way into it: `Owners::grant`. Nothing else can make a game an NPC's owner: the table's fields are private and
//! it is read through `Deref` (there is no `DerefMut`), and the message that tells a game it owns an NPC (`net::npc_owned`) is made only
//! here, from a `Grant` only `grant` can make (tests/r847_no_game_run.rs checks both at source level).
//!
//! `grant` refuses every game, whatever the path (`Path`), with no exception by class, no grace period and no fallback. An NPC no server driver has is KEPT by the
//! server instead: every game is told it is the server's puppet (`shieldkin.npc server`, the list a game never releases to its own AI),
//! the server streams it standing at its place, and says so once with its name, class and reason (`no-game-run: KEPT ...`). A driver that
//! takes it later (a region, the story, a fight, the ride) gets it (`no-game-run: ... driven by the server after ...`); a driver that lets
//! one go leaves it kept, not free. A dead one has no AI to run: no body is streamed, its death goes the way it did.
//!
//! A player's own body is not an NPC (kPlayerPose, never in this table). A summon, a follower, a horse and an actor a game spawned at run
//! time are NPCs here like any other: with no server driver they stand.

use std::collections::{BTreeMap, BTreeSet};
use std::ops::Deref;

// (r883, 12-20) The rule has no off-switch: `SK_NO_GAME_RUN` (r847's `on()`, "only for a test that compares the old server with this
// one") is gone with the owner paths it kept alive (main.rs's NPC batch loop after the kept branch: the claim space, the region and
// alias holds, ownership::decide, the grant, the relay of a game's stream; tests/r847_no_game_run.rs `the_game_run_path_is_gone`).

/// (r954, 12-22) `SK_KEPT_NOT_DEAD` (default on; 0: off, as before): a game's report of a living NPC the server's own record has dead (its
/// death fact, the ledger, a fight's end or the story's world) keeps no body: `main.rs tick_kept` drops a dead one 1/15 s later by the same
/// record, but until then the server held a dead man standing, told that game he was its puppet, and the no-game-run bar counted him.
/// Build 458, 00lv hostless (batch-1222-1215): 0004D36C, dead in the server's restored world, reported alive by Freya's game before it had
/// put the death on. The hosted run passed because no game's report came first: the order of the joins decided it.
pub fn kept_not_dead_on() -> bool {
    std::env::var("SK_KEPT_NOT_DEAD").map_or(true, |v| v.trim() != "0") // (r954, 12-22)
}

/// (r954) May a report of a living NPC keep a body? Not one the server has dead, unless it is kept already (`tick_kept` drops that one).
pub fn living_report_keeps(on: bool, kept: bool, recorded_dead: bool) -> bool {
    !on || kept || !recorded_dead
}

#[cfg(test)]
mod r954 {
    #[test]
    fn a_living_report_of_one_the_server_has_dead_keeps_no_body() {
        assert!(!super::living_report_keeps(true, false, true), "0004D36C: dead by the server's record");
        assert!(super::living_report_keeps(true, false, false), "a living one with no driver is still kept");
        assert!(super::living_report_keeps(true, true, true), "one kept already is tick_kept's to drop");
        assert!(super::living_report_keeps(false, false, true), "SK_KEPT_NOT_DEAD=0: the old fault");
    }

    /// The keep path asks the server's record before anything can hold the body.
    #[test]
    fn the_keep_path_asks_the_servers_record_first() {
        let src = include_str!("main.rs");
        let f = &src[src.find("fn keep_reported(").expect("keep_reported")..];
        let f = &f[..f.find("\n    }\n").expect("its end")];
        let ask = f.find("living_report_keeps(").expect("the record is asked");
        assert!(ask < f.find("self.npc_owners.keep(").expect("the keep"));
        assert!(ask < f.find("self.sim_told.insert(").expect("the tell"));
    }
}

/// (r866, 12-20) `SK_KEPT_YIELDS` (default on; 0: off): a kept NPC leaves the kept list in the same pass a server driver takes it
/// (`Owners::yield_to`, main.rs `kept_yields`, after the regions' pass and before every read of the writers), not at the next 15 Hz
/// `drivers` look. Off, both the driver and the kept list held it until then: the PC's story suite (a game running beside it) saw
/// "two writers: 0002E9A3, 0002EA13, 000CC58E (a region and the kept (norun.rs))" on build 456.
pub fn kept_yields_on() -> bool {
    std::env::var("SK_KEPT_YIELDS").map_or(true, |v| v.trim() != "0") // (r866, 12-20)
}

/// (r868, 12-20) `SK_KEPT_DORMANT` (default on; 0: off): an NPC a server driver let go (or the server's own look kept) whose place is in no
/// cell any player's game has attached (story `place_attached`: an interior a member is in, an exterior within the loaded grid of one) has
/// no body on any screen, and the engine runs no AI for an actor of an unloaded cell: it is not kept standing (there is nothing to hold),
/// it stays the server's as data, and the driver of its cell takes it when a player comes (a game that loads it first reports it and is
/// kept as before: never a game's). Off, the regions' parked actors and an interior's actors after the party left it were KEPT
/// "with no server driver": build 456's sections 160-180 (the ride's bandits and wisps behind it, "parked: its cell unloaded") and
/// 560-30 (the keep's corpses, prisoners and spiders after the party came out).
pub fn dormant_on() -> bool {
    std::env::var("SK_KEPT_DORMANT").map_or(true, |v| v.trim() != "0") // (r868, 12-20)
}

/// (r868, `dormant_on`) Whether an NPC last at `place` (None: unknown, or a game reported it) is dormant: in no attached cell.
pub fn dormant(on: bool, place: Option<(u32, [f32; 3])>, attached: impl Fn(u32, [f32; 3]) -> bool) -> bool {
    on && place.is_some_and(|(s, p)| s != 0 && !attached(s, p))
}

/// (r918, 12-21) `SK_LET_GO_SEAT` (default on; 0: off): an NPC a server driver lets go is kept in the furniture the server's ledger has
/// it in (`Owners::drivers`' `seat`; docs/design/npc-authority.md "Takeovers start from the server's state": the kept list's let-go).
/// Off: kept in no furniture, whatever the ledger says (it stood up on every screen). Its heading is still 0: not this switch's.
pub fn let_go_seat_on() -> bool {
    std::env::var("SK_LET_GO_SEAT").map_or(true, |v| v.trim() != "0") // (r918, 12-21)
}

/// (r980, 12-23) `SK_KEPT_SHOWN` (default on; 0: off): an NPC a game reported, whose place on the server no player's game can still show
/// (`may_show`), is not kept standing: there is no body on any screen, it is the server's as data and its cell's driver has it when a
/// player comes. Off, it stood on the kept list for the rest of the run: build 459's Bolli 00019DD7 and Hofgrir 00019DFE in houses no
/// player was in, the prey 000DC554 / 000DC555 and 00105A3F of cells the party had left.
pub fn kept_shown_on() -> bool {
    std::env::var("SK_KEPT_SHOWN").map_or(true, |v| v.trim() != "0") // (r980, 12-23) default on; 0: off
}

/// (r980, `kept_shown_on`) May some player's game still show a body at `pos` in `space`? An interior: a member is in it. Outside: within
/// the loaded grid (uGridsToLoad 5: two cells each way) round a centre that may lag the member's own cell by one (worldstream.rs
/// `lag_ring_on`), so three. STAND-IN (r983): the 5 is the engine's default (a player's own ini may raise it, and no game tells the server
/// its value) and the one cell of lag is worldstream.rs's allowance, not a decompiled number. EVERY member's game is asked: one that has left the cell does not end it for one that has not.
pub fn may_show(party: &[(u32, [f32; 3])], space: u32, pos: [f32; 3], interior: bool) -> bool {
    let cell = |p: &[f32; 3]| ((p[0] / 4096.0).floor() as i32, (p[1] / 4096.0).floor() as i32);
    let (x, y) = cell(&pos);
    party.iter().any(|(s, p)| *s == space && (interior || (cell(p).0 - x).abs() <= 3 && (cell(p).1 - y).abs() <= 3))
}

/// (r1121, 12-29) `SK_LET_GO_MOVED_BACK` (default on; 0: off, as before): `SK_LET_GO_MOVED` holds for one the story brought BACK to the space it
/// had him in when his driver took him. Leg 06 on batch-1229-1635: the story actors took Frodnar 0001348B in his house 000133C7, walked him out
/// to Dorthe (0000003C), and his walk home ended ("every game told (MoveToMyEditorLocation)"); home was where he had been taken, so "no move",
/// and a body with no driver stood outside his door for 29.8 s and at the verdict, while the server had him inside.
pub fn let_go_moved_back_on() -> bool {
    std::env::var("SK_LET_GO_MOVED_BACK").map_or(true, |v| v.trim() != "0") // (r1121, 12-29) default on; 0: off
}

/// (r980, 12-23) `SK_LET_GO_MOVED` (default on; 0: off): an NPC a driver lets go because the server has it in another space now (it went
/// through a load door, or the story moved it, after that driver took it) is kept where the server has it (`Owners::moved_on`), and not
/// at all when no player's game has that place's cell attached (`SK_KEPT_DORMANT`). Off, a body was left standing at the old place while
/// the server had the NPC elsewhere: build 459's largest class of kept-to-the-end characters (14 of 56 runs). Gerdur 00013489, whose
/// alias Travel ended inside her house 000133C7, stood on outside it (22269, -46875) on every screen; Balimund 00019DF1 went through load
/// door 00053099 and stood on before it in Riften.
pub fn let_go_moved_on() -> bool {
    std::env::var("SK_LET_GO_MOVED").map_or(true, |v| v.trim() != "0") // (r980, 12-23) default on; 0: off
}

/// (r868, 12-20) `SK_LET_GO_HANDOVER` (default on; 0: off): when the story actors let an NPC go, the interiors' pass that would take it runs
/// in the same frame (main.rs), not at its next once-a-second turn: no gap with no server driver. Off, section 460-500 on build 456's fix
/// ended with FD000008 KEPT, let go by the story actors 0.3 s before the region's turn.
pub fn let_go_handover_on() -> bool {
    std::env::var("SK_LET_GO_HANDOVER").map_or(true, |v| v.trim() != "0") // (r868, 12-20)
}

/// (bench act1-sims, 12-26) `SK_LET_GO_AWAY_MOVED`, default on; 0: off, as before: an NPC its region walked through a load door is "moved
/// on" (`SK_LET_GO_MOVED`) only when the story did not have it in that space already when the region took it. The region's own record of
/// one behind a load door (streamnpcs.rs `away_places`) is the server's driver saying where it took him: with this, that record alone is
/// the move, whatever the story had at the take (`Owners::went_away`). Origin: section-03-mq103-180-182's sim on 5cc038b3d (build 468),
/// sim-1225-232502: the story walked Anoriath 0001A680 into the Drunken Huntsman 000165B7 before the party came (his own package
/// 00091503, "every game told (MoveTo)"), Whiterun's region then adopted him at the place the seed gave it, outside at his stall, and
/// walked him to the same house: "interiors: 0001A680: through load door 000252CB from 0001A26F to 000165B7 at (64, -832, 68)". The
/// story's space at the take was the house, so r980's rule read "the data's place is no move" (written for Sven, whom nothing had walked
/// anywhere) and his body was KEPT standing at the door, "no server driver: an exterior actor the region has not adopted (the server has
/// it behind a load door)", to the run's end: the lane's no-game-run FAIL.
pub fn let_go_away_moved_on() -> bool {
    std::env::var("SK_LET_GO_AWAY_MOVED").map_or(true, |v| v.trim() != "0") // (bench act1-sims, 12-26) default on; 0: off
}

/// (r1070, 12-26) `SK_KEPT_FOLLOWS_AWAY` (default on; 0: off, as before): a body kept where a game reported the NPC goes with the server's
/// record of an NPC who went through a load door (streamnpcs.rs `away_place`) once that record has him in another space: his schedule took
/// him home while the party stood by. Only an alias's kept body followed the story before, so an ordinary character's stood on outside, with
/// no driver, to the scene's end, the server having him indoors ("the server has it behind a load door"). The class of build 469's Gerdur
/// 00013489 (travel-leave-ustengrav), with streamnpcs.rs `SK_AWAY_ALIAS_OVER`.
pub fn kept_follows_away_on() -> bool {
    std::env::var("SK_KEPT_FOLLOWS_AWAY").map_or(true, |v| v.trim() != "0") // (r1070, 12-26) default on; 0: off
}

/// (r1070, `kept_follows_away_on`) Where a body kept in `kept` goes: the server's own record of him (`away`) when that is another space.
pub fn kept_follows_away(on: bool, kept: u32, away: Option<(u32, [f32; 3])>) -> Option<(u32, [f32; 3])> {
    away.filter(|a| on && a.0 != 0 && a.0 != kept)
}

#[cfg(test)]
mod r1070_away {
    use super::*;
    /// Gerdur 00013489, kept outside in Riverwood while her schedule takes her into her house 000133C7.
    #[test]
    fn a_kept_body_goes_with_the_servers_record_through_the_door() {
        let house = (0x133C7, [0.0, 0.0, 0.0]);
        assert_eq!(kept_follows_away(true, 0x3C, Some(house)), Some(house));
        assert_eq!(kept_follows_away(false, 0x3C, Some(house)), None, "SK_KEPT_FOLLOWS_AWAY=0: she stands on outside");
        assert_eq!(kept_follows_away(true, 0x3C, Some((0x3C, [9.0; 3]))), None, "the same space: her region's to take");
        assert_eq!(kept_follows_away(true, 0x3C, None), None, "no record of her behind a door");
    }
}

/// (coordinator, 12-25, class AT) `SK_REGION_LET_GO_WALKS` (default on; 0: off, as before): when an exterior alias region lets an actor go (its
/// quest ended, or it left the party's reach), the story's own walks are offered it in the same pass (main.rs `tick_interiors_live`: the
/// away look, `simhost::alias_walks`), not at their next once-a-second turn, and one they took is not kept in the pass before the story
/// actors make it their puppet (`taken_by_walks`). The mirror of `SK_LET_GO_HANDOVER`, which hands the other way. Origin: the 467 line's
/// sims, section 00 560-30 on dev/c467g (sim-1225-163529-p3, 16:37Z): MQ101 ended, the story actors let the headsman go, the interiors'
/// pass that took its turn at once let Elenwen 000198BC go at Helgen ("no longer a running quest's alias near the party"), the run stopped
/// 0.3 s later and the bar read her KEPT with no driver. On dev/c467a (sim-1225-152109-p2) the same gap was 0.4 s and closed before the
/// stop: "sim: 000198BC is where the story moved it ... its own packages walk it", "driven by the server after 0.4 s kept".
pub fn region_let_go_walks_on() -> bool {
    std::env::var("SK_REGION_LET_GO_WALKS").map_or(true, |v| v.trim() != "0") // (coordinator, 12-25) default on; 0: off
}

/// (class AT) Of the actors a region let go in a pass, the ones the story's walks took in that pass's away look: each has a server driver
/// from then on (the walk), and the story actors make it a puppet at their next turn. `on`: `SK_REGION_LET_GO_WALKS`.
pub fn taken_by_walks(on: bool, let_go: &[u32], walks: &dyn Fn(u32) -> bool) -> Vec<u32> {
    if !on {
        return Vec::new();
    }
    let_go.iter().copied().filter(|&f| walks(f)).collect()
}

#[cfg(test)]
mod class_at {
    /// (coordinator, 12-25, class AT) Who of a pass's let-go is the story's walks' already, and the switch's off side.
    #[test]
    fn one_a_region_let_go_that_a_walk_took_is_driven_in_that_pass() {
        let walks = |f: u32| f == 0x198BC;
        assert_eq!(super::taken_by_walks(true, &[0x198BC, 0x2BFA2], &walks), vec![0x198BC], "Elenwen, on her own package's walk home; Hadvar, on none, is kept as before");
        assert_eq!(super::taken_by_walks(true, &[], &walks), Vec::<u32>::new(), "nobody let go: nothing asked");
        assert_eq!(super::taken_by_walks(false, &[0x198BC], &walks), Vec::<u32>::new(), "SK_REGION_LET_GO_WALKS=0: the old gap, kept until the next sim second's look");
    }
}

/// (r875, 12-20) `SK_KEPT_DISABLED_PUSH` (default on; 0: off): a game that reports an NPC the server's story has DISABLED (a script's
/// Disable, the plugin's Initially Disabled) gets the server's disable, once per game, and the report is not kept: there is no body to
/// hold. Off, build 456e's canary (batch-1220-1710 story-npc-kept, 1726 stall-mq104-70-kill): MQ101Alduin 00032DB7, disabled by
/// MQ101 200's Fragment_17 on the server, was reported enabled by one game's own save, KEPT, dropped as disabled by `tick_kept`, and
/// KEPT again on the next report, all scene long ("no server driver").
pub fn disabled_push_on() -> bool {
    std::env::var("SK_KEPT_DISABLED_PUSH").map_or(true, |v| v.trim() != "0") // (r875, 12-20)
}

/// (r1002, 12-24) `SK_DISABLED_NO_DRIVER` (default on; 0: off, as before): a character the server's story has DISABLED has no driver. The engine
/// processes no disabled reference: no AI, no package, no body. No region is offered one, one a region or a story puppet has is let go in
/// the pass that disables it (its place kept), and it is offered again once the story enables it. Before, only the streamed exteriors'
/// own regions (r963, SK_REGION_DROPS_DISABLED), the fights and the alias walks knew the rule; the alias regions (interiors.rs) and the story
/// actors did not. r997f-r969 (24 Dec): Gerdur 00013489, an alias's actor in Riverwood's alias region, disabled by the server, then
/// `sim: 00013489: Travel (0006D1C9) arrived`, `sim: 00013489 on GerdurReturnHome16xHalf ... the decompiled Sandbox decides`: walked and streamed for
/// a minute. Every game had her in its server-driven list, so Bjorn's, whose engine had enabled her, never reported her, and the
/// answer to such a report (SK_KEPT_DISABLED_PUSH below) was never given: she stood on his screen alone.
pub fn disabled_no_driver_on() -> bool {
    std::env::var("SK_DISABLED_NO_DRIVER").map_or(true, |v| v.trim() != "0") // (r1002, 12-24) default on; 0: off
}

/// (r1002, 12-24) `SK_DISABLED_PUSH_AGAIN` (default on; 0: off, once per load): the answer of `SK_KEPT_DISABLED_PUSH` is given again to a game
/// that showed the disable (it stopped reporting the NPC for `DisabledPush::SHOWN` s) and then reports it enabled once more: a new fault, not
/// the old claim repeated. Bounded: the least time between two answers doubles each time (1, 2, 4 ... `DisabledPush::REST` s), and starts
/// over after `REST` s with none.
pub fn disabled_push_again_on() -> bool {
    std::env::var("SK_DISABLED_PUSH_AGAIN").map_or(true, |v| v.trim() != "0") // (r1002, 12-24) default on; 0: off
}

/// (r1002, `disabled_push_again_on`) When a game that reports a disabled NPC as enabled is told again. Per (game, NPC): its last report,
/// the last answer, the least time to the next one.
#[derive(Default)]
pub struct DisabledPush {
    seen: BTreeMap<(u16, u32), (f64, f64, f64)>,
}

impl DisabledPush {
    /// Silent about it this long: that game shows the disable (a game's NPC batches come several times a second).
    pub const SHOWN: f64 = 1.0;
    /// The longest time between two answers, and the quiet after which they start over (statepipe.rs REFUSAL_REANSWER).
    pub const REST: f64 = 60.0;
    const CAP: usize = 4096;

    /// Game `game` reports `form` enabled at `now`; `first`: the load's own first answer is due (savetruth.rs). True: answer it.
    pub fn report(&mut self, on: bool, game: u16, form: u32, first: bool, now: f64) -> bool {
        if !on {
            return first;
        }
        if self.seen.len() >= Self::CAP && !self.seen.contains_key(&(game, form)) {
            self.seen.retain(|_, s| now - s.0 < Self::REST);
            if self.seen.len() >= Self::CAP {
                self.seen.clear(); // (bounded)
            }
        }
        let Some(s) = self.seen.get_mut(&(game, form)) else {
            self.seen.insert((game, form), (now, now, Self::SHOWN));
            return true;
        };
        let (shown, since) = (now - s.0 >= Self::SHOWN, now - s.1);
        s.0 = now;
        if !(first || shown && since >= s.2 || since >= Self::REST) {
            return false;
        }
        s.2 = if first || since >= Self::REST { Self::SHOWN } else { (s.2 * 2.0).min(Self::REST) };
        s.1 = now;
        true
    }
}

/// (r875, 12-20) `SK_KEPT_SERVER_PLACE` (default on; 0: off): a game that reports an NPC (no running quest's alias) in another space
/// than the server has it, where the server's place is in no cell any player's game has attached, is told the server's place (the
/// puppet list and `shieldkin.npc place`, which the client's AwayAtServer follows: its copy is moved there), and the report is not
/// kept: the NPC is the server's, dormant as data where the server has it (as `SK_KEPT_DORMANT`), never the game's place. Off,
/// build 456e's canary: the three seed saves disagreed on Hilde 00035534 (two: her house 0001CB84; the host's: outside in Riverwood);
/// the server took the house, the host's game reported her outside, and she was KEPT standing there in 6 of 9 scenes.
pub fn server_place_on() -> bool {
    std::env::var("SK_KEPT_SERVER_PLACE").map_or(true, |v| v.trim() != "0") // (r875, 12-20)
}

/// (r983, 12-23) `SK_AWAY_TOLD_ALL` (default on; 0: off): an NPC the server has dormant and does not keep (`away_dormant`: SK_KEPT_SERVER_PLACE,
/// SK_KEPT_SHOWN) is told to EVERY joined game. `shieldkin.npc place` goes only to a game whose player is known to be in another space
/// (storyactors.rs `away_places_payload`): one in the same space (Tamriel, cells away) or with no space yet was told nothing, for it "has
/// the batch instead", and a dormant one has no batch. Its copy stayed where its own save had it: tools/test/save_truth_wire.py, Hilde
/// 00035534 at three places on three screens (e8ccb8390; before SK_KEPT_SHOWN she was kept, and the kept stream told them all). On, such a
/// game gets her place in an NPC batch, at the pace of the place message (`AWAY_PLACES_EVERY`). Off: the old fault.
pub fn away_told_all_on() -> bool {
    std::env::var("SK_AWAY_TOLD_ALL").map_or(true, |v| v.trim() != "0") // (r983, 12-23) default on; 0: off
}

/// (r983, `away_told_all_on`) The dormant ones a game whose player is in `player_space` (0: not known) is told in a batch, by space: those the
/// place message leaves out for it. With the place message, each dormant one is told to each game by exactly one of the two.
pub fn away_in_batch(on: bool, player_space: u32, away: &BTreeMap<u32, (u32, [f32; 3])>) -> BTreeMap<u32, Vec<(u32, [f32; 3], f32, u8, u32)>> {
    let mut out: BTreeMap<u32, Vec<_>> = BTreeMap::new();
    for (&f, &(s, p)) in away.iter().filter(|(_, a)| on && a.0 != 0 && (player_space == 0 || a.0 == player_space)) {
        out.entry(s).or_default().push((f, p, 0.0, 0, 0));
    }
    out
}

/// (r875, `server_place_on`) The server's place for a reported NPC when the report disagrees with it and the server's place is dormant:
/// `server`: the server's (space, position); `reported_space`: the game's; `in_alias`: a running quest's alias (its story drives it:
/// left to the story's own rules); `attached`: whether a player's game has that place's cell attached.
pub fn away_dormant_place(on: bool, server: Option<(u32, [f32; 3])>, reported_space: u32, in_alias: bool, attached: impl Fn(u32, [f32; 3]) -> bool) -> Option<(u32, [f32; 3])> {
    if !on || in_alias || reported_space == 0 {
        return None;
    }
    server.filter(|&(s, p)| s != 0 && s != reported_space && !attached(s, p))
}

/// How an NPC can come to a game. Every variant is tried by the tests; a new path needs a new variant.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum Path {
    /// nobody owned it: a game's first report (the region not ready, a follower, a horse, an unadopted actor, a server driver's let-go)
    FirstClaim,
    /// its owner's report stopped (its game quiet, disconnected, or away)
    OwnerQuiet,
    /// its owner's connection is bad
    OwnerLagging,
    /// the world host takes it back
    WorldHost,
    /// its owner's game unloaded it and the server hands it to the nearest one (`shieldkin.npc release`)
    Unloaded,
    /// an actor a game's engine made at run time (a NetId: a summon the client announces, a spawned foe)
    RuntimeSpawn,
    /// a server driver (a region, the story, a fight, the inn's sim, the ride) let it go
    DriverLetGo,
    /// nobody reported it: the server's own look found a running quest's actor near the party with no driver (a sim's games report none)
    Undriven,
}

impl Path {
    pub const ALL: [Path; 8] = [Path::FirstClaim, Path::OwnerQuiet, Path::OwnerLagging, Path::WorldHost, Path::Unloaded, Path::RuntimeSpawn, Path::DriverLetGo, Path::Undriven];

    /// The log's words (`npc own: ... (<why>)`).
    pub fn why(self) -> &'static str {
        match self {
            Path::FirstClaim => "first claim",
            Path::OwnerQuiet => "the owner went quiet",
            Path::OwnerLagging => "the owner lagging",
            Path::WorldHost => "the world host",
            Path::Unloaded => "its game unloaded it",
            Path::RuntimeSpawn => "a game's own runtime spawn",
            Path::DriverLetGo => "its server driver let it go",
            Path::Undriven => "near the party",
        }
    }
}

/// One NPC a game reported: who runs it (0: no game) and where it was last.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct NpcOwner {
    pub owner: u16,
    pub last_report: Option<f64>, // (running time, runclock.rs)
    pub first_seen: Option<f64>,  // the first report of it (ownership::HOST_FIRST; running time)
    pub waited: u16,              // a game whose report of it waited for the world host's (HOST_FIRST)
    pub pos: [f32; 3],            // where its owner last had it, and in which space (hits.rs checks a blow's reach against it)
    pub space: u32,
}

const NOBODY: NpcOwner = NpcOwner { owner: 0, last_report: None, first_seen: None, waited: 0, pos: [0.0; 3], space: 0 };

/// An NPC no server driver has and no game may run: the server's puppet, standing.
#[derive(Debug, Clone, PartialEq)]
pub struct Kept {
    pub space: u32, // 0: its place is unknown (a puppet, not streamed)
    pub pos: [f32; 3],
    pub yaw: f32,
    pub furniture: u32,
    pub since: f64,
    pub path: Path,
    pub from: u16, // the game that reported it (0: a driver let it go)
}

/// A batch entry's heading (radians) and seat, as Protocol.h packs them (net.rs `Npc` has only the form and the place).
pub fn yaw_and_seat(d: &[u8], i: usize) -> (f32, u32) {
    let o = 12 + i * 23;
    let Some(e) = d.get(o..o + 23) else { return (0.0, 0) };
    (f32::from(i16::from_le_bytes([e[16], e[17]])) * std::f32::consts::PI / 32767.0, u32::from_le_bytes([e[19], e[20], e[21], e[22]]))
}

/// The proof that `grant` gave an NPC to a game; nothing else makes one.
#[derive(Debug)]
pub struct Grant {
    form: u32,
}

/// The message that tells a game it runs these NPCs: only from grants.
pub fn owned_msg(grants: &[Grant]) -> Vec<u8> {
    crate::net::npc_owned(&grants.iter().map(|g| g.form).collect::<Vec<_>>())
}

/// (r1090, 12-27) How long the run's characters went with no server driver: each time one was kept (`Owners::keep`), to the tick a driver took it or
/// its body was no longer held. The strict bar (gamerun.py) counts who is kept at the END of a run; one kept for a second in the middle of
/// it, standing frozen on every screen, was in no counter. One let go and taken within one look (`tick_kept`, 15 a second) had no time
/// without: the look is the measure's grain.
#[derive(Debug, Default, Clone, PartialEq)]
pub struct Driverless {
    pub times: u64,
    pub who: BTreeSet<u32>,
    pub secs: f64,
    pub longest: (f64, u32),
}

impl Driverless {
    fn add(&mut self, form: u32, secs: f64) {
        self.times += 1;
        self.who.insert(form);
        self.secs += secs;
        if secs > self.longest.0 || self.times == 1 {
            self.longest = (secs, form);
        }
    }

    /// The run's numbers in words.
    pub fn line(&self) -> String {
        format!("{} times, {} characters, {:.1} s in all, longest {:.1} s ({:08X})", self.times, self.who.len(), self.secs, self.longest.0, self.longest.1)
    }
}

#[derive(Debug, Default)]
pub struct Owners {
    map: BTreeMap<u32, NpcOwner>,
    kept: BTreeMap<u32, Kept>,
    /// every NPC kept so far in this run (the summary's)
    kept_ever: BTreeSet<u32>,
    /// the server's drivers' NPCs at the last `drivers` look, where each was
    driven: BTreeMap<u32, (u32, [f32; 3])>,
    /// (r980, `let_go_moved_on`) the space the story had each driven NPC in when its driver took it
    story_at_take: BTreeMap<u32, u32>,
    /// (r1121, `let_go_moved_back_on`) the story's space for each driven NPC at the last look, and whether it changed since the take
    story_now: BTreeMap<u32, (u32, bool)>,
    changed: bool,
    /// (r1090) the times with no driver that ended since they were last said, and the run's numbers
    ended: Vec<(u32, Kept, &'static str)>,
    driverless: Driverless,
    pub granted: u64,
    pub refused: u64,
}

impl Deref for Owners {
    type Target = BTreeMap<u32, NpcOwner>;
    fn deref(&self) -> &Self::Target {
        &self.map
    }
}

impl Owners {
    pub fn new() -> Owners {
        Owners::default()
    }

    /// THE choke point: game `to` asks to run `form`. None with the switch on, whatever the path.
    #[must_use]
    pub fn grant(&mut self, form: u32, to: u16, path: Path, now: f64) -> Option<Grant> {
        let _ = (form, to, path, now);
        self.refused += 1;
        None
    }

    /// A report of `form` by a game: its row, first seen now if new.
    pub fn seen(&mut self, form: u32, now: f64) -> NpcOwner {
        let o = self.map.entry(form).or_insert(NOBODY);
        o.first_seen.get_or_insert(now);
        *o
    }

    /// A game's report waits for the world host's (0: no longer).
    pub fn set_waited(&mut self, form: u32, by: u16) {
        if let Some(o) = self.map.get_mut(&form) {
            o.waited = by;
        }
    }

    /// Where the NPC was last reported.
    pub fn place(&mut self, form: u32, space: u32, pos: [f32; 3]) {
        if let Some(o) = self.map.get_mut(&form) {
            (o.space, o.pos) = (space, pos);
        }
    }

    /// Game `id` left: its NPCs' reports are over (not erased: the next owner must still be told it is a hand-over). -> the NPCs
    pub fn quiet(&mut self, id: u16) -> Vec<u32> {
        self.map.iter_mut().filter(|(_, o)| o.owner == id).map(|(&f, o)| { o.last_report = None; f }).collect()
    }

    /// No game runs it now.
    pub fn nobody(&mut self, form: u32) {
        if let Some(o) = self.map.get_mut(&form) {
            o.owner = 0;
        }
    }

    /// The actor is gone (a despawn).
    pub fn remove(&mut self, form: u32) {
        self.map.remove(&form);
        self.driven.remove(&form);
        if let Some(k) = self.kept.remove(&form) {
            self.changed = true;
            self.ended.push((form, k, "gone"));
        }
    }

    /// The server keeps `form` (no driver, no game). -> true the first time (the caller says it). A kept one stays where it is.
    pub fn keep(&mut self, form: u32, k: Kept) -> bool {
        if self.kept.contains_key(&form) {
            return false;
        }
        let o = self.map.entry(form).or_insert(NOBODY);
        (o.owner, o.last_report, o.space, o.pos) = (0, None, k.space, k.pos);
        o.first_seen.get_or_insert(k.since);
        self.kept.insert(form, k);
        self.kept_ever.insert(form);
        self.changed = true;
        true
    }

    pub fn keeps(&self, form: u32) -> bool {
        self.kept.contains_key(&form)
    }

    pub fn kept(&self) -> &BTreeMap<u32, Kept> {
        &self.kept
    }

    /// The story moved a kept one (a MoveTo, a walk it counted as done): it stands there now.
    pub fn move_kept(&mut self, form: u32, space: u32, pos: [f32; 3]) {
        if let Some(k) = self.kept.get_mut(&form).filter(|k| space != 0 && (k.space, k.pos) != (space, pos)) {
            (k.space, k.pos, k.furniture) = (space, pos, 0);
            self.place(form, space, pos);
        }
    }

    /// The NPCs a server driver had at the last look and has no longer in `driven`.
    pub fn driven_then_gone(&self, driven: &BTreeMap<u32, (u32, [f32; 3])>) -> Vec<u32> {
        self.driven.keys().copied().filter(|f| !driven.contains_key(f)).collect()
    }

    /// The server's drivers now (form -> where): a kept NPC one of them has is its; one they let go since the last look, that `keeps` (alive,
    /// enabled, not despawned), is kept where it was. -> (the kept ones driven now with how long each was kept, the let-go ones kept now)
    /// (r918, `let_go_seat_on`) `seat`: the furniture the server's ledger has a let-go one in (0: none; None: the rule off). Whoever lets
    /// a character go leaves its state in the ledger, and the kept record starts from it: before, every let-go was kept in no
    /// furniture, so an NPC its region let go seated was told to every game as standing while the `furn` fact still said its seat.
    pub fn drivers(&mut self, now: f64, driven: BTreeMap<u32, (u32, [f32; 3])>, keeps: impl Fn(u32) -> bool, seat: impl Fn(u32) -> Option<u32>) -> (Vec<(u32, f64)>, Vec<u32>) {
        let taken: Vec<(u32, f64)> = self.kept.iter().filter(|(f, _)| driven.contains_key(f)).map(|(&f, k)| (f, now - k.since)).collect();
        for (f, _) in &taken {
            self.ended.extend(self.kept.remove(f).map(|k| (*f, k, "a driver took it")));
        }
        let was = std::mem::replace(&mut self.driven, driven);
        let mut left = Vec::new();
        for (f, (space, pos)) in was {
            if !self.driven.contains_key(&f) && keeps(f) && self.keep(f, Kept { space, pos, yaw: 0.0, furniture: seat(f).unwrap_or(0), since: now, path: Path::DriverLetGo, from: 0 }) {
                left.push(f);
            }
        }
        self.changed |= !taken.is_empty();
        (taken, left)
    }

    /// (r866, `kept_yields_on`) A server driver has these now: each kept one it has leaves the kept list at once (one writer at every
    /// read, however long the pass between two `drivers` looks), its kept place standing as the driver's last-known one until that look
    /// (a let-go before it keeps it there, as `drivers` would). -> (form, how long it was kept)
    pub fn yield_to(&mut self, now: f64, driven: impl Fn(u32) -> bool) -> Vec<(u32, f64)> {
        let taken: Vec<u32> = self.kept.keys().copied().filter(|&f| driven(f)).collect();
        let mut out = Vec::new();
        for f in taken {
            let k = self.kept.remove(&f).expect("kept");
            self.driven.insert(f, (k.space, k.pos));
            out.push((f, now - k.since));
            self.ended.push((f, k, "a driver took it"));
        }
        self.changed |= !out.is_empty();
        out
    }

    /// (r868, `dormant`) Where the server last had `f` with no game's report: its kept place (a game's report kept it: None), else where
    /// a driver had it at the last `drivers` look.
    pub fn last_place(&self, f: u32) -> Option<(u32, [f32; 3])> {
        match self.kept.get(&f) {
            Some(k) => (k.from == 0).then_some((k.space, k.pos)),
            None => self.driven.get(&f).copied(),
        }
    }

    /// (r980, `let_go_moved_on`) What the story has each NPC in `driven` in now: remembered from the look its driver is first seen at, for
    /// as long as a driver has it (one just let go is asked by `moved_on` before this look forgets it: call it after `drivers`).
    pub fn note_story_space(&mut self, story: impl Fn(u32) -> Option<u32>) {
        let driven = &self.driven;
        self.story_at_take.retain(|f, _| driven.contains_key(f));
        self.story_now.retain(|f, _| driven.contains_key(f));
        for &f in driven.keys() {
            let Some(s) = story(f) else { continue };
            self.story_at_take.entry(f).or_insert(s);
            let now = self.story_now.entry(f).or_insert((s, false));
            *now = (s, now.1 || now.0 != s);
        }
    }

    /// (r980, `let_go_moved_on`) Where the server has an NPC its driver let go, when that is another space than the driver had it in AND
    /// than the story had it in when the driver took it: the server moved it since (a load door, a MoveTo). None: it did not (an NPC the
    /// schedule has outside while the data places it in a house is where its driver left it).
    pub fn moved_on(&self, f: u32, now: Option<(u32, [f32; 3])>) -> Option<(u32, [f32; 3])> {
        let (was, _) = self.driven.get(&f)?;
        let took = self.story_at_take.get(&f)?;
        // (r1121, SK_LET_GO_MOVED_BACK) or the story has him back where it had him then, and had him elsewhere between
        let back = let_go_moved_back_on() && self.story_now.get(&f).is_some_and(|n| n.1);
        now.filter(|(s, _)| *s != 0 && s != was && (s != took || back))
    }

    /// (bench act1-sims, `let_go_away_moved_on`) Where the server has an NPC its region let go THROUGH A LOAD DOOR (`away`: the region's
    /// own record of him behind it), when that is another space than the driver had him in. Unlike `moved_on` it does not ask where the
    /// story had him when the driver took him: the driver itself walked him there. None: no such record, never driven, or the same space.
    pub fn went_away(&self, f: u32, away: Option<(u32, [f32; 3])>) -> Option<(u32, [f32; 3])> {
        let (was, _) = self.driven.get(&f)?;
        away.filter(|(s, _)| *s != 0 && s != was)
    }

    /// Drops the kept ones that are dead (or gone): no body to hold. Each stays out of the stream and the list.
    pub fn drop_kept(&mut self, gone: impl Fn(u32) -> bool) -> Vec<u32> {
        let v: Vec<u32> = self.kept.keys().copied().filter(|&f| gone(f)).collect();
        for f in &v {
            self.ended.extend(self.kept.remove(f).map(|k| (*f, k, "no body held")));
            self.changed = true;
        }
        v
    }

    /// (r1090, `Driverless`) The times with no driver that ended since the last call, one line each (tools/linux/gym/gamerun.py `driverless`
    /// reads them), the run's numbers so far on each.
    pub fn driverless_lines(&mut self, now: f64, name: impl Fn(u32) -> &'static str) -> Vec<String> {
        let mut out = Vec::new();
        for (f, k, how) in std::mem::take(&mut self.ended) {
            let secs = (now - k.since).max(0.0);
            self.driverless.add(f, secs);
            out.push(format!("no-game-run: DRIVERLESS {f:08X} {} {secs:.1} s in {:08X} ({}; {how}); this run: {}", name(f), k.space, k.path.why(), self.driverless.line()));
        }
        out
    }

    /// (r1090) Has a time with no driver ended that `driverless_lines` has not said yet?
    pub fn any_ended(&self) -> bool {
        !self.ended.is_empty()
    }

    /// (r1090) The run's numbers so far, the ones without a driver now not in them.
    pub fn driverless(&self) -> &Driverless {
        &self.driverless
    }

    /// Whether the kept list changed since the last call (every game is told the server's list again).
    pub fn take_changed(&mut self) -> bool {
        std::mem::take(&mut self.changed)
    }

    /// What the games are shown, by space: (form, position, yaw, flags, furniture), as every server driver's stream.
    pub fn stream(&self) -> BTreeMap<u32, Vec<(u32, [f32; 3], f32, u8, u32)>> {
        let mut out: BTreeMap<u32, Vec<_>> = BTreeMap::new();
        for (&f, k) in self.kept.iter().filter(|(_, k)| k.space != 0) {
            out.entry(k.space).or_default().push((f, k.pos, k.yaw, 0, k.furniture));
        }
        out
    }

    pub fn summary(&self) -> String {
        format!("no-game-run: {}; {} grants to a game, {} refused; {} kept now, {} distinct in this run", "enforced", self.granted, self.refused, self.kept.len(), self.kept_ever.len())
    }
}

/// The editor id of an NPC's base (data/npc-names.txt), or "?".
pub fn name_of_base(base: u32) -> &'static str {
    use std::sync::OnceLock;
    static NAMES: OnceLock<std::collections::HashMap<u32, &'static str>> = OnceLock::new();
    NAMES
        .get_or_init(|| include_str!("../data/npc-names.txt").lines().filter_map(|l| l.split_once(' ')).filter_map(|(f, n)| Some((u32::from_str_radix(f, 16).ok()?, n))).collect())
        .get(&base)
        .copied()
        .unwrap_or("?")
}

/// The kept line (tools/linux/gym/gamerun.py reads it).
pub fn kept_line(form: u32, name: &str, k: &Kept, class: &str) -> String {
    let who = if k.from == 0 { String::new() } else { format!(" (#{}'s report)", k.from) };
    format!("no-game-run: KEPT {form:08X} {name} in {:08X} at ({:.0}, {:.0}, {:.0}): {}{who}; no server driver: {class}", k.space, k.pos[0], k.pos[1], k.pos[2], k.path.why())
}

#[cfg(test)]
mod r980_tests {
    use super::*;

    /// (r1002, SK_DISABLED_PUSH_AGAIN) Bjorn's game is told Gerdur's disable, shows it, and its engine enables her again: told again. One that
    /// never stops reporting her is not told per report, and one that flaps is told less and less often.
    #[test]
    fn r1002_a_disabled_npc_enabled_again_after_its_answer_is_answered_again() {
        const GERDUR: u32 = 0x13489;
        let told = |on: bool, reports: &[f64]| -> Vec<f64> {
            let mut p = DisabledPush::default();
            reports.iter().enumerate().filter(|&(i, &t)| p.report(on, 1, GERDUR, i == 0, t)).map(|(_, &t)| t).collect()
        };
        let twice = [10.0, 10.1, 10.2, 30.0, 30.1, 30.2];
        assert_eq!(told(true, &twice), vec![10.0, 30.0]);
        assert_eq!(told(false, &twice), vec![10.0], "off: once per load, the second enable is never answered");
        let steady: Vec<f64> = (0..1200).map(|i| i as f64 * 0.1).collect();
        assert_eq!(told(true, &steady).len(), 2, "120 s of reports without a pause: the first, and one after REST");
        let flap: Vec<f64> = (0..60).map(|i| i as f64 * 2.0).collect();
        assert!(told(true, &flap).len() <= 8, "{:?}", told(true, &flap));
        let mut p = DisabledPush::default();
        assert!(p.report(true, 1, GERDUR, true, 1.0) && p.report(true, 2, GERDUR, true, 1.1), "each game its own");
        assert!(p.report(true, 1, GERDUR, true, 1.2), "a load's own first answer always");
    }

    const OUT: (u32, [f32; 3]) = (0x3C, [22269.0, -46875.0, -20.0]);
    const HOUSE: (u32, [f32; 3]) = (0x133C7, [10.0, 20.0, 0.0]);

    /// Gerdur 00013489 of build 459: driven outside, the story's walk ends in her house, her region lets her go. The server has her in the
    /// house; without the story's move (or with one that is no news since her driver took her) she stays where her driver left her.
    #[test]
    fn r980_one_the_server_moved_while_it_was_driven_is_not_kept_at_the_old_place() {
        const F: u32 = 0x13489;
        let mut o = Owners::new();
        o.drivers(0.0, [(F, OUT)].into(), |_| true, |_| None);
        o.note_story_space(|_| Some(OUT.0));
        assert_eq!(o.moved_on(F, Some(OUT)), None, "not moved");
        assert_eq!(o.moved_on(F, Some(HOUSE)), Some(HOUSE), "the story moved her into her house");
        // the let-go look, then the caller's move of the kept record
        let to = o.moved_on(F, Some(HOUSE)).unwrap();
        let (_, left) = o.drivers(1.0, BTreeMap::new(), |_| true, |_| None);
        assert_eq!(left, vec![F]);
        assert_eq!((o.kept()[&F].space, o.kept()[&F].pos), OUT, "the old rule alone: a body left outside");
        o.move_kept(F, to.0, to.1);
        assert_eq!((o.kept()[&F].space, o.kept()[&F].pos), HOUSE);
    }

    /// (r1121, SK_LET_GO_MOVED_BACK) Frodnar 0001348B of batch-1229-1635: taken in his house, walked out, walked home. Red before: "no move".
    /// One the story never moved (the data has him in a house, his driver outside) still stays where his driver left him.
    #[test]
    fn r1121_one_the_story_brought_back_where_it_was_taken_has_moved() {
        const F: u32 = 0x1348B;
        let mut o = Owners::new();
        o.drivers(0.0, [(F, HOUSE)].into(), |_| true, |_| None);
        o.note_story_space(|_| Some(HOUSE.0));
        o.drivers(16.0, [(F, OUT)].into(), |_| true, |_| None);
        assert_eq!(o.moved_on(F, Some(HOUSE)), None, "no move of the story's yet: where his driver has him");
        o.note_story_space(|_| Some(OUT.0));
        assert_eq!(o.moved_on(F, Some(OUT)), None);
        assert_eq!(o.moved_on(F, Some(HOUSE)), Some(HOUSE), "home by the story, his driver's last place outside the door");
        o.note_story_space(|_| Some(HOUSE.0));
        assert_eq!(o.moved_on(F, Some(HOUSE)), Some(HOUSE), "a look later too");
        // another driver's take starts over
        o.drivers(20.0, BTreeMap::new(), |_| true, |_| None);
        o.note_story_space(|_| Some(HOUSE.0));
        o.drivers(21.0, [(F, OUT)].into(), |_| true, |_| None);
        o.note_story_space(|_| Some(HOUSE.0));
        assert_eq!(o.moved_on(F, Some(HOUSE)), None);
    }

    /// (bench act1-sims, SK_LET_GO_AWAY_MOVED) Anoriath as section-03-mq103-180-182's sim had him: the story has him in the Huntsman
    /// when Whiterun's region takes him outside, the region walks him through the house's load door and lets him go. `moved_on` (the
    /// old rule alone) says no move, and he is kept at the door; `went_away`, on the region's own record, says where he is.
    #[test]
    fn bench_act1_sims_one_its_region_walked_through_a_load_door_has_moved_whatever_the_story_had_at_the_take() {
        const F: u32 = 0x1A680;
        const DOOR: (u32, [f32; 3]) = (0x1A26F, [22233.0, -6762.0, -3331.0]);
        const HUNTSMAN: (u32, [f32; 3]) = (0x165B7, [64.0, -832.0, 68.0]);
        let mut o = Owners::new();
        o.drivers(0.0, [(F, DOOR)].into(), |_| true, |_| None);
        o.note_story_space(|_| Some(HUNTSMAN.0)); // (the story's walk had ended inside before the region took him)
        // the fault: the old question alone
        assert_eq!(o.moved_on(F, Some(HUNTSMAN)), None, "r980's rule: the story had him there at the take, so no move");
        // the region's record of him behind the door
        assert_eq!(o.went_away(F, Some(HUNTSMAN)), Some(HUNTSMAN), "the region walked him through: he is in the house");
        assert_eq!(o.went_away(F, None), None, "no record behind a door: not this rule's");
        assert_eq!(o.went_away(F, Some(DOOR)), None, "the same space: no move");
        assert_eq!(o.went_away(F, Some((0, [0.0; 3]))), None, "no space: no move");
        assert_eq!(o.went_away(0x1, Some(HUNTSMAN)), None, "never driven");
        // off (`moved_on` alone): the let-go leaves a body at the door; on: the kept record is moved before any game is told, and a
        // place no player's game has attached keeps no body (main.rs `tick_kept`: `dormant`)
        let (_, left) = o.drivers(1.0, BTreeMap::new(), |_| true, |_| None);
        assert_eq!(left, vec![F]);
        assert_eq!((o.kept()[&F].space, o.kept()[&F].pos), DOOR, "off: KEPT in 0001A26F at (22233, -6762, -3331), as the sim's log has it");
        o.move_kept(F, HUNTSMAN.0, HUNTSMAN.1);
        assert_eq!((o.kept()[&F].space, o.kept()[&F].pos), HUNTSMAN);
        assert!(dormant(true, Some(HUNTSMAN), |_, _| false), "nobody in the Huntsman: no body is held at all");
        // Sven's case is untouched: nothing walked him anywhere, there is no record behind a door, and `moved_on` still says no move
        let mut o = Owners::new();
        o.drivers(0.0, [(0x13491, OUT)].into(), |_| true, |_| None);
        o.note_story_space(|_| Some(HOUSE.0));
        assert_eq!(o.went_away(0x13491, None).or_else(|| o.moved_on(0x13491, Some(HOUSE))), None);
    }

    /// The kept pass asks the region's record first, behind its switch, and then r980's question.
    #[test]
    fn bench_act1_sims_the_kept_pass_asks_the_regions_record_first() {
        let src = include_str!("main.rs");
        let f = &src[src.find("fn tick_kept(").expect("tick_kept")..];
        let f = &f[..f.find("\n    }\n").expect("its end")];
        let at = |w: &str| f.find(w).unwrap_or_else(|| panic!("tick_kept: {w}"));
        assert!(at("let_go_away_moved_on()") < at("npc_owners.went_away("));
        assert!(at("npc_owners.went_away(") < at("npc_owners.moved_on("));
        assert!(at("npc_owners.moved_on(") < at("npc_owners.drivers("));
    }

    /// main.rs `tick_kept` asks `moved_on` before `drivers` forgets where they were, and moves the kept record before any game is told of it;
    /// with SK_LET_GO_MOVED=0 nothing is moved (the old rule above).
    #[test]
    fn r980_the_kept_pass_asks_where_the_server_has_them_first() {
        let src = include_str!("main.rs");
        let f = &src[src.find("fn tick_kept(").expect("tick_kept")..];
        let f = &f[..f.find("\n    }\n").expect("its end")];
        let at = |w: &str| f.find(w).unwrap_or_else(|| panic!("tick_kept: {w}"));
        assert!(at("let_go_moved_on()") < at("npc_owners.moved_on("));
        assert!(at("npc_owners.moved_on(") < at("npc_owners.drivers("));
        assert!(at("npc_owners.drivers(") < at("npc_owners.note_story_space("));
        assert!(at("npc_owners.move_kept(f, space, pos)") < at("npc_owners.stream()"));
    }

    /// 000DC554 of build 459 at (6877, -1934), kept by one game's report after the party had gone south; Hofgrir in a house nobody is in.
    #[test]
    fn r980_a_body_is_kept_while_any_game_may_show_it_and_no_longer() {
        let deer = [6877.0, -1934.0, -5274.0];
        let (far, near) = ((0x3C, [2000.0, -18000.0, 0.0]), (0x3C, [2000.0, -12500.0, 0.0]));
        assert!(!may_show(&[far], 0x3C, deer, false), "four cells off: in no game's grid");
        assert!(may_show(&[near], 0x3C, deer, false), "three: a game whose grid lags by one still shows it");
        assert!(may_show(&[far, near], 0x3C, deer, false) && may_show(&[near, far], 0x3C, deer, false), "one player gone, one not: shown");
        assert!(!may_show(&[near], 0x1_8BE0, [1090.0, 10.0, 68.0], true), "a house nobody is in");
        assert!(may_show(&[(0x1_8BE0, [0.0; 3])], 0x1_8BE0, [9000.0, 90000.0, 0.0], true), "an interior is loaded whole");
        assert!(!may_show(&[], 0x3C, deer, false));
    }

    /// Sven: placed in the inn by the data, outside by his schedule. His driver lets him go: the data's place is no move.
    #[test]
    fn r980_the_datas_place_is_no_move() {
        const F: u32 = 0x13491;
        let mut o = Owners::new();
        o.drivers(0.0, [(F, OUT)].into(), |_| true, |_| None);
        o.note_story_space(|_| Some(HOUSE.0));
        o.drivers(1.0, [(F, OUT)].into(), |_| true, |_| None);
        o.note_story_space(|_| Some(HOUSE.0));
        assert_eq!(o.moved_on(F, Some(HOUSE)), None);
        assert_eq!(o.moved_on(0x1, Some(HOUSE)), None, "never driven");
    }
}

#[cfg(test)]
mod r918_tests {
    use super::*;

    /// (r918, SK_LET_GO_SEAT) THE KEPT LIST'S LET-GO (r915's open takeover): Orgnar 00013486 sits in the inn, his region's sim has
    /// seated him (the ledger's `furn` fact), the region lets him go. The kept record starts from the ledger's seat, at the driver's
    /// last place; a fight's let-go (the fights' own `furn 0`) stands. Off (`seat` None): the fault, kept in no furniture.
    #[test]
    fn r918_an_npc_its_driver_lets_go_seated_is_kept_in_the_ledgers_seat() {
        const ORGNAR: u32 = 0x13486;
        const FOE: u32 = 0x380B3;
        const INN: u32 = 0x133C6;
        const CHAIR: u32 = 0x654ED;
        let at = (INN, [10.0, 20.0, 30.0]);
        for on in [true, false] {
            let mut o = Owners::new();
            let ledger = |f: u32| on.then_some(if f == ORGNAR { CHAIR } else { 0 });
            let (taken, left) = o.drivers(1.0, [(ORGNAR, at), (FOE, at)].into_iter().collect(), |_| true, ledger);
            assert!(taken.is_empty() && left.is_empty() && !o.keeps(ORGNAR));
            let (_, left) = o.drivers(2.0, BTreeMap::new(), |_| true, ledger);
            assert_eq!(left, vec![ORGNAR, FOE], "both are let go and kept");
            let k = &o.kept()[&ORGNAR];
            assert_eq!((k.space, k.pos, k.path, k.from), (INN, at.1, Path::DriverLetGo, 0), "at the driver's last place");
            assert_eq!(k.furniture, if on { CHAIR } else { 0 }, "on {on}: the ledger's seat stays his (off: he stood up on every screen)");
            assert_eq!(o.kept()[&FOE].furniture, 0, "one the ledger has in no furniture stands");
        }
    }
}

#[cfg(test)]
mod r875_tests {
    use super::away_dormant_place;

    const TAMRIEL: u32 = 0x3C;
    const HILDES_HOUSE: u32 = 0x1CB84;

    /// (r875) build 456e's canary, Hilde 00035534: the server's place (the seed's majority) is her house, the host's game reports her
    /// outside in Riverwood, nobody is in the house: the server's place is the one told, never the report's.
    #[test]
    fn hilde_reported_outside_is_put_at_the_servers_house() {
        let server = Some((HILDES_HOUSE, [-482.0, 31.0, -16.0]));
        let nobody_inside = |_: u32, _: [f32; 3]| false;
        assert_eq!(away_dormant_place(true, server, TAMRIEL, false, nobody_inside), server);
        // a player in the house: its region drives her there, the ordinary path
        assert_eq!(away_dormant_place(true, server, TAMRIEL, false, |s, _| s == HILDES_HOUSE), None);
        // the same space: the region's ordinary adoption
        assert_eq!(away_dormant_place(true, Some((TAMRIEL, [0.0; 3])), TAMRIEL, false, nobody_inside), None);
        // a running quest's alias: the story's own rules; no server place; the switch off
        assert_eq!(away_dormant_place(true, server, TAMRIEL, true, nobody_inside), None);
        assert_eq!(away_dormant_place(true, None, TAMRIEL, false, nobody_inside), None);
        assert_eq!(away_dormant_place(false, server, TAMRIEL, false, nobody_inside), None);
    }
}

#[cfg(test)]
mod r983_tests {
    use super::away_in_batch;
    use crate::storyactors::away_places_payload;
    use std::collections::BTreeMap;

    /// Every game is told where the server has a dormant one, by the place message or by a batch, never by neither and never by both.
    #[test]
    fn a_dormant_one_is_told_to_every_game_by_exactly_one_message() {
        const TAMRIEL: u32 = 0x3C;
        const HOUSE: u32 = 0x1CB84;
        let away = BTreeMap::from([(0x35534, (HOUSE, [-482.0, 31.0, -16.0])), (0x13485, (TAMRIEL, [20347.0, -46423.0, 0.0]))]);
        let places: Vec<_> = away.iter().map(|(&f, &(s, p))| (f, s, p)).collect();
        for space in [0, TAMRIEL, HOUSE, 0x165A3] {
            let said = away_places_payload(space, &places).unwrap_or_default();
            for on in [true, false] {
                let batch: Vec<u32> = away_in_batch(on, space, &away).into_values().flatten().map(|n| n.0).collect();
                for (&f, &(s, _)) in &away {
                    let (a, b) = (said.contains(&format!("{f:08X}:")), batch.contains(&f));
                    if on {
                        assert!(a != b, "{f:08X} in {s:08X}, a player in {space:08X}: place message {a}, batch {b}");
                    } else {
                        assert!(!b && a == (space != 0 && s != space), "off: {f:08X} in {s:08X}, a player in {space:08X}: told nothing in its own space or with none known");
                    }
                }
            }
        }
    }
}

#[cfg(test)]
mod r1090 {
    use super::*;

    fn kept(since: f64) -> Kept {
        Kept { space: 0x152AA, pos: [0.0; 3], yaw: 0.0, furniture: 0, since, path: Path::DriverLetGo, from: 0 }
    }

    /// Every way off the kept list ends a time with no driver, said once, with the run's count and longest on the line.
    #[test]
    fn every_time_with_no_driver_is_counted_once_however_it_ends() {
        let mut o = Owners::new();
        for f in [1u32, 2, 3, 4] {
            assert!(o.keep(f, kept(10.0)));
        }
        assert!(o.driverless_lines(10.5, |_| "x").is_empty(), "still going on: not over, not said");
        assert_eq!(o.yield_to(11.0, |f| f == 1).len(), 1);
        let l = o.driverless_lines(11.0, |_| "EncSkeleton01Missile");
        assert_eq!(l, vec!["no-game-run: DRIVERLESS 00000001 EncSkeleton01Missile 1.0 s in 000152AA (its server driver let it go; a driver took it); this run: 1 times, 1 characters, 1.0 s in all, longest 1.0 s (00000001)"]);
        o.drivers(11.8, [(2u32, (0x152AA, [0.0; 3]))].into(), |_| false, |_| None);
        o.drop_kept(|f| f == 3);
        o.remove(4);
        let l = o.driverless_lines(11.8, |_| "x");
        assert_eq!(l.len(), 3, "{l:?}");
        assert!(l[0].contains("a driver took it") && l[1].contains("no body held") && l[2].contains("; gone)"), "{l:?}");
        assert!(o.driverless_lines(12.0, |_| "x").is_empty(), "said once");
        // the same one again: another time, the same character
        o.keep(1, kept(20.0));
        o.yield_to(22.5, |f| f == 1);
        o.driverless_lines(22.5, |_| "x");
        let d = o.driverless();
        assert_eq!((d.times, d.who.len(), d.longest.1), (5, 4, 1), "{}", d.line());
        assert!((d.longest.0 - 2.5).abs() < 1e-9 && (d.secs - (1.0 + 3.0 * 1.8 + 2.5)).abs() < 1e-9, "{}", d.line());
    }
}
