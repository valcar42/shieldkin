//! The party gate (mq-run round 413, `SK_PARTY_GATE`, default on; `=0` is the old behaviour).
//!
//! The bug (probe nav-helgen-shut-exits, batch-1207-0403): Helgen's box 000D9624 (defaultSetStageTrigSCRIPT -> MQ101DragonAttack 164)
//! fired on the server when the first player ran into it, and the stage's fragment enabled 000E248A, the enable parent of the
//! collision wall 000E2489 about 900 units behind the box. In single player the player is always past such a wall when it turns on
//! (a no-return wall). In co-op the two players still south of it were locked out for the rest of the run. Every part did what it
//! was built to do; the missing piece is a party rule.
//!
//! The rule, for any box (nothing here names a form): a player's entry into a trigger box whose script would switch ON a wall
//! (`Story::trigger_walls`: a CollisionMarker that is off now and would be on after the box's own Enable / Disable calls or those of
//! the stage fragment it sets, read from the scripts and the enable-parent table the server loads) is REMEMBERED, and the box's
//! effect is HELD (its script does not run: no stage, no enable) while a living, connected party member has not entered the box.
//! When every such member has entered it fires once, as the first entry would have. A member who disconnects or goes down stops
//! being waited for. `PARTY_GATE_S` seconds (default 45) after the first entry the server moves each straggler beside the member in
//! the box (`spot`: the respawn's own checked placement, respawnspot.rs) and fires: it never holds for ever.
//! The hold is the server's alone: no game hears of the stage or the enable until it fires, so every screen shows the same thing.
//!
//! Not the rule's: a party of one (fires at once), a box whose script switches no wall on (fires at once), an NPC's crossing, a
//! leave (but see "Held leaves", r702), and the Realm (the story is off there; main.rs never asks).
//!
//! Round 472 (runs 1208: five boxes fired with a straggler outside, whose game was told "You were brought to your party"):
//! - **Never fire with a member outside.** At the bound the move of each straggler is tried FIRST (`tick`'s mover: beside any member
//!   in the box, else at a checked point inside the box, `spot`); the box fires only when every straggler is in or their move was
//!   sent. One who cannot be moved keeps the hold (told `stuck` in `gaterole`; the refusals logged with positions), retried every
//!   RESEND_S, until they walk in, leave the party, disconnect or go down (the last three: no longer in the living, connected party,
//!   so not waited for at once). A living, connected straggler with no spot is waited for with no time bound.
//! - **Once per box per walls prediction.** (r487; round 472 keyed this on the stages done, and any unrelated stage re-armed the box:
//!   server.log 396, D9622 and C7902 held again with the same walls) A box that fired is not held again while the walls its firing
//!   would switch (`trigger_walls`) are the ones predicted at its fire (`done`; 000C7902 fired doing nothing, its prerequisites unmet,
//!   and was held ~40 times). LIMIT: a box whose prerequisites become met later, with the same walls predicted, then fires unheld
//!   (its walls prediction does not see its prerequisites).
//! - **Persisted.** The holds and the fired boxes are the campaign's `partygate.txt` (`record` / `restore`, versioned, all or
//!   nothing, written whole through a temporary file on every change): a restart mid-hold resumes it and tells it again.
//! - **The end names everyone** (`gaterole`): in the box, the arrival that completed the party (`last`), the moved.

//!
//! Story triggers (r518, `SK_PARTY_GATE_STAGES`, default on; `=0`: only wall boxes are gated, as before). Leg 05, builds 399/400: the
//! host walked alone into High Hrothgar's MQ105 15 box with its two mates 26,000 units behind, and the story moved on for a party that
//! was not there. The same hold now guards a box whose firing ADVANCES THE MAIN QUEST: its own OnTriggerEnter scripts set a stage of
//! a running, not completed main-quest quest (editor id "MQ..") that is not done yet (`Story::trigger_story_stages`, read from the
//! scripts with nothing run, as `trigger_walls` reads them). Such a box fires only when the whole living, connected party is in it,
//! or the bound has brought the stragglers in; with the one-hold-per-party and "inside is who is in it now" rules (round 505), the
//! same bound, the same `gate`/`gatebox`/`gaterole` lines. A box that switches walls keeps its walls as its key (its stages are not
//! added: boxes of one wall gate stay one gate); a stage box's key is its stages, each as `stage_key`. Once it fired the stage is
//! done, so its key is empty and it is never held again. Not gated: side quests' boxes, a quest that is not running (its box fires
//! as today), and a party of one. A defaultSetStageTrigSCRIPT setter with an unmet prereqStageOPT does not ask for a
//! stage hold (12-14, SK_PARTY_GATE_PREREQ). Other conditions are conservatively counted and can still cause a needless hold.
//!
//! Owed stages (r536, diag-tower-405 A, build 405): #1 went through Helgen Keep's door alone, box 0005B4A6 (a story box) was held,
//! and the side vote "Who do you follow into the keep?" (story.rs DECISIONS) was decided 30 s later with #3 6000 units away on the
//! tower: the pick MQ101 210 ran at once (its fragment set 200, DragonAttack 200, 180, 250), a path the gate did not cover. Then #1
//! and #2 walked on out of the box, the hold was let go unfired and nothing brought #3 in. Two rules, keyed on data, no form named:
//! - **A decided main-quest pick is owed to the open hold** (`owe`; main.rs `tick_vote`): while a hold is open the party is not
//!   together, so the pick does not run; it runs (`take_paid`, main.rs `pay_party_gate`) right after the hold's box fires, i.e. once
//!   the whole party is in or the existing bound has brought the stragglers in. No hold open: it runs at once, as before. Recorded
//!   (`owe` lines) so a restart keeps it. LIMIT: a pick decided with no hold open but a member far away runs at once (the vote has
//!   no place of its own to gather at; the story box past the door is what opens the hold).
//! - **A hold that owes a stage is not dropped because its entrants stepped out** (`Hold::owes_story`: a story box's key, or an owed
//!   pick): `refresh` keeps them counted as in it (round 505's "who is in it now" stays for wall boxes), so the bound moves the
//!   stragglers beside them and the box fires. A hold is let go unfired only when nobody who entered it is still in the living,
//!   connected party (its owed picks then run: a party's choice is never lost); the line now says which.
//!
//! In the box (r696, `SK_PARTY_GATE_IN_BOX`, on by default since batch 450, =0 off; `in_box_on`). Leg 00, build 424: the entrant of MQ101
//! 500's story box walked back out of it, the "kept as in" rule above made her the bound's anchor, the stragglers were moved beside
//! her outside the box and the box fired with nobody in it; 500 broke the drawbridge with the whole party on the near side. With the
//! switch on, a story hold counts who is in its box NOW (as a wall hold), is never let go for being empty while the party is
//! connected, awaits again a member who stepped out, and at its bound moves every member not in the box beside one who is, or, with
//! nobody in it, to a checked spot inside the box; only then does it fire. So a story box never runs with the party outside it.
//! LIMIT (alone): a held entrant's leave reaches the scripts at once, before the held enter (main.rs passes leaves): "Held leaves".
//!
//! Through the box (bench leg00, `SK_PARTY_GATE_THROUGH`, default on; `=0` off; `through_on`). A STAND-IN like the gate itself. "In
//! the box" needs the party in a story box at the same moment, and a box too thin to stand in together never gets that: Helgen's
//! 001095D8 past the tower jump is a sheet 54 units thick, each runner is in it for about 0.15 s, and its hold ran to its bound, which
//! then moved all three back into it from the keep's door (section 160-180's sims, 23 Dec: 5 of 9 runs, 2 of them stalled for good).
//! With the switch on, a member's entry into a held story box completes the hold when every member not in it now has been in it
//! since the hold began (`Hold::through`), or while the box waited behind another hold (`Gates::passed`: 000D8C81, MQ101DragonAttack
//! 160, whose bound moved the party out of the keep again). A hold whose every awaited member has been through its box fires at the
//! next pass with nobody moved (`tick`). (bench leg00-rerun) The same when a member's own entry opens the box's hold before `refresh`
//! has looked at the waiting box (0010D967 by Helgen's keep). A member who never entered is awaited and moved as before, the bound still counts only who
//! is in the box now, and a wall hold is untouched. LIMIT: `Hold::through` is not in the campaign file.
//!
//! On its far side (r1044, corrects the switch's first rule, which counted a member who was in the box and walked BACK out of it as
//! through it: the box could fire with her behind it, r696's drawbridge). "Through" is a member who has been in the box AND is on its
//! far side NOW, by the server's own positions (`set_sides`; gatesides.rs has the rule and says which boxes' far side is known). One
//! who is not is awaited, as one who never came; for a box whose far side is not known nobody is through it. The same for a wall box
//! that owes a stage (below). Who is through it is told `in` (her screen: "Waiting for <the awaited>", never "The party is waiting for
//! you"), is not moved by the bound, which brings the stragglers beside her when nobody is in the box, and is named by the hold's end.
//! Tests: tests/party_gate_sides.rs, on the real boxes.
//!
//! A wall box that owes a stage (bench leg00, `SK_PARTY_GATE_WALL_STAGE`, default on; `=0` off; `wall_stage_on`). A STAND-IN like
//! the gate itself. A box that switches walls keeps its walls as its key (above), and so is held as a wall box only: let go unfired
//! once its entrants stepped out, dropped when it waited behind another hold and is empty. Helgen's 000E151B in the keep's yard
//! (defaultSetStageTrigSCRIPT, MQ101DragonAttack 190, whose fragment sets MQ101 180 and starts the scene at the keep's door) also
//! enables 000B8199, so its key is that wall; it is 160 units deep, three running players are through it in a second, its hold was
//! let go unfired, nobody walks back, and 190 never ran: MQ101 180 then came only from the keep vote's MQ101 210 (section 160-180's
//! sims, 23 Dec: 9 of 10 runs at 4169c64ca). With the switch on, main.rs tells the gate which wall boxes would also set a running
//! main-quest stage (`Gates::owes_stage`, from `Story::trigger_story_stages`), the gate remembers who has entered such a box
//! (`Gates::walked`: while it was held, after it was let go, while it waited behind another hold), and the box fires at the entry
//! that makes it the whole living, connected party: one after the other, nobody moved. Nothing else changes: its holds are wall
//! holds as before (let go unfired when empty; no hold is kept open for it and its bound moves nobody for it), so a member who
//! never enters it still leaves its stage unset, as before (LIMIT). A first version held such a box as a story box; the sims showed
//! 000D9624 (a street box only some players cross, also a wall box with a stage) held empty for 45 s and then pulling the party
//! back into it, so it is not that. `Gates::walked` is in memory only: a restart forgets who went through.
//!
//! Held leaves (r702, `SK_PARTY_GATE_HELD_LEAVE=1`, default off). The gate holds a member's entry but passed every leave, so a box's
//! scripts could hear a body leave that they never heard enter: the engine never does that, and a counting script (defaultOnEnter's
//! `modTargetCount`, floored at 0) then loses a body that is still in its box. Leg 00 on build 426 (the sim lane's replay of
//! batch-1212-2104/8d0e0bdc-1): Hadvar stood in MQ101's 000BA02E (1 of 2), #3's entry was held, her leave 2.4 s later was told (0),
//! the bound's fire told one entry (1 of 2) and 500 never came. Build 424 set it only because its story actors left and re-entered
//! their boxes every tick (main.rs `tick_npc_triggers` kept no place for them; r683 fixed that). The rule (`told_enter`,
//! `leave_told`, `fire_credit`): a member's leave reaches the scripts only if its entry did; the one entry a fire tells is credited
//! to a member in the box then, or to nobody when the entrant stepped out (it counts as in, as above). Not recorded (a restart's
//! trigger module forgets who is in a box too). Tests: `r702_a_leave_is_told_only_after_the_entry_was`, tests/mq101_bridge_held_leave.rs.
//!
//! The story first (r1140, `SK_GATE_STORY_FIRST`, default on; `=0` off): the gate brings a straggler up to the story and never carries the
//! party past it (`story_first_on` has the case and the four rules). Tests: tests/r1140_gate_story_first.rs.
//!
//! Both on (r705: `in_box` and `held_leave` together; `both`). Each switch alone keeps its rule above, unchanged. Together the gate
//! tells a box's scripts each member's crossings in the engine's order (enter, leave, enter, ...: never a leave of an entry they did
//! not hear, never a second entry of a body they count in already), and a box's scripts count in it, at its fire, only members who
//! are in it or whom that fire's bound is putting in it:
//! - **A member who stepped out of a held box** is awaited again (in the box), not counted as in (r536): its entry was held, so its
//!   leave is not told (held leaves), and nothing of it is owed to the scripts. A re-entry while the hold is open is held again.
//! - **The fire's one entry** goes to a body in the box: `credit_fire`: the hold's anchor if the server has it in the box, else the
//!   first member in it (`fire_credit`; only members the scripts do not count in it yet), else, on the hold's own box, the first
//!   member that fire's bound moved INTO the box (`Due::ahead`: its stragglers, then the anchor; in the bound "with nobody in it",
//!   every member): it is **credited ahead**, its game has not placed it yet. r702's "nobody" (an entrant who stepped out and counts
//!   as in) does not happen: that entrant is awaited again. (The gate's other boxes, r487: the bound moves nobody into them; their
//!   fire is credited as alone, to a member in them or to nobody.)
//! - **A credited member's own entry** (its game placed it in the box after the fire) is not told again (`entry_told`): the fire told
//!   it. Its leave is told once, as any told entry's. One credited ahead whose game never puts it in the box keeps the fire's entry
//!   until it walks in (absorbed, then its leave) or **disconnects**: then its leave is told (`take_heard`, main.rs `on_disconnect`),
//!   as the engine takes a body that leaves the world out of its triggers.
//! - The members in the box at the fire whose entries were held stay unheard, as alone (the fire tells one entry, as the first
//!   entry would have), and so do their leaves; a member the bound moved in, not credited, is told when its game places it there
//!   (the box fired: the entry passes) and its leave after.
//! Leg 00 on build 426's server (Hadvar held in 000BA02E from the first tick, 1 of 2): #3's entry held, her leave not told (1), she
//! is awaited again; the bound moves the party into the box (the narrow cave: two in-box spots, the third beside a placed mate at
//! the next try) and fires: the anchor, in the box, is credited; 2 of 2 with Hadvar counted, MQ101 500 with the party in the box,
//! past the bridge 500 breaks. Tests: `r705_both_on_the_scripts_hear_each_body_in_order`, tests/mq101_bridge_both.rs.

use crate::respawnspot::{self, Mate, Spot};
use std::collections::{BTreeMap, BTreeSet};

/// `SK_PARTY_GATE`: anything but "0" is on.
pub fn on() -> bool {
    crate::storytrig::on_from(std::env::var("SK_PARTY_GATE").ok().as_deref())
}

/// (r518) `SK_PARTY_GATE_STAGES`: anything but "0" is on (a box that sets a main-quest stage is gated as a wall box is).
pub fn stages_on() -> bool {
    crate::storytrig::on_from(std::env::var("SK_PARTY_GATE_STAGES").ok().as_deref())
}

/// (r884, 12-20) `SK_PARTY_GATE_PENDING_OWED`, default on; `=0` off: a story box that waited behind another hold and has nobody in it
/// when that hold ends is dropped (its stage lost unless a member walks in again). See `Gates::refresh_keyed`.
pub fn pending_owed_on() -> bool {
    std::env::var("SK_PARTY_GATE_PENDING_OWED").map_or(true, |v| v != "0")
}

/// `SK_PARTY_GATE_THROUGH` (bench leg00, 12-23) default on; 0: off, a story hold counts only who is in its box at the same moment, as
/// before. A STAND-IN, as the whole gate is (the engine runs a box's script at the first entry; the gate is co-op's own rule). With
/// `in_box` a story hold counts who is in its box NOW, so a box no party stands in together never completes by itself: Helgen's
/// 001095D8 past the tower jump (MQ101DragonAttack 130) is a sheet 54 units thick across the road. Each of three running players is in
/// it for about 0.15 s; unless they cross inside the same instant the hold runs to its bound, 45 s later, when all three are at the
/// keep or in it, and the bound moves every one of them 5,500 units back into the box (the sims of 23 Dec at a9178cd12 and 2f84ec875:
/// in 5 of 9 runs of section 160-180 that hold ran to its bound; in 2 of them the pilots then never found the way on and the section
/// stalled to its cap). With the switch on, a member's entry into a held story box completes the hold when every member not in it
/// now has been in it since the hold began (`Hold::through`): the whole party has entered, one after the other. Nothing else
/// changes: a member who never entered is still awaited and still moved at the bound (r696's drawbridge case). (r1044) "Been in it" is not
/// enough: she must be on the box's far side now (`Gates::set_sides`); who is, is told so and is not moved.
pub fn through_on() -> bool {
    through_from(std::env::var("SK_PARTY_GATE_THROUGH").ok().as_deref()) // (bench leg00, 12-23)
}

/// `SK_GATE_ENTERED_COUNTS` (r1125, sim-1228-194539-m1/fdc49404, leg 05b's start) default on; 0: off, as before. A held story box that the
/// server's own story DISABLES can be entered by nobody, so counting who is in it now it can never fill: MQ105's sprint trial switches its
/// success box 0003FB02 on for ~3 s as the gate opens and off again. All three players dashed into it within 0.9 s, two ran on out of it, it was
/// disabled 2 s after the first entry, and the hold stood 43 s more to its bound, which moved the whole party back into it. The engine runs
/// the box's script at the player's one entry; for a party that is "every member has entered it": once its boxes are disabled, the members
/// who entered it during this hold count as in for the rest of the hold (`Hold::counted`), also when it is switched on again for the
/// one who missed it. A member who never entered is still awaited and still moved into the box at the bound; nobody who entered is.
pub fn entered_counts_on() -> bool {
    std::env::var("SK_GATE_ENTERED_COUNTS").map_or(true, |v| v != "0") // (r1125, 12-29)
}

/// `SK_GATE_NOTHING_SHUTS` (r1125, batch-1229-1059/38d6ce33, leg 00 on g8) default on; 0: off, as before. Helgen's tower-top box 00107A90 only sets
/// MQ101DragonAttack 40 (Alduin bites at the wall from outside): nothing shuts behind it, but its far side is not known (gatesides.rs),
/// so all three had to stand in its 88 units at once and it ran to its 45 s bound. The engine runs it at the player's one entry. A held
/// story box does not await a member (`Gates::set_excused`) while all three hold, by the server's own data and poses:
/// - nothing it runs can shut the way or change the place (`Story::trigger_shuts_nothing`: its scripts and the fragments of the stages
///   they set, read; a call not on the short list of harmless ones is a refusal: the drawbridge's 500 plays an animation);
/// - its far side is not known (one whose side is known already lets the party pass one after the other);
/// - the member is in the box's space within `storyactors::NEAR` of it, the uGridsToLoad square: their game has the place loaded and
///   they are with the party. r518's case stands: a mate 26,000 units away is awaited, and brought by the bound.
pub fn nothing_shuts_on() -> bool {
    std::env::var("SK_GATE_NOTHING_SHUTS").map_or(true, |v| v != "0") // (r1125, 12-29)
}

/// `SK_GATE_STORY_FIRST` (r1140, batch-1229-2251/7af82806, the new-game run on g12c) default on; 0: off, as before. The gate may bring a
/// straggler up to where the story is; it never carries the party past story that has not happened. In Helgen's keep it did: 00103AF5 had
/// fired with all three in it (server.log 16542), but its place in the queue (16227) was never cleared, so it was held again, empty (16727);
/// Freya, alone in 001041AB (MQ101 270), was moved back by that hold's bound (17110); 001041AB, empty, was held as owed (17122) and its
/// bound put all three in it (17151), two of them from Hadvar's side, whose scene 00020167 (phase 6 of 35, it sets 270 itself in phase 27)
/// then stood for good. A STAND-IN, as the whole gate is (the engine runs a box at the one player's entry). With the switch on:
/// - **A box that fired has left the queue** (`enter_gate`), whichever way it fired.
/// - **An empty box owes only what somebody walked on through** (`refresh_keyed`, narrows r884): a queued story box with nobody in it is held
///   when a member who entered it is on its far side now, or when every member has entered it; else (the entrant walked out, or was
///   moved back) its debt is cancelled and its next entry asks again, with a new bound.
/// - **A box whose turn has not come is not held** (`set_early`, `Story::box_waits_for_scene`): a playing scene of its quest will set
///   its stage itself, in a later phase. Its entrants are remembered; it fires once every member has entered it (the
///   engine's own answer for a party that is all there), and when its turn comes whoever is in it opens an ordinary hold.
/// - **A member with her mates past the box is not awaited** (`set_beside`): in another space than the box, near a member who went through it.
/// The bound (PARTY_GATE_S) is unchanged for every hold that stands. LIMIT: `Gates::early` is in memory only; a box no scene speaks for is
/// held for a lone runner as before.
pub fn story_first_on() -> bool {
    std::env::var("SK_GATE_STORY_FIRST").map_or(true, |v| v != "0") // (r1140, 12-29)
}

/// `through_on`'s reading of the variable's value: anything but "0" is on.
pub fn through_from(v: Option<&str>) -> bool {
    v != Some("0")
}

/// `SK_PARTY_GATE_WALL_STAGE` (bench leg00, 12-23) default on; 0: off, a box that switches walls is a wall box only, as before:
/// let go unfired when its entrants stepped out, even when its script would also set a running main-quest stage, and never fired by
/// the party having entered it one after the other. A STAND-IN, as the whole gate is (the engine runs a box's script at the first
/// entry). The module's header has the case (Helgen's 000E151B, MQ101DragonAttack 190 -> MQ101 180).
pub fn wall_stage_on() -> bool {
    wall_stage_from(std::env::var("SK_PARTY_GATE_WALL_STAGE").ok().as_deref()) // (bench leg00, 12-23)
}

/// `wall_stage_on`'s reading of the variable's value: anything but "0" is on.
pub fn wall_stage_from(v: Option<&str>) -> bool {
    v != Some("0")
}

/// (r696, batch-1212-2104/8d0e0bdc-1, `SK_PARTY_GATE_IN_BOX`, default OFF until its gym A/B; `=1` on) A story hold fires only with
/// the party IN its box. Leg 00 on build 424: #3 crossed Helgen Keep's drawbridge into 000BA02E (defaultSetStageOnEnter: the player
/// and MQ101's alias 73, Hadvar, inside together set 500, whose fragment breaks the bridge behind them) and walked back over it to
/// her mates. r536 counts an entrant who steps out of a story hold as still in it, so at the bound the server moved #1 and #2
/// "beside #3" on the NEAR side and fired the box with no player in it; her leave had already reached the script before the held
/// enter, so the script counted the player in, Hadvar walked in, 500 broke the bridge with the whole party on the wrong side, and the
/// next box (0001C044, MQ101 550) was out of reach for the rest of the leg. The rule, for any story hold (`Hold::owes_story`, no form
/// named): it counts who is in its box NOW, as a wall hold does (`refresh`), but is never let go for being empty while the party is
/// connected; a member who stepped out is awaited again (told to walk back in); at the bound every member not in the box is moved
/// beside a member in it, or, with nobody in it, to a checked spot inside the box (`spot`'s in-box placement), and only then fires.
pub fn in_box_on() -> bool {
    // ON BY DEFAULT since batch 450 (=0 off): dev/r811 (batch-1217-1603/33ebf29f) nav-helgen-party-gate PASS (15 holds, all ok) with
    // SK_SCENE_WAIT_STOP_END, SK_PARTY_GATE_IN_BOX, SK_PARTY_GATE_STEADY, SK_PARTY_GATE_END_NAMES and SK_SCENE_WAIT_YIELD on; at 449's
    // defaults (STOP_END alone) the drill failed: the thin box 000CD6AC let go and held 6 times, unnamed ends, a host flipping holds (r828)
    std::env::var("SK_PARTY_GATE_IN_BOX").map_or(true, |v| v != "0")
}

/// (r702) `SK_PARTY_GATE_HELD_LEAVE=1` (default off): a member's leave of a box reaches the box's scripts only if they were told
/// that member's entry (`Gates::leave_told`).
pub fn held_leave_on() -> bool {
    held_leave_from(std::env::var("SK_PARTY_GATE_HELD_LEAVE").ok().as_deref())
}

fn held_leave_from(v: Option<&str>) -> bool {
    v.is_some_and(|v| v.trim() == "1")
}

/// (r761, SK_PARTY_GATE_STEADY, on by default since batch 450 (=0 off); main.rs sets `Gates::steady`) A hold's notice does not flicker while a member walks through
/// or along a thin box. nav-helgen-party-gate, batch-1216-0129/0ca408aa: box 000CD6AC (MQ101DragonAttack 120's strip, half extents
/// 1140.5 x 107 x 256) was held, let go unfired ("everyone who entered it stepped out of it") and held again 4 times in 6 s as Bjorn
/// walked the inn's floor along its edge (server.log 5665-5734); on the host's and Freya's screens "The party is waiting for you: go 10 m
/// ahead" came and went 4 times (ShieldKin-host.log 01:32:56.8-01:33:02.6), and 0010908A told #2 in, out, in, out, in in 7 s (5074-5134).
/// The rule, decided once on the server (every game gets the same stream; a late joiner the steadied state on the next resend): a member
/// told "in" a hold who is out of its boxes now is told so only once out STEADY_S; the end of a hold let go unfired waits STEADY_S and is
/// dropped when the box is held again within it (it keeps its first entry's time, r528, so the hold goes on with no end and begin
/// between). Only the notices: who the hold counts in for its fire, its bound and its let-go is unchanged (round 505: a member who
/// stepped out is awaited again at once), so the box never fires with a member outside. LIMIT: not recorded (a restart forgets them).
pub fn steady_on() -> bool {
    // ON BY DEFAULT since batch 450 (=0 off): dev/r811 (batch-1217-1603/33ebf29f) nav-helgen-party-gate PASS (15 holds, all ok) with
    // SK_SCENE_WAIT_STOP_END, SK_PARTY_GATE_IN_BOX, SK_PARTY_GATE_STEADY, SK_PARTY_GATE_END_NAMES and SK_SCENE_WAIT_YIELD on; at 449's
    // defaults (STOP_END alone) the drill failed: the thin box 000CD6AC let go and held 6 times, unnamed ends, a host flipping holds (r828)
    std::env::var("SK_PARTY_GATE_STEADY").map_or(true, |v| v != "0")
}

/// (r761) How long a step out of a held box, or its let-go, waits before the party is told (seconds): over the run's crossings (out 0.1-2.3 s
/// between entries, the told seconds left in server.log 5074-5134 and the host's log 01:32:56-01:33:03), under the games' stale time
/// (GateGuide.h kStaleS 12).
pub const STEADY_S: f64 = 3.0;

/// (r761, SK_PARTY_GATE_END_NAMES, on by default since batch 450 (=0 off); main.rs sets `Gates::end_names`) The end of a hold let go unfired names every member it
/// last told, with the part it told them (in, awaited, stuck), as round 472's every other end does ("the end names everyone"). Before, it
/// was built from the entrants left in the box, none by then: `roles end 000CD6AC -` (batch-1216-0129, server.log 5679, 5694, 5734, 5817),
/// so a screen cleared the hold only from its own last role and the scene's judge read "the end's roles leave out Bjorn, Freya, Clara".
pub fn end_names_on() -> bool {
    // ON BY DEFAULT since batch 450 (=0 off): dev/r811 (batch-1217-1603/33ebf29f) nav-helgen-party-gate PASS (15 holds, all ok) with
    // SK_SCENE_WAIT_STOP_END, SK_PARTY_GATE_IN_BOX, SK_PARTY_GATE_STEADY, SK_PARTY_GATE_END_NAMES and SK_SCENE_WAIT_YIELD on; at 449's
    // defaults (STOP_END alone) the drill failed: the thin box 000CD6AC let go and held 6 times, unnamed ends, a host flipping holds (r828)
    std::env::var("SK_PARTY_GATE_END_NAMES").map_or(true, |v| v != "0")
}

/// (r702) Who the one entry a fire tells into a box is credited to (`Gates::told_enter`): `prefer` (the member whose entry passes, or
/// the hold's anchor) if it is in the box now, else the first member in it now, else nobody: the entrant stepped out, the scripts
/// count it as in (r536's rule) and no leave of it will follow. (r705: with `in_box` too, `Gates::credit_fire`.)
pub fn fire_credit(prefer: u32, inside: &[u32]) -> Option<u32> {
    if inside.contains(&prefer) {
        Some(prefer)
    } else {
        inside.first().copied()
    }
}

/// (r1125) The members near a box: in its space, within `storyactors::NEAR` of its middle.
pub fn near_box(b: &Place, at: &[(u32, u32, [f32; 3])]) -> Vec<u32> {
    let near = |p: &[f32; 3]| (0..3).map(|k| (p[k] - b.centre[k]).powi(2)).sum::<f32>() <= crate::storyactors::NEAR * crate::storyactors::NEAR;
    at.iter().filter(|(_, space, p)| *space == b.space && near(p)).map(|a| a.0).collect()
}

/// (r1140) The members who are in another space than the box and within `storyactors::NEAR` of a mate there who is past it (`past`).
pub fn beside_past(b: &Place, past: &BTreeSet<u32>, at: &[(u32, u32, [f32; 3])]) -> Vec<u32> {
    let near = |p: &[f32; 3], q: &[f32; 3]| (0..3).map(|k| (p[k] - q[k]).powi(2)).sum::<f32>() <= crate::storyactors::NEAR * crate::storyactors::NEAR;
    let mates: Vec<_> = at.iter().filter(|m| past.contains(&m.0)).collect();
    at.iter().filter(|m| m.1 != b.space && !past.contains(&m.0) && mates.iter().any(|q| q.1 == m.1 && near(&q.2, &m.2))).map(|m| m.0).collect()
}

/// (r518) A stage's place in a gate key (a key is a list of u32: a wall's form id, or this). The top bit set (no Skyrim.esm or DLC
/// form has it), the rest FNV-1a of (quest, stage): deterministic on every machine; the record writes it like a wall.
pub fn stage_key(quest: u32, stage: u16) -> u32 {
    let mut h: u32 = 0x811C_9DC5;
    for b in quest.to_le_bytes().into_iter().chain(stage.to_le_bytes()) {
        h ^= b as u32;
        h = h.wrapping_mul(0x0100_0193);
    }
    0x8000_0000 | (h & 0x7FFF_FFFF)
}

/// `PARTY_GATE_S`: the longest a box is held after the first entry (seconds; default 45, a bad or negative value is the default).
pub fn seconds() -> f64 {
    seconds_from(std::env::var("PARTY_GATE_S").ok().as_deref())
}

pub fn seconds_from(v: Option<&str>) -> f64 {
    v.and_then(|s| s.trim().parse::<f64>().ok()).filter(|s| s.is_finite() && *s >= 0.0).unwrap_or(45.0)
}

/// One held box.
#[derive(Clone, Debug, PartialEq)]
pub struct Hold {
    pub since: f64,
    /// the members whose entry is remembered (a member who walks out again still counts)
    pub entered: BTreeSet<u32>,
    /// the walls its firing would switch on (for the log)
    pub walls: Vec<u32>,
    /// (round 472) the stragglers the bound moved beside the party (their move was sent): they count as in
    pub moved: BTreeSet<u32>,
    /// (round 472) the stragglers the bound could not move at its last try (no validated spot): the hold is kept for them
    pub stuck: BTreeSet<u32>,
    /// (round 472) when the bound last tried to move the stragglers (it retries every RESEND_S)
    pub tried: Option<f64>,
    /// (r487) the gate's other boxes entered while it is held, ascending: boxes whose firing switches the same walls are one gate
    /// (builds 395/396: 000FBC39, 000DB8FB, 000C7902), one hold keyed by its first box; a member is in when they enter any of them,
    /// and the end fires the first box, then these
    pub boxes: BTreeSet<u32>,
    /// (r536) the party's decided picks (quest, stage) owed to this hold (`Gates::owe`): run after it fires, in this order
    pub owed: Vec<(u32, u16)>,
    /// (bench leg00, `Gates::through`) the members who were in the hold's box and stepped out of it again while it is held (a story
    /// hold with `in_box`: `refresh` awaits them again). Kept in memory only: a restart forgets it, and the hold goes on as before.
    pub through: BTreeSet<u32>,
    /// (r1125, `Gates::count_entered`) the members who had entered the hold's box when the server's story disabled it: they count as in
    /// until the hold ends. In memory only, as `through`: after a restart mid-hold they are awaited, and the bound ends it as before.
    pub counted: BTreeSet<u32>,
}

impl Hold {
    /// (r536) Whether the hold still owes the story a stage: its key is main-quest stages (a story box, r518: `stage_key`, top bit),
    /// or a decided pick waits on it. Such a hold counts a member who stepped out of its box as still in it (`refresh`): its
    /// entrants walking on into the keep must not drop it with a mate still outside (diag-tower-405 A).
    pub fn owes_story(&self) -> bool {
        !self.owed.is_empty() || (!self.walls.is_empty() && self.walls.iter().all(|w| w & 0x8000_0000 != 0))
    }
}

/// (r487) Two wall lists name the same gate when they are the same set.
fn same_walls(a: &[u32], b: &[u32]) -> bool {
    a.iter().collect::<BTreeSet<_>>() == b.iter().collect::<BTreeSet<_>>()
}

/// A held box that is due: `fire` it now, or it was dropped (nobody who entered is left: as if no one had). `bound`: the bound's
/// moves were tried this tick; `stragglers`: the ones whose move was sent this tick; `anchor`: the first member in the box.
#[derive(Clone, Debug, PartialEq)]
pub struct Due {
    pub volume: u32,
    pub fire: bool,
    pub bound: bool,
    pub anchor: u32,
    pub stragglers: Vec<u32>,
    /// (r487) the gate's other boxes that were entered, fired after `volume` (ascending) when `fire`
    pub also: Vec<u32>,
}

impl Due {
    /// (r705, both on: `Gates::credit_fire`) Whom the fire of `volume` may be credited ahead to when no member the scripts do not count
    /// yet is in the box: on the hold's own box, the members this bound moved into it (`stragglers`), then the anchor (a member in it
    /// or moved in at an earlier try); none on the gate's other boxes (the bound moves the party into the hold's own box only).
    pub fn ahead(&self, volume: u32) -> Vec<u32> {
        if volume != self.volume {
            return Vec::new();
        }
        let mut v = self.stragglers.clone();
        if self.anchor != 0 && !v.contains(&self.anchor) {
            v.push(self.anchor);
        }
        v
    }
}

/// (round 472) How a hold ended, for its `end` notice: every member who entered (with the one whose arrival completed the party,
/// `last`) and every member the bound moved.
#[derive(Clone, Debug, Default, PartialEq)]
struct End {
    entered: Vec<u32>,
    last: Option<u32>,
    moved: Vec<u32>,
    /// (r761) the box's script ran (false: let go unfired); `steady` holds back only a let-go's end
    fired: bool,
    /// (r761, `end_names`) a let-go's members it last told awaited or stuck, named with that part at its end
    awaited: Vec<u32>,
    stuck: Vec<u32>,
}

#[derive(Default)]
pub struct Gates {
    holds: BTreeMap<u32, Hold>,
    /// (round 445) what the party was last told of each box (`notices`): its hold's start, who had entered, who was awaited, when
    told: BTreeMap<u32, Told>,
    /// (round 445) the boxes whose hold ended since the last `notices`
    ended: BTreeMap<u32, End>,
    /// (round 472, r487) the boxes that fired, with the walls predicted at the fire (sorted; None: unknown, a version 1 record):
    /// re-entering one while `trigger_walls` predicts the same walls is not held again (its script ran once on the party's behalf: a
    /// set-stage box that acted has its stage done and switches no wall now; one whose prerequisites were not met did nothing). LIMIT:
    /// one whose prerequisites become met later with the same walls predicted fires unheld.
    done: BTreeMap<u32, Option<Vec<u32>>>,
    /// (round 472) the campaign's `partygate.txt` (`open`): the holds and the fired boxes, rewritten whole on every change
    path: Option<std::path::PathBuf>,
    /// (round 472) restored holds count their time from 0: moved onto the server's clock at the first call
    rebase: bool,
    /// (round 505, diag 1208f A2) boxes of another gate entered while a hold is open, with the walls predicted at the entry: they wait
    /// behind the open hold (one hold per party at a time) and are looked at again when it ends (`refresh`). LIMIT: not persisted (a
    /// restart forgets them; the next entry asks again).
    pending: BTreeMap<u32, Vec<u32>>,
    /// (bench leg00, `through`) the members who entered a box while it waited behind another hold (`pending`): when its own hold
    /// opens they have been through it (`Hold::through`). In memory only.
    passed: BTreeMap<u32, BTreeSet<u32>>,
    /// (bench leg00) `wall_stage_on()` (SK_PARTY_GATE_WALL_STAGE), set by `Gates::open`: a wall box whose script would also set a
    /// running main-quest stage (`owes_stage`) fires once the whole party has entered it, one after the other; false: as before
    pub wall_stage: bool,
    /// (bench leg00, `wall_stage`) the wall boxes main.rs said would also set a running main-quest stage (`owes_stage`), each with
    /// the members who have entered it since. In memory only.
    walked: BTreeMap<u32, BTreeSet<u32>>,
    /// A move was sent, but the last pose may still occupy another queued box.
    /// Like the queue itself, this is transient. Never extend an active hold.
    moving_until: BTreeMap<u32, f64>,
    /// (round 505) boxes that waited behind a hold and pass now (box, a member in it): `tick` fires them
    ready: Vec<(u32, u32)>,
    /// (r528, diag-tower-403 A) when the party first entered each box the gate held or queued, until it fires: a hold's bound counts
    /// from here, so a hold let go when its entrants stepped out and opened again by the next entry does not restart its 45 s (the
    /// tower-top boxes 00107A90 / 001093B4 were held at least 12 times and never fired; the story stopped at DragonAttack 50). LIMIT: not
    /// persisted (a restart counts from the next entry, as `pending`).
    first: BTreeMap<u32, f64>,
    /// (r536) owed picks whose hold ended, for `take_paid`
    paid: Vec<(u32, u16)>,
    /// (r696, `in_box_on`, main.rs sets it at start) a story hold counts who is in its box now and its bound brings the party INTO
    /// the box (see `in_box_on`); false: r536's rule (an entrant who stepped out still counts as in, the bound's anchor)
    pub in_box: bool,
    /// (r884, `pending_owed_on`, main.rs sets it at start) a box that waited behind a hold and still owes the story is held empty, not
    /// dropped, when nobody is in it at the hold's end (`refresh_keyed`); false: dropped, as before
    pub pending_owed: bool,
    /// (bench leg00) `through_on()` (SK_PARTY_GATE_THROUGH), set by `Gates::open`: a held story box fires at a member's entry when every
    /// other member has been in it since the hold began (`enter_gate`); false: only who is in it now counts, as before
    pub through: bool,
    /// (r1125) `entered_counts_on()` (SK_GATE_ENTERED_COUNTS), set by `Gates::open`: a held story box the server disabled counts the
    /// members who entered it during the hold (`count_entered`); false: only who is in it now, as before
    pub entered_counts: bool,
    /// (r1140) `story_first_on()` (SK_GATE_STORY_FIRST), set by `Gates::open`; false: as before
    pub story_first: bool,
    /// (r1140) the boxes whose turn has not come (`set_early`), of those asked about (`turn_asks`)
    early_now: BTreeSet<u32>,
    /// (r1140) the boxes entered before their turn, each with the members who have entered it. No hold, no bound. In memory only.
    early: BTreeMap<u32, BTreeSet<u32>>,
    /// (r1140) (box, member): she is in another space than the box, near a member who is past it (`set_beside`)
    beside: BTreeSet<(u32, u32)>,
    /// (r1044) (box, member): the member is on the box's far side NOW, by the server's own positions (`set_sides`, gatesides.rs; main.rs
    /// asks before every `enter_gate` and `refresh`). Empty (nobody asked, or a box whose far side is not known): nobody counts as
    /// through a box, every member must be in it at once. In memory only.
    far: BTreeSet<(u32, u32)>,
    /// (r1125, `nothing_shuts_on`) (box, member): the box shuts nothing and the member is near it: not awaited (`set_excused`)
    excused: BTreeSet<(u32, u32)>,
    /// (r702, `held_leave`) the (box, member) entries the box's scripts were told: an entry that passed, or the one entry a fire
    /// tells, credited to a member in the box then (`fire_credit`; r705, both on: or credited ahead, `credit_fire`). A member's leave
    /// reaches the scripts only if its entry did (`leave_told`). Not recorded: after a restart the trigger module forgets who is in a
    /// box too, so a leave follows a new entry.
    heard: BTreeSet<(u32, u32)>,
    /// (r702) `held_leave_on()` (SK_PARTY_GATE_HELD_LEAVE), set by main.rs; false: every leave is told, as before
    pub held_leave: bool,
    /// (r761) `steady_on()` (SK_PARTY_GATE_STEADY), set by main.rs: the notices do not flicker for a thin box (`steady_on`)
    pub steady: bool,
    /// (r761) `end_names_on()` (SK_PARTY_GATE_END_NAMES), set by main.rs: a let-go end names its members (`end_names_on`)
    pub end_names: bool,
    /// (r761, `steady`) a member told "in" a hold who is out of its boxes now: (box, member) -> since when (told out at STEADY_S)
    out_since: BTreeMap<(u32, u32), f64>,
    /// (r761, `steady`) a let-go hold's end, told at the time given unless its box is held again first
    letgo: BTreeMap<u32, (End, f64)>,
    pub fired: u64,
    pub held: u64,
    pub bounds: u64,
    /// (round 472) bound tries that could not move every straggler (the hold kept)
    pub kept: u64,
}

fn names(ids: impl IntoIterator<Item = u32>) -> String {
    ids.into_iter().map(|i| format!("#{i}")).collect::<Vec<_>>().join(" ")
}

/// (round 472) The campaign file's name and version (`Gates::open`, `record`).
pub const FILE: &str = "partygate.txt";
pub const RECORD_HEADER: &str = "partygate 2";
/// (r487) the round 472 record, still read (its fired boxes with unknown walls)
pub const RECORD_HEADER_V1: &str = "partygate 1";

fn sorted(mut v: Vec<u32>) -> Vec<u32> {
    v.sort_unstable();
    v.dedup();
    v
}

fn ids_rec(ids: &BTreeSet<u32>) -> String {
    list(&ids.iter().copied().collect::<Vec<_>>())
}

fn ids_read(s: &str) -> Result<BTreeSet<u32>, String> {
    if s == "-" {
        return Ok(BTreeSet::new());
    }
    s.split(',').map(|x| x.parse::<u32>().map_err(|_| format!("bad id {x:?}"))).collect()
}

impl Gates {
    /// (r536) A story decision the party decided (main.rs `tick_vote`: the vote's pick, a stage of `quest`): while a hold is open
    /// (one per party at a time) the party is not together, so a main-quest pick is OWED to that hold, not run: it runs (`take_paid`)
    /// right after the hold's box fires, once the whole party is in or the bound has brought the stragglers in. Some: owed (the log's
    /// line); None: run it now (no hold open, or a side quest's pick).
    pub fn owe(&mut self, quest: u32, stage: u16, main_quest: bool, now: f64) -> Option<String> {
        if !main_quest {
            return None;
        }
        self.rebase(now);
        let (&volume, h) = self.holds.iter_mut().next()?;
        if !h.owed.contains(&(quest, stage)) {
            h.owed.push((quest, stage));
        }
        let ins: Vec<u32> = h.moved.iter().copied().collect::<BTreeSet<_>>().union(&h.entered).copied().collect();
        let line = format!(
            "the party's pick {quest:08X} {stage} is OWED to the held box {volume:08X} ({:.1} s held; in: {}): it runs once that box fires, with the whole party in or brought in by the bound, not now",
            now - h.since,
            names(ins)
        );
        self.save(now);
        Some(line)
    }

    /// (r536) The owed picks whose hold ended (fired, or let go with nobody left to wait with), in the order owed: run each now,
    /// after the box's own script.
    pub fn take_paid(&mut self) -> Vec<(u32, u16)> {
        std::mem::take(&mut self.paid)
    }

    pub fn is_empty(&self) -> bool {
        self.holds.is_empty() && self.pending.is_empty() && self.ready.is_empty()
    }

    /// (r761) A box is held for the party now (one hold per party at a time), or a let-go's end is still held back (`steady`): its
    /// notice stands on every screen. main.rs's one-hold-shown rule (SK_SCENE_WAIT_YIELD) reads it.
    pub fn holding(&self) -> bool {
        !self.holds.is_empty() || !self.letgo.is_empty()
    }

    pub fn hold(&self, volume: u32) -> Option<&Hold> {
        self.holds.get(&volume)
    }

    /// (r702) The scripts of `volume` were told `who`'s entry (an entry that passed, or a fire credited to `who`: `fire_credit`).
    pub fn told_enter(&mut self, volume: u32, who: u32) {
        if self.held_leave {
            self.heard.insert((volume, who));
        }
    }

    /// (r702, `held_leave`) `who` left `volume`: are its scripts told? Off: always, as before. On: only if they were told `who`'s entry.
    /// The engine never sends a body's OnTriggerLeave before its OnTriggerEnter; the gate holds an entry and used to pass its leave,
    /// so a counting script (defaultOnEnter's `modTargetCount`, floored at 0) lost a body still in its box. MQ101's 000BA02E, build 426:
    /// Hadvar in it (1 of 2), #3's held entry, her leave told (0), the fire's entry (1): 500 never came (r702).
    pub fn leave_told(&mut self, volume: u32, who: u32) -> bool {
        !self.held_leave || self.heard.remove(&(volume, who))
    }

    /// (r705) Both switches on (`in_box` and `held_leave`): the module doc's "Both on". Either alone: each keeps its own rule.
    pub fn both(&self) -> bool {
        self.in_box && self.held_leave
    }

    /// (r705) `who`'s entry into `volume` passed the gate: are its scripts told? Alone: yes (with `held_leave` it is kept for its leave,
    /// `told_enter`). Both on: not when the scripts count `who` in that box already: a fire's entry was credited to it ahead
    /// (`credit_fire`) and this is that body arriving, placed by its game. Its leave is told once, as any told entry's: the engine never
    /// sends a body's OnTriggerEnter twice without its OnTriggerLeave between.
    pub fn entry_told(&mut self, volume: u32, who: u32) -> bool {
        if self.both() && self.heard.contains(&(volume, who)) {
            return false;
        }
        self.told_enter(volume, who);
        true
    }

    /// (r705) Who the one entry a fire tells into `volume` is credited to, kept for its leave (`told_enter`). Alone: r702's
    /// `fire_credit(prefer, inside)` (with `held_leave` off nothing is kept). Both on: `fire_credit`'s pick among the members in the box
    /// whom the scripts do not count in it yet; with none, the first of `ahead` they do not count yet (`Due::ahead`: the members that
    /// fire's bound moved into the box, then the anchor): **credited ahead**, its game has not placed it yet, and its own entry is then
    /// not told again (`entry_told`); else nobody (the gate's other boxes, r487, with nobody in them: as alone).
    pub fn credit_fire(&mut self, volume: u32, prefer: u32, inside: &[u32], ahead: &[u32]) -> Option<u32> {
        let w = if self.both() {
            let fresh: Vec<u32> = inside.iter().copied().filter(|p| !self.heard.contains(&(volume, *p))).collect();
            fire_credit(prefer, &fresh).or_else(|| ahead.iter().copied().find(|p| !self.heard.contains(&(volume, *p))))
        } else {
            fire_credit(prefer, inside)
        };
        if let Some(w) = w {
            self.told_enter(volume, w);
        }
        w
    }

    /// (r705, both on) The boxes whose scripts still count `who` in once its trigger leaves were told (main.rs `on_disconnect`): a
    /// fire's entry credited to it ahead whose game never placed it in the box. Their leaves are told now, as the engine takes a body
    /// that leaves the world out of its triggers. Alone: none (with `held_leave` alone every entry the scripts were told is a body in
    /// its box, whose leave the trigger module reports itself).
    pub fn take_heard(&mut self, who: u32) -> Vec<u32> {
        if !self.both() {
            return Vec::new();
        }
        let boxes: Vec<u32> = self.heard.iter().filter(|(_, w)| *w == who).map(|(v, _)| *v).collect();
        for v in &boxes {
            self.heard.remove(&(*v, who));
        }
        boxes
    }

    /// (r487) The hold `volume` belongs to: its own, or the one it joined as another box of the same gate.
    fn gate_of(&self, volume: u32) -> Option<u32> {
        if self.holds.contains_key(&volume) {
            return Some(volume);
        }
        self.holds.iter().find(|(_, h)| h.boxes.contains(&volume)).map(|(&k, _)| k)
    }

    /// (round 472, r487) Whether `volume` fired (and so is held again only when its walls prediction changes).
    pub fn has_fired(&self, volume: u32) -> bool {
        self.done.contains_key(&volume)
    }

    fn rebase(&mut self, now: f64) {
        if std::mem::take(&mut self.rebase) {
            for h in self.holds.values_mut() {
                h.since += now;
                h.tried = h.tried.map(|t| t + now);
            }
        }
    }

    /// (round 472) The record (`partygate.txt`): header, `done <box> <walls predicted at the fire | - none | ? unknown>` per fired box
    /// (r487, version 2; version 1's `done <box> <revision>` reads as unknown walls), `hold <box> <held s> <walls> <entered> <moved>
    /// <stuck> <tried s ago | ->` per live hold, `end <lines>`. Times are relative to `now` (the server's clock restarts).
    pub fn record(&self, now: f64) -> String {
        let hexes = |ws: &[u32]| if ws.is_empty() { "-".to_string() } else { ws.iter().map(|w| format!("{w:08X}")).collect::<Vec<_>>().join(",") };
        let mut body = Vec::new();
        for (v, w) in &self.done {
            body.push(format!("done {v:08X} {}", w.as_deref().map_or("?".to_string(), hexes)));
        }
        for (v, h) in &self.holds {
            let walls = hexes(&h.walls);
            let tried = h.tried.map_or("-".to_string(), |t| format!("{:.3}", now - t));
            // (r487) the gate's other boxes, a 9th word only when there are any (a record with none reads as before)
            let boxes = if h.boxes.is_empty() { String::new() } else { format!(" {}", h.boxes.iter().map(|b| format!("{b:08X}")).collect::<Vec<_>>().join(",")) };
            body.push(format!("hold {v:08X} {:.3} {walls} {} {} {} {tried}{boxes}", now - h.since, ids_rec(&h.entered), ids_rec(&h.moved), ids_rec(&h.stuck)));
        }
        // (r536) `owe <box> <quest> <stage>` per pick owed to a hold, in the order owed, after the holds (none: a record as before)
        for (v, h) in &self.holds {
            for (q, s) in &h.owed {
                body.push(format!("owe {v:08X} {q:08X} {s}"));
            }
        }
        let mut out = format!("{RECORD_HEADER}\n");
        for l in &body {
            out.push_str(l);
            out.push('\n');
        }
        out.push_str(&format!("end {}\n", body.len()));
        out
    }

    /// (round 472) A record read back, all or nothing (Err: the reason; then nothing is restored). The holds resume on the server's
    /// clock at the first call after (their held time and last try kept).
    pub fn restore(&mut self, text: &str) -> Result<String, String> {
        let lines: Vec<&str> = text.lines().collect();
        let v1 = lines.first() == Some(&RECORD_HEADER_V1);
        if lines.first() != Some(&RECORD_HEADER) && !v1 {
            return Err(format!("not a party gate record (header {:?})", lines.first()));
        }
        let body = &lines[1..lines.len().saturating_sub(1).max(1)];
        if lines.len() < 2 || lines.last().and_then(|l| l.strip_prefix("end ")).and_then(|n| n.parse::<usize>().ok()) != Some(body.len()) {
            return Err(format!("torn: {} body lines", body.len()));
        }
        let hex = |s: &str| u32::from_str_radix(s, 16).map_err(|_| format!("bad form {s:?}"));
        let num = |s: &str| s.parse::<f64>().ok().filter(|x| x.is_finite()).ok_or(format!("bad number {s:?}"));
        let (mut done, mut holds) = (BTreeMap::new(), BTreeMap::new());
        for l in body {
            let t: Vec<&str> = l.split(' ').collect();
            match (t.first().copied(), t.len()) {
                (Some("done"), 3) if v1 => {
                    t[2].parse::<u64>().map_err(|_| format!("bad revision in {l:?}"))?;
                    done.insert(hex(t[1])?, None);
                }
                (Some("done"), 3) => {
                    let w = match t[2] {
                        "?" => None,
                        "-" => Some(Vec::new()),
                        s => Some(sorted(s.split(',').map(hex).collect::<Result<Vec<_>, _>>()?)),
                    };
                    done.insert(hex(t[1])?, w);
                }
                (Some("hold"), 8 | 9) => {
                    let walls = if t[3] == "-" { Vec::new() } else { t[3].split(',').map(hex).collect::<Result<Vec<_>, _>>()? };
                    let tried = if t[7] == "-" { None } else { Some(-num(t[7])?) };
                    let boxes = match t.get(8) {
                        Some(b) => b.split(',').map(hex).collect::<Result<BTreeSet<_>, _>>()?,
                        None => BTreeSet::new(),
                    };
                    holds.insert(hex(t[1])?, Hold { since: -num(t[2])?, entered: ids_read(t[4])?, walls, moved: ids_read(t[5])?, stuck: ids_read(t[6])?, tried, boxes, owed: Vec::new(), through: BTreeSet::new(), counted: BTreeSet::new() });
                }
                (Some("owe"), 4) if !v1 => {
                    let h: &mut Hold = holds.get_mut(&hex(t[1])?).ok_or(format!("owed to no hold: {l:?}"))?;
                    h.owed.push((hex(t[2])?, t[3].parse::<u16>().map_err(|_| format!("bad stage in {l:?}"))?));
                }
                _ => return Err(format!("bad line {l:?}")),
            }
        }
        let msg = format!("{} held box(es) resumed ({}), {} fired box(es) remembered", holds.len(), names(holds.keys().copied()), done.len());
        (self.done, self.holds, self.rebase) = (done, holds, true);
        Ok(msg)
    }

    /// (round 472) The gate of a campaign in `dir` (none: kept in memory only), restored from its `partygate.txt` when there is one.
    /// The line is the log's.
    pub fn open(dir: &str) -> (Gates, Option<String>) {
        let mut g = Gates { through: through_on(), entered_counts: entered_counts_on(), wall_stage: wall_stage_on(), story_first: story_first_on(), ..Gates::default() };
        if dir.is_empty() {
            return (g, None);
        }
        let p = std::path::Path::new(dir).join(FILE);
        let line = std::fs::read_to_string(&p).ok().map(|t| match g.restore(&t) {
            Ok(m) => format!("party gate: {} read: {m}", p.display()),
            Err(e) => format!("party gate: {} refused ({e}): no hold resumed", p.display()),
        });
        g.path = Some(p);
        (g, line)
    }

    fn save(&self, now: f64) {
        let Some(p) = self.path.as_ref() else { return };
        if let Err(e) = crate::story::write_runtime_file(p, &self.record(now)) {
            eprintln!("party gate: {} not written: {e}", p.display());
        }
    }

    /// `ahead`: the members who went through it and are on its far side (`ahead`): in the end's list and roles too, as `in` (the end
    /// names everyone, round 472; before r1044 it left them out: `roles end 001095D8 1:last`, their screens never cleared by it).
    fn finish(&mut self, volume: u32, h: &Hold, last: Option<u32>, ahead: &BTreeSet<u32>, now: f64) {
        let moved: Vec<u32> = h.moved.iter().copied().collect();
        let entered: Vec<u32> = h.entered.union(ahead).copied().filter(|e| !h.moved.contains(e)).collect();
        self.ended.insert(volume, End { entered, last, moved, fired: true, ..Default::default() });
        for b in std::iter::once(volume).chain(h.boxes.iter().copied()) {
            self.done.insert(b, Some(sorted(h.walls.clone())));
            self.first.remove(&b);
            self.walked.remove(&b);
        }
        // (r536) the picks it owed run now, after its box (the caller fires the box, then `take_paid`)
        self.paid.extend(h.owed.iter().copied());
        self.fired += 1;
        self.save(now);
    }

    /// (bench leg00, `wall_stage`) main.rs, right after the entry whose key it read: the wall box `volume` would also set a running
    /// main-quest stage now (`Story::trigger_story_stages` is not empty), and `who` entered it with `inside` in it. From here on the
    /// gate remembers who has entered it (`enter_gate`). Off (`wall_stage` false): nothing is kept. -> true when it was not known yet.
    pub fn owes_stage(&mut self, volume: u32, who: u32, party: &[u32], inside: &[u32]) -> bool {
        if !self.wall_stage || self.done.contains_key(&volume) {
            return false;
        }
        let new = !self.walked.contains_key(&volume);
        self.walked.entry(volume).or_default().extend(party.iter().copied().filter(|p| *p == who || inside.contains(p)));
        new
    }

    /// (bench leg00, `wall_stage`) Whether the whole `party` has entered the wall-and-stage box `volume` since it was first asked and
    /// (r1044) each is in it (`inside`) or on its far side now: its walls never close with a member behind them.
    fn all_walked(&self, volume: u32, party: &[u32], inside: &[u32]) -> bool {
        let walked = self.wall_stage && !party.is_empty() && self.walked.get(&volume).is_some_and(|w| party.iter().all(|p| w.contains(p)));
        walked && {
            let ahead = self.ahead(volume, self.holds.get(&volume));
            party.iter().all(|p| inside.contains(p) || ahead.contains(p))
        }
    }

    /// (r1044) The members who went through `volume` (its hold `h`, a story hold with `through`; or a wall box that owes a stage,
    /// `walked`) and are on its far side NOW (`set_sides`), of every box of the hold. They are not awaited, not moved by the bound, and
    /// told `in`: their screens say whom they wait for. One who was in it and is not on its far side is awaited, as one never in it.
    /// (r1125) And those counted when its box was disabled (`Hold::counted`), wherever they are now.
    fn ahead(&self, volume: u32, h: Option<&Hold>) -> BTreeSet<u32> {
        let mut out = self.past(volume, h);
        out.extend(h.into_iter().flat_map(|h| h.counted.iter().copied()));
        out.extend(self.excused_from(volume, h));
        if self.story_first && h.is_some_and(|h| h.owes_story()) {
            out.extend(self.beside.iter().filter(|b| b.0 == volume).map(|b| b.1)); // (r1140)
        }
        out
    }

    /// (r1140) The boxes `set_early` is asked about: held, waiting, and entered before their turn (main.rs adds the one entered now).
    pub fn turn_asks(&self) -> BTreeSet<u32> {
        if !self.story_first {
            return BTreeSet::new();
        }
        let mut out = self.open_boxes();
        out.extend(self.early.keys().copied());
        out
    }

    /// (r1140) Those of `turn_asks` whose turn has not come now (`Story::box_waits_for_scene`). The whole truth each time, as `set_sides`.
    pub fn set_early(&mut self, early: BTreeSet<u32>) {
        self.early_now = early;
    }

    /// (r1140) The members past `volume` now: through it, in its hold or while it waited, and on its far side.
    pub fn past_now(&self, volume: u32) -> BTreeSet<u32> {
        let mut out = self.past(volume, self.holds.get(&volume));
        out.extend(self.passed.get(&volume).into_iter().flatten().copied().filter(|p| self.far.contains(&(volume, *p))));
        out
    }

    /// (r1140) (box, member) for each open box and each member who is with a mate past it, in another space than the box's.
    pub fn set_beside(&mut self, beside: BTreeSet<(u32, u32)>) {
        self.beside = beside;
    }

    /// (r1125, `nothing_shuts_on`) The members not awaited because `volume` (every box of its hold `h`) shuts nothing and they are near it.
    fn excused_from(&self, volume: u32, h: Option<&Hold>) -> BTreeSet<u32> {
        if !self.in_box || h.is_some_and(|h| !h.owes_story()) {
            return BTreeSet::new();
        }
        let boxes: Vec<u32> = std::iter::once(volume).chain(h.into_iter().flat_map(|h| h.boxes.iter().copied())).collect();
        self.excused.iter().filter(|e| e.0 == volume).map(|e| e.1).filter(|p| boxes.iter().all(|b| self.excused.contains(&(*b, *p)))).collect()
    }

    /// (r1125) The boxes `set_excused` is asked about: held, and waiting behind a hold (main.rs adds the one entered now).
    pub fn open_boxes(&self) -> BTreeSet<u32> {
        self.holds.iter().flat_map(|(&v, h)| std::iter::once(v).chain(h.boxes.iter().copied())).chain(self.pending.keys().copied()).collect()
    }

    /// (r1125, `nothing_shuts_on`) The whole truth each time, as `set_sides`: (box, member) for each box that shuts nothing and each
    /// member near it now.
    pub fn set_excused(&mut self, excused: BTreeSet<(u32, u32)>) {
        self.excused = excused;
    }

    /// (r1044) `ahead` by the box's far side alone: the members a straggler may be brought to when nobody is in the box.
    fn past(&self, volume: u32, h: Option<&Hold>) -> BTreeSet<u32> {
        let mut been: BTreeSet<u32> = BTreeSet::new();
        if self.through && self.in_box {
            been.extend(h.filter(|h| h.owes_story()).into_iter().flat_map(|h| h.through.iter().copied()));
        }
        if self.wall_stage {
            been.extend(self.walked.get(&volume).into_iter().flatten().copied());
        }
        been.retain(|p| std::iter::once(volume).chain(h.into_iter().flat_map(|h| h.boxes.iter().copied())).all(|b| self.far.contains(&(b, *p))));
        been
    }

    /// (r1044) Whose side of which box counts now, for `set_sides`: (box, member) for each member who has been in a held box, in one
    /// that waits behind a hold, or in a wall box that owes a stage (that one: with a hold open on it, or once the whole party has).
    pub fn side_asks(&self, party: &[u32]) -> BTreeSet<(u32, u32)> {
        let mut out = BTreeSet::new();
        let mut add = |v: u32, who: &BTreeSet<u32>| out.extend(who.iter().filter(|p| party.contains(p)).map(|p| (v, *p)));
        if self.through && self.in_box {
            for (&v, h) in self.holds.iter().filter(|(_, h)| h.owes_story()) {
                for b in std::iter::once(v).chain(h.boxes.iter().copied()) {
                    add(b, &h.entered);
                    add(b, &h.through);
                }
            }
            for (&v, who) in self.passed.iter().chain(&self.early) {
                add(v, who);
            }
        }
        if self.wall_stage {
            for (&v, who) in &self.walked {
                if let Some(h) = self.holds.get(&v) {
                    for b in std::iter::once(v).chain(h.boxes.iter().copied()) {
                        add(b, who);
                    }
                } else if party.iter().filter(|p| !who.contains(p)).count() <= 1 {
                    // (the last one's own entry needs the answer: asked before it, or a hold would stand for a tick)
                    add(v, who);
                }
            }
        }
        out
    }

    /// (r1044) The (box, member) pairs of `side_asks` whose member is on the box's far side now, by the server's own positions. The whole
    /// truth each time: a pair left out is not on it (in the box, back on the near side, or the side is not known). The log's lines.
    pub fn set_sides(&mut self, far: BTreeSet<(u32, u32)>) -> Vec<String> {
        let mut lines = Vec::new();
        for (&v, h) in self.holds.iter().filter(|(_, h)| h.owes_story()) {
            for &p in h.through.iter().filter(|p| !h.entered.contains(p)) {
                match (self.far.contains(&(v, p)), far.contains(&(v, p))) {
                    (false, true) => lines.push(format!("#{p} is on the far side of the held box {v:08X} now: not awaited, waits for the party (SK_PARTY_GATE_THROUGH)")),
                    (true, false) => lines.push(format!("#{p} is not on the far side of the held box {v:08X} any more: awaited again")),
                    _ => {}
                }
            }
        }
        self.far = far;
        lines
    }

    /// (r1044) Nothing for main.rs's tick to look at: `is_empty`, and no wall box that owes a stage waits for the party.
    pub fn idle(&self) -> bool {
        self.is_empty() && self.walked.is_empty() && self.early.is_empty()
    }

    /// (r1044) A wall box that owes a stage fires with no hold open on it: a notice of its last hold that still stands on the screens (a
    /// let-go's end is held back, `steady`) ends as a fire's, everyone named.
    fn fired_unheld(&mut self, volume: u32, party: &[u32], last: Option<u32>) {
        if self.told.contains_key(&volume) {
            self.letgo.remove(&volume);
            self.ended.insert(volume, End { entered: party.to_vec(), last, fired: true, ..Default::default() });
        }
    }

    /// (r1140) `volume`, a story box with the key `walls`, is entered before its turn.
    fn early_box(&self, volume: u32, walls: &[u32]) -> bool {
        self.story_first && self.in_box && self.early_now.contains(&volume) && !walls.is_empty() && walls.iter().all(|w| w & 0x8000_0000 != 0)
    }

    /// (r1140) `refresh_keyed`'s part before the queue: a hold whose box is not due yet any more (a scene that leads to it began) is let go
    /// unfired and its owed picks run; a box entered early whose turn has come goes through the queue as any box that waited.
    fn refresh_early(&mut self, key_now: &mut impl FnMut(u32) -> Option<Vec<u32>>) -> Vec<String> {
        let mut lines = Vec::new();
        for v in self.holds.iter().filter(|(v, h)| h.moved.is_empty() && self.early_box(**v, &h.walls)).map(|(&v, _)| v).collect::<Vec<_>>() {
            let h = self.holds.remove(&v).unwrap();
            lines.push(format!("the held box {v:08X} is let go unfired: a scene that leads to its stage plays now, it is not its turn (SK_GATE_STORY_FIRST)"));
            let been: BTreeSet<u32> = h.entered.union(&h.through).copied().collect();
            for b in std::iter::once(v).chain(h.boxes.iter().copied()) {
                self.first.remove(&b);
                self.early.entry(b).or_default().extend(been.iter().copied());
            }
            self.paid.extend(h.owed);
            let told = self.told.get(&v).map(|t| (t.entered.clone(), t.awaited.clone())).unwrap_or_default();
            self.ended.insert(v, End { entered: told.0, awaited: told.1, ..Default::default() });
        }
        for v in self.early.keys().copied().filter(|v| !self.early_now.contains(v)).collect::<Vec<_>>() {
            let been = self.early.remove(&v).unwrap();
            let Some(key) = key_now(v).filter(|k| !k.is_empty()) else { continue }; // (its stage came without it)
            lines.push(format!("{v:08X}, entered before its turn by {}: its turn has come (SK_GATE_STORY_FIRST)", names(been.iter().copied())));
            self.pending.entry(v).or_insert(key);
            self.passed.entry(v).or_default().extend(been);
        }
        lines
    }

    /// Player `who` entered `volume`. `party`: the living, connected members (with `who`); `inside`: the players in the box now;
    /// `walls`: what its firing would switch on (asked only when someone is still outside). true: run the box's script now (once);
    /// false: held. The lines are the log's.
    pub fn enter(&mut self, volume: u32, who: u32, party: &[u32], inside: &[u32], now: f64, walls: impl FnOnce() -> Vec<u32>) -> (bool, Vec<String>) {
        let (fire, lines) = self.enter_gate(volume, who, party, inside, now, walls);
        (!fire.is_empty(), lines)
    }

    /// (r487) `enter` with the boxes to fire now, in order (empty: held): `[volume]` for a box that passes; a gate of several boxes
    /// (the same walls) that the entry completes fires its first box, then the others entered while it was held.
    pub fn enter_gate(&mut self, volume: u32, who: u32, party: &[u32], inside: &[u32], now: f64, walls: impl FnOnce() -> Vec<u32>) -> (Vec<u32>, Vec<String>) {
        let (fire, lines) = self.enter_gate_in(volume, who, party, inside, now, walls);
        if self.story_first {
            // (r1140) it runs now: what it owed is paid, its place in the queue goes
            for v in &fire {
                self.pending.remove(v);
                self.passed.remove(v);
                self.early.remove(v);
            }
        }
        (fire, lines)
    }

    fn enter_gate_in(&mut self, volume: u32, who: u32, party: &[u32], inside: &[u32], now: f64, walls: impl FnOnce() -> Vec<u32>) -> (Vec<u32>, Vec<String>) {
        self.rebase(now);
        let mut lines = Vec::new();
        // During the short recheck, refresh owns the pending box. A new
        // entry will be in its occupancy, never a second fire alongside it.
        if self.holds.is_empty() && self.pending.contains_key(&volume) && !self.moving_until.is_empty() {
            return (Vec::new(), lines);
        }
        let mut walls = Some(walls);
        let mut known: Option<Vec<u32>> = None;
        // (bench leg00, SK_PARTY_GATE_WALL_STAGE) a wall box that also owes a stage: this entry is remembered, and when it makes
        // the whole party's, one after the other, the box fires now (its own hold, if one is open, ends fired; nobody is moved).
        // While ANOTHER hold is open it waits behind it as any box does, and `refresh` fires it when that one ends.
        if self.wall_stage && self.walked.contains_key(&volume) {
            self.walked.get_mut(&volume).unwrap().extend(party.iter().copied().filter(|p| *p == who || inside.contains(p)));
            let others: Vec<u32> = party.iter().copied().filter(|p| *p != who && !inside.contains(p)).collect();
            let mine = self.holds.contains_key(&volume);
            if !others.is_empty() && (mine || self.holds.is_empty()) && self.all_walked(volume, party, &[inside, &[who]].concat()) {
                let ahead = self.ahead(volume, self.holds.get(&volume));
                lines.push(format!(
                    "#{who} enters {volume:08X}, which also sets a main-quest stage: {} went through it before, the whole party has entered, it fires once (SK_PARTY_GATE_WALL_STAGE=0: held and let go unfired, as a wall box)",
                    names(others)
                ));
                self.pending.remove(&volume);
                self.passed.remove(&volume);
                self.walked.remove(&volume);
                match self.holds.remove(&volume) {
                    // its own hold is open (a member is still in the box): the hold ends fired, as an entry that completes it
                    Some(mut h) => {
                        h.entered.insert(who);
                        self.finish(volume, &h, Some(who), &ahead, now);
                        return (std::iter::once(volume).chain(h.boxes.iter().copied()).collect(), lines);
                    }
                    // no hold open: it fires as a box that passes, and is remembered as fired with the walls it predicts now
                    None => {
                        let w = (walls.take().unwrap())();
                        self.done.insert(volume, Some(sorted(w)));
                        self.first.remove(&volume);
                        self.fired += 1;
                        self.fired_unheld(volume, party, Some(who));
                        self.save(now);
                        return (vec![volume], lines);
                    }
                }
            }
        }
        // (r487) a box of a held gate, or a box whose walls are a held gate's: the entry is that gate's (one hold per gate)
        let mut key = self.gate_of(volume);
        let outside = party.iter().any(|p| *p != who && !inside.contains(p));
        if key.is_none() && outside {
            if let Some(fired) = self.done.get(&volume).cloned() {
                // (round 472, runs 1208: 000C7902 held ~40 times, its fire doing nothing each time; r487, server.log 396: D9622 and
                // C7902 re-armed by unrelated stages) fired once already: held again only when the walls it would switch changed
                let w = (walls.take().unwrap())();
                if fired.as_deref() == Some(&sorted(w.clone())[..]) {
                    lines.push(format!("#{who} re-enters {volume:08X}, which fired with the same walls predicted: not held again"));
                    self.first.remove(&volume);
                    return (vec![volume], lines);
                }
                known = Some(w);
            }
            // (round 505, diag 1208f A3: 000C7902 held 24 s for the 19 walls 000FBC39 had already fired with; 000D7D79 for 000D9622's)
            // a fired gate is matched by its walls, not only by its box: another box whose firing predicts the same walls is that gate
            let w = known.take().unwrap_or_else(|| (walls.take().unwrap())());
            if !w.is_empty() {
                let ws = sorted(w.clone());
                if let Some((&first, _)) = self.done.iter().find(|(&b, f)| b != volume && f.as_deref() == Some(&ws[..])) {
                    lines.push(format!("#{who} enters {volume:08X}, whose walls are the ones {first:08X} fired with: not held again (one gate)"));
                    self.first.remove(&volume);
                    return (vec![volume], lines);
                }
            }
            known = Some(w);
        }
        if key.is_none() && !self.holds.is_empty() {
            let w = known.take().unwrap_or_else(|| (walls.take().unwrap())());
            key = if w.is_empty() { None } else { self.holds.iter().find(|(_, h)| same_walls(&h.walls, &w)).map(|(&k, _)| k) };
            known = Some(w);
        }
        if let Some(key) = key {
            let h = self.holds.get_mut(&key).unwrap();
            if key != volume && h.boxes.insert(volume) {
                lines.push(format!("#{who} enters {volume:08X}, another box of the held gate {key:08X} (the same walls): one hold"));
            }
            // (a member already standing in the box that joins is in the gate too)
            for p in std::iter::once(who).chain(inside.iter().copied().filter(|p| key != volume && party.contains(p))) {
                h.entered.insert(p);
                h.stuck.remove(&p);
            }
            let mut waiting: Vec<u32> = party.iter().copied().filter(|p| !h.entered.contains(p) && !h.moved.contains(p)).collect();
            // (bench leg00, SK_PARTY_GATE_THROUGH) a story hold that counts who is in it now: everyone not in it has been in it since
            // the hold began and (r1044) is on its far side now, so this entry is the last of the party's
            let ahead = self.ahead(key, self.holds.get(&key));
            if !waiting.is_empty() && waiting.iter().all(|w| ahead.contains(w)) {
                let h = self.holds.remove(&key).unwrap();
                lines.push(format!(
                    "#{who} arrives in the held box {key:08X}: {} went through it before, the whole party has entered, it fires once ({:.1} s held; SK_PARTY_GATE_THROUGH=0: waits for all in it at once, then its bound)",
                    names(waiting),
                    now - h.since
                ));
                self.finish(key, &h, Some(who), &ahead, now);
                return (std::iter::once(key).chain(h.boxes.iter().copied()).collect(), lines);
            }
            waiting.retain(|w| !ahead.contains(w));
            if !waiting.is_empty() {
                let h = &self.holds[&key];
                lines.push(format!("#{who} arrives in the held box {key:08X} ({:.1} s after the first entry): still waiting for {}", now - h.since, names(waiting)));
                self.save(now);
                return (Vec::new(), lines);
            }
            let h = self.holds.remove(&key).unwrap();
            lines.push(format!("#{who} arrives in the held box {key:08X}: the whole party has entered, it fires once ({:.1} s held)", now - h.since));
            self.finish(key, &h, Some(who), &ahead, now);
            return (std::iter::once(key).chain(h.boxes.iter().copied()).collect(), lines);
        }
        let waiting: Vec<u32> = party.iter().copied().filter(|p| *p != who && !inside.contains(p)).collect();
        if waiting.is_empty() {
            self.first.remove(&volume);
            self.walked.remove(&volume);
            return (vec![volume], lines); // (a party of one, or everyone is in it already)
        }
        let walls = known.unwrap_or_else(|| (walls.take().unwrap())());
        if walls.is_empty() {
            self.first.remove(&volume);
            return (vec![volume], lines); // (an ordinary box: nothing to lock a mate behind)
        }
        // (r1140, SK_GATE_STORY_FIRST) not its turn: nobody is awaited at it or carried into it
        if self.early_box(volume, &walls) {
            let been = self.early.entry(volume).or_default();
            let new = been.is_empty();
            been.extend(party.iter().copied().filter(|p| *p == who || inside.contains(p)));
            if party.iter().all(|p| been.contains(p)) {
                lines.push(format!("#{who} enters {volume:08X} before its turn: the whole party has entered it, it fires once (SK_GATE_STORY_FIRST)"));
                self.done.insert(volume, Some(sorted(walls)));
                self.first.remove(&volume);
                self.fired += 1;
                self.fired_unheld(volume, party, Some(who));
                self.save(now);
                return (vec![volume], lines);
            }
            if new {
                lines.push(format!("#{who} enters {volume:08X} before its turn (a playing scene of its quest sets its stage itself, later): not held, nobody is awaited or moved (SK_GATE_STORY_FIRST=0: held)"));
            }
            return (Vec::new(), lines);
        }
        // (round 505, diag 1208f A2: the host was awaited at 000D9629 while Bjorn and Freya, who had entered it, were awaited at the
        // host's 000C7902 21 m away; each screen pointed the other way and the bound pulled the host back) ONE HOLD PER PARTY AT A
        // TIME: a box of another gate (other walls) entered while a hold is open does not open a rival hold that awaits the members the
        // open one has gathered; it waits behind it (nothing fires, nobody is told of it) and is looked at again when that one ends.
        if let Some((&open, _)) = self.holds.iter().next() {
            self.first.entry(volume).or_insert(now);
            if self.through {
                self.passed.entry(volume).or_default().extend(party.iter().copied().filter(|p| *p == who || inside.contains(p)));
            }
            if self.pending.insert(volume, walls).is_none() {
                lines.push(format!("#{who} enters {volume:08X} (other walls) while {open:08X} is held: it waits behind that hold (one hold per party at a time)"));
            }
            return (Vec::new(), lines);
        }
        let entered: BTreeSet<u32> = party.iter().copied().filter(|p| *p == who || inside.contains(p)).collect();
        // (bench leg00-rerun, SK_PARTY_GATE_THROUGH) the box waited behind another hold that has ended, and this entry opens its own
        // hold before `refresh` has looked at it: who ran through it while it waited has been through it, as in a hold `refresh` opens
        // (`passed` is filled only with the switch on). Helgen's 0010D967 by the keep, sim-1223-235934-m1/077f229c-1: #2 crossed it
        // while 000D9629 was held, that hold was let go 57 ms before #3's entry, #2 was awaited again and at the bound the server
        // moved all three out of the keep back into it.
        let mut through = BTreeSet::new();
        if let Some(passed) = self.passed.remove(&volume) {
            if walls.iter().all(|w| w & 0x8000_0000 != 0) {
                self.pending.remove(&volume); // (its own hold opens now: it waits behind nothing)
                through = passed.into_iter().filter(|p| party.contains(p) && !entered.contains(p)).collect();
            }
        }
        // (r1044) ... and is on its far side now
        let mut ahead: BTreeSet<u32> = through.iter().copied().filter(|p| self.in_box && self.far.contains(&(volume, *p))).collect();
        // (r1125) a box that shuts nothing, everyone else near it: it fires at this entry, as the engine's
        if walls.iter().all(|w| w & 0x8000_0000 != 0) {
            ahead.extend(self.excused_from(volume, None));
        }
        if waiting.iter().all(|w| ahead.contains(w)) && waiting.iter().any(|w| !through.contains(w)) {
            lines.push(format!("#{who} enters {volume:08X}, which shuts nothing behind the party: {} near it, it fires at this entry (SK_GATE_NOTHING_SHUTS=0: held for the whole party)", names(waiting.iter().copied())));
            let h = Hold { since: now, entered, walls, moved: BTreeSet::new(), stuck: BTreeSet::new(), tried: None, boxes: BTreeSet::new(), owed: Vec::new(), through, counted: BTreeSet::new() };
            self.finish(volume, &h, Some(who), &ahead, now);
            return (vec![volume], lines);
        }
        if self.through && !ahead.is_empty() && waiting.iter().all(|w| ahead.contains(w)) {
            lines.push(format!(
                "#{who} enters {volume:08X}: {} went through it while it waited behind another hold, the whole party has entered, it fires once (SK_PARTY_GATE_THROUGH=0: held, then its bound)",
                names(waiting.iter().copied())
            ));
            let h = Hold { since: now, entered, walls, moved: BTreeSet::new(), stuck: BTreeSet::new(), tried: None, boxes: BTreeSet::new(), owed: Vec::new(), through, counted: BTreeSet::new() };
            self.finish(volume, &h, Some(who), &ahead, now);
            return (vec![volume], lines);
        }
        let waiting: Vec<u32> = waiting.into_iter().filter(|w| !ahead.contains(w)).collect();
        self.held += 1;
        lines.push(format!(
            "#{who} is the first into {volume:08X}, whose script would switch on {} ({}): HELD, no stage and no enable, until {} enter{} or {:.0} s pass (PARTY_GATE_S; SK_PARTY_GATE=0: fires at once)",
            // (r518) a stage box's key is its stage keys (top bit set): "advance the main quest"
            if walls.iter().all(|w| w & 0x8000_0000 != 0) { format!("{} main-quest stage(s)", walls.len()) } else { format!("{} wall(s)", walls.len()) },
            walls.iter().take(4).map(|w| format!("{w:08X}")).collect::<Vec<_>>().join(" "),
            names(waiting.iter().copied()),
            if waiting.len() == 1 { "s" } else { "" },
            seconds()
        ));
        let since = *self.first.entry(volume).or_insert(now);
        self.holds.insert(volume, Hold { since, entered, walls, moved: BTreeSet::new(), stuck: BTreeSet::new(), tried: None, boxes: BTreeSet::new(), owed: Vec::new(), through, counted: BTreeSet::new() });
        self.save(now);
        (Vec::new(), lines)
    }

    /// The holds that are due at `now` for this `party` (living, connected), in ascending box order: everyone left has entered or
    /// was moved (a straggler disconnected or went down: no longer waited for), or nobody who entered is left (let go unfired).
    /// (round 472) At the bound, and every RESEND_S after while someone could not be moved, `mover(box, straggler, anchors, first)`
    /// is asked to move each straggler (anchors: the members in the box, then those moved; `first`: the bound's first try) and says
    /// whether the move was SENT, with its log lines. The box fires only when every straggler is in or was moved: one who cannot be
    /// moved keeps the hold (no firing, told as `stuck`), until they walk in, leave the party, disconnect or go down.
    pub fn tick(&mut self, party: &[u32], now: f64, bound_s: f64, mut mover: impl FnMut(u32, u32, &[u32], bool) -> (bool, Vec<String>)) -> (Vec<Due>, Vec<String>) {
        self.rebase(now);
        let (mut dues, mut lines) = (Vec::new(), Vec::new());
        let mut changed = false;
        let in_box = self.in_box;
        // (round 505) a box that waited behind a hold and passes now (`refresh`): its script runs
        for (volume, anchor) in std::mem::take(&mut self.ready) {
            self.first.remove(&volume);
            dues.push(Due { volume, fire: true, bound: false, anchor, stragglers: Vec::new(), also: Vec::new() });
        }
        for volume in self.holds.keys().copied().collect::<Vec<_>>() {
            let ahead = self.ahead(volume, self.holds.get(&volume));
            let past = self.past(volume, self.holds.get(&volume));
            let owes_stage = self.wall_stage && self.walked.contains_key(&volume);
            let h = self.holds.get_mut(&volume).unwrap();
            let mut anchors: Vec<u32> = h.entered.iter().copied().filter(|e| party.contains(e)).collect();
            anchors.extend(h.moved.iter().copied().filter(|e| party.contains(e) && !h.entered.contains(e)));
            let waiting: Vec<u32> = party.iter().copied().filter(|p| !h.entered.contains(p) && !h.moved.contains(p)).collect();
            h.stuck.retain(|s| waiting.contains(s));
            // (r696, `in_box`) a story hold whose entrants all stepped out (`refresh` counts who is in it now) still owes its stage: it
            // is kept while the party is connected, and its bound moves everyone into the box (no anchor: `spot`'s in-box placement)
            let empty_story = in_box && anchors.is_empty() && h.owes_story() && !party.is_empty();
            // (r1044) a wall box that owes a stage, everyone in it or through it on its far side: it fires below, not let go
            let empty_walked = owes_stage && anchors.is_empty() && !party.is_empty() && party.iter().all(|p| ahead.contains(p));
            let Some(&anchor) = anchors.first().or(if empty_story || empty_walked { Some(&0) } else { None }) else {
                // (r536, diag-tower-405 A: "nobody who entered it is still in the party" was logged for #1 and #2, who had only
                // walked out of the box) say which: everyone stepped out of it (`refresh` forgot them), or they left the party
                let why = if h.entered.is_empty() { "everyone who entered it stepped out of it (a hold that owes no stage counts who is in it now)" } else { "nobody who entered it is still in the living, connected party (left, disconnected or down)" };
                let owed = if h.owed.is_empty() { String::new() } else { format!("; its owed pick(s) {} run now (a party's choice is never lost)", h.owed.iter().map(|(q, s)| format!("{q:08X} {s}")).collect::<Vec<_>>().join(", ")) };
                lines.push(format!("the held box {volume:08X} is let go unfired: {why}{owed}"));
                dues.push(Due { volume, fire: false, bound: false, anchor: 0, stragglers: Vec::new(), also: Vec::new() });
                let h = self.holds.remove(&volume).unwrap();
                self.paid.extend(h.owed.iter().copied());
                let end = match self.told.get(&volume).filter(|t| self.end_names && t.since == h.since) {
                    // (r761, SK_PARTY_GATE_END_NAMES) every member it last told, with that part: the end names everyone (round 472)
                    Some(t) => End {
                        entered: t.entered.clone(),
                        awaited: t.awaited.iter().copied().filter(|a| !t.stuck.contains(a)).collect(),
                        stuck: t.stuck.clone(),
                        ..Default::default()
                    },
                    None => End { entered: h.entered.iter().copied().collect(), ..Default::default() },
                };
                self.ended.insert(volume, end);
                changed = true;
                continue;
            };
            if waiting.is_empty() {
                lines.push(format!("the held box {volume:08X} fires once: nobody is waited for any more (a member left or is down; {:.1} s held)", now - h.since));
                dues.push(Due { volume, fire: true, bound: false, anchor, stragglers: Vec::new(), also: h.boxes.iter().copied().collect() });
                let h = self.holds.remove(&volume).unwrap();
                self.finish(volume, &h, None, &ahead, now);
                continue;
            }
            // (bench leg00, SK_PARTY_GATE_THROUGH) a story hold whose every awaited member has been through its box (one after the
            // other, or while it waited behind another hold) and (r1044) is on its far side now: the whole party has entered, nobody is
            // brought back to it. A wall box that owes a stage the same.
            if waiting.iter().all(|w| ahead.contains(w)) {
                lines.push(format!(
                    "the held box {volume:08X} fires once: {} went through it before, the whole party has entered ({:.1} s held; SK_PARTY_GATE_THROUGH=0: its bound brings them back into it)",
                    names(waiting.iter().copied()),
                    now - h.since
                ));
                dues.push(Due { volume, fire: true, bound: false, anchor, stragglers: Vec::new(), also: h.boxes.iter().copied().collect() });
                let h = self.holds.remove(&volume).unwrap();
                self.finish(volume, &h, None, &ahead, now);
                continue;
            }
            // (r1044) who is through it and past it is not a straggler: the bound does not bring her back into the box her mates never
            // came to, it brings them to her (`mover` gets her as the anchor when nobody is in the box; main.rs checks the spot's side)
            let waiting: Vec<u32> = waiting.into_iter().filter(|w| !ahead.contains(w)).collect();
            if anchors.is_empty() {
                // (r1125: a member only counted may stand anywhere: no anchor, the straggler goes into the box)
                anchors.extend(past.iter().copied().filter(|a| party.contains(a)));
            }
            if now - h.since < bound_s || h.tried.is_some_and(|t| now - t < RESEND_S) {
                continue;
            }
            let first = h.tried.is_none();
            h.tried = Some(now);
            if first && anchors.is_empty() {
                lines.push(format!("the held box {volume:08X} reached its bound ({bound_s:.0} s, PARTY_GATE_S) with nobody in it: moving {} into the box (SK_PARTY_GATE_IN_BOX)", names(waiting.iter().copied())));
            } else if first {
                lines.push(format!("the held box {volume:08X} reached its bound ({bound_s:.0} s, PARTY_GATE_S): moving {} beside {}", names(waiting.iter().copied()), names(anchors.iter().copied())));
            }
            let mut moved_now = Vec::new();
            for &w in &waiting {
                let (sent, l) = mover(volume, w, &anchors, first);
                lines.extend(l);
                if sent {
                    moved_now.push(w);
                }
            }
            // (12-14, Codex) In 01e6d426 the keep's first gate moved two players out
            // of another queued box. Its stale occupants then opened a second story
            // hold just before both poses arrived, advancing 270 before 255.
            if !moved_now.is_empty() && !self.pending.is_empty()
                && std::env::var("SK_PARTY_GATE_MOVE_RECHECK").map_or(true, |v| v != "0")
            {
                for &p in &moved_now {
                    self.moving_until.insert(p, now + 2.0);
                }
            }
            h.moved.extend(moved_now.iter().copied());
            h.stuck = waiting.iter().copied().filter(|w| !moved_now.contains(w)).collect();
            changed = true;
            if h.stuck.is_empty() {
                lines.push(format!("the held box {volume:08X} fires once: {} moved {}", names(moved_now.iter().copied()), if anchors.is_empty() { "into the box" } else { "beside the party" }));
                dues.push(Due { volume, fire: true, bound: true, anchor, stragglers: moved_now, also: h.boxes.iter().copied().collect() });
                let h = self.holds.remove(&volume).unwrap();
                self.bounds += first as u64;
                self.finish(volume, &h, None, &ahead, now);
                continue;
            }
            let stuck = h.stuck.iter().map(|s| format!("#{s}")).collect::<Vec<_>>().join(",");
            lines.push(format!(
                "the held box {volume:08X} is kept: {stuck} could not be moved (no validated spot beside the party or in the box): it does not fire; the move is retried every {RESEND_S:.0} s and it fires when they walk in, leave the party, disconnect or go down"
            ));
            self.bounds += first as u64;
            self.kept += 1;
            if !moved_now.is_empty() {
                dues.push(Due { volume, fire: false, bound: true, anchor, stragglers: moved_now, also: Vec::new() });
            }
        }
        if changed {
            self.save(now);
        }
        (dues, lines)
    }

    /// (round 505, diag 1208f A2: 000D9629's bound fired it "1 inside" counting #1 and #2, who had walked out, as in) Call before `tick`
    /// with `inside_now(box)`, the players in that box now. A hold counts as in the members standing in any of its boxes NOW (and the
    /// ones its bound moved), not everyone who once entered: one who walked out is awaited again (nobody left in it: let go unfired).
    /// With no hold open, the boxes that waited behind one (`enter_gate`) are looked at in ascending order: nobody in it now, it is
    /// dropped (an entry asks again); its walls already fired (by any box), or the whole party in it, it fires at the next `tick`;
    /// else it opens its hold with the members in it (one hold at a time). The lines are the log's.
    pub fn refresh(&mut self, party: &[u32], now: f64, inside_now: impl Fn(u32) -> Vec<u32>) -> Vec<String> {
        self.refresh_keyed(party, now, inside_now, |_| None)
    }

    /// (r1125, SK_GATE_ENTERED_COUNTS) Call after `refresh` and before `tick`, with `disabled(box)`: the server's story has the box switched
    /// off now. A story hold (`in_box`) all of whose boxes are off counts every member who entered it during the hold, in it or not,
    /// until it ends: `tick` fires it if that is the whole party, a later entry (the box on again) if it is the last one's.
    pub fn count_entered(&mut self, party: &[u32], disabled: impl Fn(u32) -> bool) -> Vec<String> {
        let mut lines = Vec::new();
        if !self.entered_counts || !self.in_box {
            return lines;
        }
        for (&volume, h) in self.holds.iter_mut().filter(|(_, h)| h.owes_story()) {
            if !std::iter::once(volume).chain(h.boxes.iter().copied()).all(&disabled) {
                continue;
            }
            let new: Vec<u32> = h.entered.union(&h.through).copied().filter(|p| party.contains(p) && !h.counted.contains(p)).collect();
            if !new.is_empty() {
                h.counted.extend(new.iter().copied());
                lines.push(format!("the held box {volume:08X} is disabled by the server's story: {} entered it during this hold and count(s) as in until it ends (SK_GATE_ENTERED_COUNTS, r1125)", names(new)));
            }
        }
        lines
    }

    /// (r884) `refresh` with `key_now(box)`: the box's gate key as its scripts would act NOW (main.rs: `Story::party_gate_key`; None:
    /// the key kept from its entry). With `pending_owed` on, a box that waited behind a hold, has nobody in it now and still owes the
    /// story (its key now is main-quest stages only, `Hold::owes_story`) is not dropped: it opens its story hold with nobody in it, as a
    /// story hold whose entrants stepped out is kept (r696, `in_box`), and its bound brings the party into it. The engine ran that box's
    /// script at the member's entry; dropping it lost the stage for good once the party had walked on (sim-1220-132716-m1/d03970e8-1:
    /// 000D8C81, MQ101DragonAttack 160, waited behind 001095D8's hold for ~2 min and was dropped; the section stalled at 160).
    pub fn refresh_keyed(&mut self, party: &[u32], now: f64, inside_now: impl Fn(u32) -> Vec<u32>, mut key_now: impl FnMut(u32) -> Option<Vec<u32>>) -> Vec<String> {
        self.rebase(now);
        let mut lines = Vec::new();
        let mut changed = false;
        if self.story_first {
            lines.extend(self.refresh_early(&mut key_now));
            changed = !lines.is_empty();
        }
        let in_box = self.in_box;
        let (through, far) = (self.through, &self.far);
        for (&volume, h) in self.holds.iter_mut() {
            let present: BTreeSet<u32> = std::iter::once(volume).chain(h.boxes.iter().copied()).flat_map(&inside_now).filter(|p| party.contains(p)).collect();
            let left: Vec<u32> = h.entered.iter().copied().filter(|e| party.contains(e) && !present.contains(e)).collect();
            if h.owes_story() && !in_box {
                // (r536, diag-tower-405 A) a hold that still owes a stage keeps its entrants when they step out (they walked on, past
                // the door): it is not dropped for that, and the bound brings the stragglers beside them
                for p in present {
                    changed |= h.entered.insert(p);
                    h.stuck.remove(&p);
                }
                continue;
            }
            for e in &left {
                h.entered.remove(e);
            }
            if h.owes_story() {
                // (bench leg00, `through_on`) they were in it and walked on: remembered for the entry that completes the hold
                h.through.extend(left.iter().copied());
            }
            // (r1044) who is on its far side now walked on through it: not awaited (`ahead`)
            let (on, left): (Vec<u32>, Vec<u32>) =
                left.into_iter().partition(|p| through && h.owes_story() && std::iter::once(volume).chain(h.boxes.iter().copied()).all(|b| far.contains(&(b, *p))));
            if !on.is_empty() {
                lines.push(format!("{} went on through the held box {volume:08X}, on its far side now: not awaited, waits for the party (SK_PARTY_GATE_THROUGH)", names(on)));
                changed = true;
            }
            if !left.is_empty() && h.owes_story() {
                // (r696, `in_box`) a story hold counts who is in it now too: one who stepped out (back over the bridge, leg 00) is
                // awaited again; the hold is kept (`tick`: never let go for being empty while the party is connected)
                lines.push(format!("{} stepped out of the held box {volume:08X}: awaited again (SK_PARTY_GATE_IN_BOX: a story hold counts who is in it now; it is kept, and its bound brings the party into the box)", names(left)));
                changed = true;
            } else if !left.is_empty() {
                lines.push(format!("{} left the held box {volume:08X}: not counted in it any more (who is in it now)", names(left)));
                changed = true;
            }
            for p in present {
                changed |= h.entered.insert(p);
                h.stuck.remove(&p);
            }
        }
        self.moving_until.retain(|p, until| *until > now && party.contains(p));
        while self.holds.is_empty() {
            let Some(&volume) = self.pending.keys().next() else { break };
            let present: Vec<u32> = inside_now(volume).into_iter().filter(|p| party.contains(p)).collect();
            // As soon as the old occupants leave, use the normal queue rule.
            // If a move leaves them in the same box or no new pose arrives,
            // recheck after at most two seconds, keeping the original deadline.
            if present.iter().any(|p| self.moving_until.contains_key(p)) {
                break;
            }
            let walls = self.pending.remove(&volume).unwrap();
            // (bench leg00, SK_PARTY_GATE_THROUGH) who ran through it while it waited: through it, once its own hold is open
            let mut passed = self.passed.remove(&volume).unwrap_or_default();
            passed.retain(|p| party.contains(p) && !present.contains(p));
            changed = true;
            // (r1140) a scene that leads to its stage began while it waited: not its turn
            if self.early_box(volume, &walls) {
                lines.push(format!("{volume:08X} waited behind a hold and it is not its turn (a playing scene of its quest leads to its stage): not held (SK_GATE_STORY_FIRST=0: held)"));
                self.first.remove(&volume);
                self.early.entry(volume).or_default().extend(passed.into_iter().chain(present));
                continue;
            }
            // (bench leg00, SK_PARTY_GATE_WALL_STAGE) a wall box that also owes a stage, and the whole party entered it while it
            // waited (or before): it fires now, whoever is in it
            if self.all_walked(volume, party, &present) {
                lines.push(format!("{volume:08X} waited behind a hold and also sets a main-quest stage: the whole party has entered it, it fires once (SK_PARTY_GATE_WALL_STAGE=0: dropped or held as a wall box)"));
                self.walked.remove(&volume);
                self.ready.push((volume, present.first().copied().unwrap_or(0)));
                continue;
            }
            let Some(&anchor) = present.first() else {
                // (r884, SK_PARTY_GATE_PENDING_OWED) a story box nobody is in now still owes its stage: held empty, not dropped
                let owed = if self.pending_owed && in_box && !party.is_empty() { key_now(volume).unwrap_or_else(|| walls.clone()) } else { Vec::new() };
                let story = Hold { since: 0.0, entered: BTreeSet::new(), walls: owed, moved: BTreeSet::new(), stuck: BTreeSet::new(), tried: None, boxes: BTreeSet::new(), owed: Vec::new(), through: BTreeSet::new(), counted: BTreeSet::new() };
                // (r1140) nobody who entered it is in it or past it, and not everybody has entered it: nothing is owed
                if self.story_first && story.owes_story() && !party.iter().all(|p| passed.contains(p)) && !passed.iter().any(|p| self.far.contains(&(volume, *p))) {
                    self.first.remove(&volume);
                    lines.push(format!("{volume:08X} waited behind a hold, nobody is in it and {} who entered it is not past it: it owes nothing, its next entry asks again (SK_GATE_STORY_FIRST=0: held with nobody in it)", names(passed)));
                    continue;
                }
                if story.owes_story() {
                    self.held += 1;
                    lines.push(format!("{volume:08X} waited behind a hold and nobody is in it now, but it still owes the story: HELD with nobody in it, its bound brings the party into it (SK_PARTY_GATE_PENDING_OWED, r884)"));
                    let since = *self.first.entry(volume).or_insert(now);
                    self.holds.insert(volume, Hold { since, through: passed, ..story });
                    continue;
                }
                lines.push(format!("{volume:08X} waited behind a hold and nobody is in it now: dropped (its next entry asks again)"));
                continue;
            };
            let ws = sorted(walls.clone());
            let fired = self.done.iter().find(|(_, f)| f.as_deref() == Some(&ws[..])).map(|(&b, _)| b);
            if fired.is_some() || party.iter().all(|p| present.contains(p)) {
                lines.push(format!("{volume:08X} waited behind a hold and passes now ({})", fired.map_or("the whole party is in it".to_string(), |b| format!("its walls fired with {b:08X}"))));
                self.ready.push((volume, anchor));
                continue;
            }
            self.held += 1;
            lines.push(format!("{volume:08X} waited behind a hold: now HELD with {} in it", names(present.iter().copied())));
            let since = *self.first.entry(volume).or_insert(now);
            let through = if walls.iter().all(|w| w & 0x8000_0000 != 0) { passed } else { BTreeSet::new() };
            self.holds.insert(volume, Hold { since, entered: present.into_iter().collect(), walls, moved: BTreeSet::new(), stuck: BTreeSet::new(), tried: None, boxes: BTreeSet::new(), owed: Vec::new(), through, counted: BTreeSet::new() });
        }
        // (r1044) a wall box that owes a stage with no hold open on it: the last entry found a member not past it yet (behind it, or a step
        // out of it); once the whole party is through it and past it, it fires
        if self.holds.is_empty() {
            for volume in self.walked.keys().copied().filter(|v| !self.pending.contains_key(v)).collect::<Vec<_>>() {
                let present = inside_now(volume);
                if self.all_walked(volume, party, &present) {
                    let walls = key_now(volume).map(sorted);
                    if self.done.contains_key(&volume) || walls.as_ref().is_some_and(|w| w.is_empty()) {
                        self.walked.remove(&volume); // (fired already, or its firing would do nothing any more)
                        continue;
                    }
                    lines.push(format!("{volume:08X} also sets a main-quest stage and the whole party is through it now, it fires once (SK_PARTY_GATE_WALL_STAGE=0: let go unfired, as a wall box)"));
                    self.walked.remove(&volume);
                    self.done.insert(volume, walls);
                    self.fired += 1;
                    self.fired_unheld(volume, party, None);
                    self.ready.push((volume, present.first().copied().unwrap_or(0)));
                    changed = true;
                }
            }
        }
        if changed {
            self.save(now);
        }
        lines
    }
}

/// (round 445) How often a live hold is told again with nothing changed (seconds): the notice is a stream, the latest wins, so a
/// lost line, a late joiner and a game that reconnects all have it within this; a game that hears nothing for `STALE_S` clears it.
pub const RESEND_S: f64 = 5.0;

#[derive(Clone, Debug, PartialEq)]
struct Told {
    since: f64,
    entered: Vec<u32>,
    awaited: Vec<u32>,
    stuck: Vec<u32>,
    at: f64,
}

/// (round 445) A box's place for the notice: its space, its centre and how far it reaches from it (storytrig.rs `Triggers::place`).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Place {
    pub space: u32,
    pub centre: [f32; 3],
    pub reach: f32,
    /// (r487) the box's own shape (storytrig.rs `Vol.vol`, what its inside test uses): told as coop `gatebox`; None: unknown
    pub shape: Option<Shape>,
}

/// (r487) A trigger box's shape for the games: half extents in its own frame, the placed reference's rotation (radians, sk-sim
/// zones.rs `matrix`), or a sphere of radius `half[0]`.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Shape {
    pub half: [f32; 3],
    pub rot: [f32; 3],
    pub sphere: bool,
}

/// (r487) The games' inside test (client/src/GateGuide.h `InShape`, tools/linux/gate_guide.py `in_shape`): a point of the body's
/// axis (the feet, every `BODY_STEP` up, and `BODY_TOP`) lies in the box grown sideways by `GROW` (in the box's frame, local =
/// M^T (p - c); each local axis grown by `GROW` times its horizontal share, a horizontal disc's extent), or for a sphere within its
/// radius plus 3.5 of the hull's core at that height (its ring, `SPHERE_GROW` = 18 + 3.5 sideways). The human controller's hull (zones.rs `Controller::human`): a point 7 units over the
/// feet, rings of radius 18 from 45 to 126, a point at 135, and the convex radii's 7 around it: hence 0..142 and 18 + 7. The
/// server's own test (zones.rs `overlaps`) is the truth; this one agrees with it except within 12 units of the shell
/// (`r487_the_games_inside_test_matches_the_servers`).
pub const BODY_TOP: f32 = 142.0;
pub const BODY_STEP: f32 = 10.0;
pub const GROW: f32 = 25.0;
pub const SPHERE_GROW: f32 = 21.5;

/// (r487) The hull's sideways reach at `k` over the feet, its convex margins included: a turned box tests the hull itself (tapered to
/// a point at 7 and at 135; rings of 18 from 45 to 126), an unturned one its bounding box (`GROW` the whole height; zones.rs
/// `overlaps`). The games' `Reach` / `reach` are the same.
pub fn reach(k: f32, turned: bool) -> f32 {
    const SKIN: f32 = GROW - 18.0;
    if !turned {
        return GROW;
    }
    let r = if k < 7.0 {
        0.0
    } else if k < 45.0 {
        18.0 * (k - 7.0) / 38.0
    } else if k <= 126.0 {
        18.0
    } else if k < 135.0 {
        18.0 * (135.0 - k) / 9.0
    } else {
        0.0
    };
    r + SKIN
}

impl Shape {
    /// The box's frame's axes in world coordinates (`zones::rotate` of each unit axis): column i = the box's axis i.
    fn axes(&self) -> [[f32; 3]; 3] {
        let r = sk_sim::Vec3::new(self.rot[0], self.rot[1], self.rot[2]);
        let col = |v: sk_sim::Vec3| {
            let w = sk_sim::zones::rotate(r, v);
            [w.x, w.y, w.z]
        };
        [col(sk_sim::Vec3::new(1.0, 0.0, 0.0)), col(sk_sim::Vec3::new(0.0, 1.0, 0.0)), col(sk_sim::Vec3::new(0.0, 0.0, 1.0))]
    }

    /// The lowest world z of the box (a sphere: its bottom): the floor a player stands on to be in it.
    pub fn floor(&self, centre: [f32; 3]) -> f32 {
        if self.sphere {
            return centre[2] - self.half[0];
        }
        let a = self.axes();
        centre[2] - (0..3).map(|i| a[i][2].abs() * self.half[i]).sum::<f32>()
    }

    /// The games' inside test (see `GROW`).
    pub fn holds(&self, centre: [f32; 3], feet: [f32; 3]) -> bool {
        let a = self.axes();
        let share: Vec<f32> = (0..3).map(|i| (1.0 - a[i][2] * a[i][2]).max(0.0).sqrt()).collect();
        let turned = self.rot != [0.0; 3];
        let steps = (BODY_TOP / BODY_STEP) as i32;
        (0..=steps + 1).any(|j| {
            let k = (j as f32 * BODY_STEP).min(BODY_TOP);
            let d = [feet[0] - centre[0], feet[1] - centre[1], feet[2] + k - centre[2]];
            if self.sphere {
                // (the hull's core between 7 and 135: its disc at this height within the radius plus the convex radius)
                let kc = k.clamp(7.0, 135.0);
                let h = ((d[0] * d[0] + d[1] * d[1]).sqrt() - (reach(kc, true) - (GROW - 18.0))).max(0.0);
                let dz = feet[2] + kc - centre[2];
                (h * h + dz * dz).sqrt() <= self.half[0] + SPHERE_GROW - 18.0
            } else {
                // (the excess past each face, within its axis's grow, and within GROW together: the body's round footprint at the
                // box's vertical edges, not a square one)
                let g = reach(k, turned);
                let e: Vec<f32> = (0..3).map(|i| ((a[i][0] * d[0] + a[i][1] * d[1] + a[i][2] * d[2]).abs() - self.half[i]).max(0.0)).collect();
                (0..3).all(|i| e[i] <= g * share[i]) && (!turned || e.iter().map(|x| x * x).sum::<f32>() <= g * g)
            }
        })
    }
}

/// (round 445, the owner's 7 Dec decision: "make it obvious what's expected of the players, where they need to be, and that they
/// should be going there") The party gate's notice: coop message `gate`, to every member, the same line. Its kind is a **stream**
/// (docs/design/delivery.md): the hold's whole state in each line, the latest wins; sent when a hold begins, when someone arrives, every
/// `RESEND_S` while it lasts, and once when it ends (with the stragglers the bound moved). Payload:
/// `<phase> <box hex> <space hex> <x> <y> <z> <reach> <seconds left> <entered> <awaited> <moved>`; phase `begin` | `change` | `still`
/// | `end`; the lists are ids joined by ',' or '-'.
#[derive(Clone, Debug, PartialEq)]
pub struct Notice {
    pub phase: &'static str,
    pub volume: u32,
    pub place: Place,
    pub left_s: f64,
    pub entered: Vec<u32>,
    pub awaited: Vec<u32>,
    pub moved: Vec<u32>,
    /// (round 472) every member of the hold with their part (`roles_payload`, coop `gaterole`): `in` (in the box, or r1044 through it and
    /// on its far side: they have done their part and wait for the awaited), `last` (the
    /// arrival that completed the party, at the end), `moved` (moved by the bound), `awaited`, `stuck` (awaited; the bound could not
    /// move them: the hold is kept until they walk in)
    pub roles: Vec<(u32, &'static str)>,
}

fn list(ids: &[u32]) -> String {
    if ids.is_empty() {
        "-".into()
    } else {
        ids.iter().map(|i| i.to_string()).collect::<Vec<_>>().join(",")
    }
}

impl Notice {
    pub fn payload(&self) -> String {
        let (p, c) = (&self.place, self.place.centre);
        format!(
            "{} {:08X} {:08X} {:.0} {:.0} {:.0} {:.0} {:.1} {} {} {}",
            self.phase, self.volume, p.space, c[0], c[1], c[2], p.reach, self.left_s, list(&self.entered), list(&self.awaited), list(&self.moved)
        )
    }

    /// (round 472) Coop `gaterole`, sent with every `gate` line (a stream, the same kind): `<phase> <box hex> <id:role,...>` (`roles`).
    /// Its own message so the `gate` line keeps its 11 words (client/src/GateGuide.h `Parse` refuses any other count).
    pub fn roles_payload(&self) -> String {
        let r = if self.roles.is_empty() { "-".to_string() } else { self.roles.iter().map(|(i, r)| format!("{i}:{r}")).collect::<Vec<_>>().join(",") };
        format!("{} {:08X} {r}", self.phase, self.volume)
    }

    /// (r487) Coop `gatebox`, sent between `gate` and `gaterole` when the box's shape is known: `<phase> <box hex> <box|sphere> <cx>
    /// <cy> <cz> <hx> <hy> <hz> <rx> <ry> <rz> <floor z>` (rotation radians; a sphere's radius is hx). Its own message: an older game
    /// refuses a `gate` / `gaterole` of another word count and ignores a name it does not know; a newer one reads 13 words or more.
    pub fn box_payload(&self) -> Option<String> {
        let s = self.place.shape?;
        let c = self.place.centre;
        Some(format!(
            "{} {:08X} {} {:.1} {:.1} {:.1} {:.1} {:.1} {:.1} {:.4} {:.4} {:.4} {:.1}",
            self.phase,
            self.volume,
            if s.sphere { "sphere" } else { "box" },
            c[0],
            c[1],
            c[2],
            s.half[0],
            s.half[1],
            s.half[2],
            s.rot[0],
            s.rot[1],
            s.rot[2],
            s.floor(c)
        ))
    }
}

impl Gates {
    /// (round 445) What the party is told now (call after `enter` and `tick`): a notice for each hold that began, changed or is due its
    /// resend, and an `end` for each that ended. `party`: the living, connected members; `bound_s`: `PARTY_GATE_S`; `place`: a box's
    /// place (a box with none is told at the origin of space 0: the countdown and the names still stand).
    pub fn notices(&mut self, party: &[u32], now: f64, bound_s: f64, place: impl Fn(u32) -> Option<Place>) -> Vec<Notice> {
        self.rebase(now);
        let place = |v: u32| place(v).unwrap_or(Place { space: 0, centre: [0.0; 3], reach: 0.0, shape: None });
        let mut out = Vec::new();
        let mut ends: Vec<(u32, End)> = Vec::new();
        for (volume, e) in std::mem::take(&mut self.ended) {
            if self.steady && !e.fired && self.told.contains_key(&volume) {
                // (r761, SK_PARTY_GATE_STEADY) a let-go's end waits STEADY_S: the walk through a thin box re-holds it within that
                self.letgo.insert(volume, (e, now + STEADY_S));
                continue;
            }
            ends.push((volume, e));
        }
        for volume in self.letgo.keys().copied().collect::<Vec<_>>() {
            if self.holds.contains_key(&volume) {
                self.letgo.remove(&volume); // (held again within STEADY_S: the same hold goes on, no end and begin between)
            } else if now >= self.letgo[&volume].1 {
                ends.push((volume, self.letgo.remove(&volume).unwrap().0));
            }
        }
        for (volume, e) in ends {
            self.out_since.retain(|&(v, _), _| v != volume);
            if self.told.remove(&volume).is_none() {
                continue; // (never told: it began and ended before a notice)
            }
            // (round 472) the end names everyone: the arrival that completed the party too (round 445's listed only the last told)
            let mut roles: Vec<(u32, &'static str)> = e.entered.iter().map(|&i| (i, if e.last == Some(i) { "last" } else { "in" })).collect();
            roles.extend(e.moved.iter().map(|&i| (i, "moved")));
            // (r761, SK_PARTY_GATE_END_NAMES) a let-go's end names the members it last told awaited or stuck too
            roles.extend(e.awaited.iter().map(|&i| (i, "awaited")));
            roles.extend(e.stuck.iter().map(|&i| (i, "stuck")));
            out.push(Notice { phase: "end", volume, place: place(volume), left_s: 0.0, entered: e.entered, awaited: Vec::new(), moved: e.moved, roles });
        }
        for (&volume, h) in &self.holds {
            // (r1044) a member through the box and past it is told `in` (the word every game reads: "Waiting for <the awaited>"), never
            // "The party is waiting for you"; the awaited and those in the box are told as before
            let ahead = self.ahead(volume, Some(h));
            let mut entered: Vec<u32> = h.entered.iter().chain(ahead.iter().filter(|a| party.contains(a) && !h.entered.contains(a))).copied().filter(|e| !h.moved.contains(e)).collect();
            entered.sort_unstable();
            let mut awaited: Vec<u32> = party.iter().copied().filter(|p| !h.entered.contains(p) && !h.moved.contains(p) && !ahead.contains(p)).collect();
            if self.steady {
                // (r761, SK_PARTY_GATE_STEADY) a member told "in" who stepped out is told so only once out STEADY_S (the hold itself
                // awaits them again at once: `refresh`); back in, the clock is gone. A live hold is never told with nobody awaited: then
                // the truth is told at once
                self.out_since.retain(|&(v, m), _| v != volume || !h.entered.contains(&m));
                let told_in: Vec<u32> = self.told.get(&volume).filter(|t| t.since == h.since).map(|t| t.entered.clone()).unwrap_or_default();
                let out_now: Vec<u32> = told_in.into_iter().filter(|m| awaited.contains(m)).collect();
                let (mut e2, mut a2) = (entered.clone(), awaited.clone());
                for m in out_now {
                    let since = *self.out_since.entry((volume, m)).or_insert(now);
                    if now - since < STEADY_S {
                        a2.retain(|a| *a != m);
                        e2.push(m);
                    }
                }
                if !a2.is_empty() {
                    e2.sort_unstable();
                    (entered, awaited) = (e2, a2);
                }
            }
            let stuck: Vec<u32> = h.stuck.iter().copied().filter(|s| awaited.contains(s)).collect();
            // (round 472) a kept hold counts down to its next try (the old client's line "brought to them in N s" stays true)
            let left_s = match h.tried {
                Some(t) if !stuck.is_empty() => (RESEND_S - (now - t)).max(0.0),
                _ => (bound_s - (now - h.since)).max(0.0),
            };
            let phase = match self.told.get(&volume) {
                Some(t) if t.since != h.since => "begin",
                None => "begin",
                Some(t) if t.entered != entered || t.awaited != awaited || t.stuck != stuck => "change",
                Some(t) if now - t.at >= RESEND_S => "still",
                Some(_) => continue,
            };
            self.told.insert(volume, Told { since: h.since, entered: entered.clone(), awaited: awaited.clone(), stuck: stuck.clone(), at: now });
            let mut roles: Vec<(u32, &'static str)> = entered.iter().map(|&i| (i, "in")).collect();
            roles.extend(h.moved.iter().map(|&i| (i, "moved")));
            roles.extend(awaited.iter().map(|&i| (i, if stuck.contains(&i) { "stuck" } else { "awaited" })));
            let moved = h.moved.iter().copied().collect();
            out.push(Notice { phase, volume, place: place(volume), left_s, entered, awaited, moved, roles });
        }
        out
    }
}

/// (round 445) The bound's move of a straggler, to that player alone: coop `gatemove`, the respawn spot's own payload
/// (`spot <mate> <space> <x> <y> <z> <via door>`) and nothing else of a respawn: no health, no get-up from being down, no respawn line
/// (round 413 sent a `respawn`, which healed the straggler to full and said "You get up beside X").
pub fn move_payload(mate: u16, space: u32, pos: [f32; 3], via: u32) -> (&'static str, String) {
    ("gatemove", format!("spot {mate} {space:08X} {:.1} {:.1} {:.1} {via:08X} 0", pos[0], pos[1], pos[2]))
}

/// Where a straggler (`me`: its space and position) is put by the bound: beside one of `anchors` (the members in the box, then the
/// ones moved: respawnspot.rs `pick`, the respawn's own checked placement on the server's navmesh, floor triggers and fights), else
/// (round 472) at a checked navmesh point inside the held box itself (`held`: respawnspot.rs `in_box`; runs 1208: every failure had
/// its one anchor off the navmesh in a high box). `taken`: spots given to other stragglers this pass. Err: why each candidate was
/// refused, with positions (the log's).
pub fn spot(
    story: Option<&crate::story::Story>,
    nav: Option<&crate::gamedata::navmesh::Navmeshes>,
    anchors: &[Mate],
    me: Option<(u32, [f32; 3])>,
    foes: Vec<(u32, [f32; 3])>,
    taken: &[(u32, [f32; 3])],
    held: Option<Place>,
) -> Result<Spot, Vec<String>> {
    let interior = |space: u32| story.is_some_and(|st| st.is_interior(space));
    let traps = |space: u32, p: [f32; 3], r: f32| story.map(|st| st.trap_zones(space, p, r)).unwrap_or_default();
    let g = respawnspot::Ground { nav: story.and_then(|st| st.navmesh()).or(nav), interior: &interior, traps: &traps, foes };
    if let Some(s) = respawnspot::pick(me, anchors, &g, taken) {
        return Ok(s);
    }
    let mut why = respawnspot::why_not(anchors, &g, taken);
    if let Some(b) = held.filter(|b| b.space != 0) {
        match respawnspot::in_box(&g, b.space, b.centre, b.reach, taken) {
            Ok(pos) => return Ok(Spot { mate: anchors.first().map_or(0, |m| m.id), space: b.space, pos, how: "in-box" }),
            Err(w) => why.extend(w.into_iter().map(|l| format!("in the box: {l}"))),
        }
    } else {
        why.push("the box's place is unknown: no point in it tried".into());
    }
    Err(why)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// a mover whose every move is sent
    const MOVE: fn(u32, u32, &[u32], bool) -> (bool, Vec<String>) = |_, _, _, _| (true, Vec::new());
    /// a mover with no spot for anyone
    const STUCK: fn(u32, u32, &[u32], bool) -> (bool, Vec<String>) = |_, _, _, _| (false, vec!["no spot".into()]);

    /// (r702) main.rs `party_gate_crossings` for one member's crossing of `volume` with the rule's bookkeeping: what the box's scripts
    /// hear (true: an entry, false: a leave), in order
    fn cross(g: &mut Gates, volume: u32, who: u32, enter: bool, party: &[u32], inside: &[u32], now: f64) -> Vec<bool> {
        if !enter {
            return if g.leave_told(volume, who) { vec![false] } else { Vec::new() };
        }
        let (fire, _) = g.enter_gate(volume, who, party, inside, now, || vec![stage_key(0x0003_372B, 500)]);
        let mut heard = Vec::new();
        for v in fire {
            let credit = if v == volume { Some(who) } else { fire_credit(who, inside) };
            if let Some(w) = credit {
                g.told_enter(v, w);
            }
            heard.push(true);
        }
        heard
    }

    /// (r702) With `held_leave`, a box's scripts hear a member's leave only after they heard its entry: a held entry's leave is not
    /// told; an entry that passed, or the fire's one entry credited to a member in the box, is followed by its leave. Off: every leave
    /// is told, as before.
    #[test]
    fn r702_a_leave_is_told_only_after_the_entry_was() {
        const BOX: u32 = 0x000B_A02E;
        let party = [1, 2, 3];
        for on in [false, true] {
            let mut g = Gates { held_leave: on, ..Gates::default() };
            // #3 first in: held, nothing heard; she steps out: her leave is told only with the rule off
            assert!(cross(&mut g, BOX, 3, true, &party, &[3], 0.0).is_empty());
            assert_eq!(cross(&mut g, BOX, 3, false, &party, &[], 2.4), if on { vec![] } else { vec![false] }, "on {on}");
            // #1 then #2 come in: #2's entry completes the party and is the one the scripts hear
            assert!(cross(&mut g, BOX, 1, true, &party, &[1], 5.0).is_empty());
            assert_eq!(cross(&mut g, BOX, 2, true, &party, &[1, 2], 6.0), vec![true]);
            assert!(g.is_empty(), "fired");
            // their leaves: #2's entry was told, #1's never was (held, and the fire told one entry)
            assert_eq!(cross(&mut g, BOX, 1, false, &party, &[2], 7.0), if on { vec![] } else { vec![false] }, "on {on}");
            assert_eq!(cross(&mut g, BOX, 2, false, &party, &[], 8.0), vec![false]);
            // a leave is told once per told entry
            assert_eq!(cross(&mut g, BOX, 2, false, &party, &[], 9.0), if on { vec![] } else { vec![false] }, "on {on}");
            // an ordinary entry that passes (the box fired with the same key: not held again) is followed by its leave
            assert_eq!(cross(&mut g, BOX, 3, true, &party, &[3], 10.0), vec![true]);
            assert_eq!(cross(&mut g, BOX, 3, false, &party, &[], 11.0), vec![false]);
        }
        // the fire's credit: the member whose entry passes or the anchor if in the box, else the first in it, else nobody (r536)
        assert_eq!(fire_credit(3, &[1, 3]), Some(3));
        assert_eq!(fire_credit(3, &[2, 1]), Some(2));
        assert_eq!(fire_credit(3, &[]), None);
        // the switch: default off, only "1" turns it on
        assert!(!held_leave_from(None) && !held_leave_from(Some("0")) && !held_leave_from(Some("yes")) && held_leave_from(Some("1")));
    }

    #[test]
    fn the_bound_reads_its_switch() {
        assert_eq!(seconds_from(None), 45.0);
        assert_eq!(seconds_from(Some("12")), 12.0);
        assert_eq!(seconds_from(Some("x")), 45.0);
        assert_eq!(seconds_from(Some("-3")), 45.0);
    }

    #[test]
    fn a_hold_waits_for_the_living_party_and_never_for_ever() {
        let mut g = Gates::default();
        let walls = || vec![0xE2489];
        // one player: at once; an ordinary box: at once, and its walls are not even asked when nobody is outside
        assert!(g.enter(1, 1, &[1], &[1], 0.0, || panic!("not asked")).0);
        assert!(g.enter(1, 1, &[1, 2], &[1], 0.0, Vec::new).0);
        // held, then the mate arrives
        assert!(!g.enter(1, 1, &[1, 2, 3], &[1], 0.0, walls).0);
        assert!(!g.enter(1, 2, &[1, 2, 3], &[1, 2], 5.0, || panic!("held already")).0);
        assert!(g.tick(&[1, 2, 3], 6.0, 45.0, MOVE).0.is_empty());
        assert!(g.enter(1, 3, &[1, 2, 3], &[3], 7.0, Vec::new).0 && g.is_empty());
        // held, the straggler leaves the party: fires; nobody who entered is left: let go unfired
        // (round 505: another gate, so other walls: box 1's walls fired already and are one gate with it)
        assert!(!g.enter(2, 1, &[1, 2], &[1], 10.0, || vec![0x77]).0);
        assert_eq!(g.tick(&[1], 11.0, 45.0, MOVE).0, vec![Due { volume: 2, fire: true, bound: false, anchor: 1, stragglers: vec![], also: vec![] }]);
        assert!(!g.enter(20, 1, &[1, 2], &[1], 20.0, || vec![0x78]).0);
        assert_eq!(g.tick(&[2], 21.0, 45.0, MOVE).0, vec![Due { volume: 20, fire: false, bound: false, anchor: 0, stragglers: vec![], also: vec![] }]);
        // the bound
        assert!(!g.enter(3, 2, &[1, 2, 3], &[2], 30.0, || vec![0x79]).0);
        assert!(g.tick(&[1, 2, 3], 74.9, 45.0, MOVE).0.is_empty());
        assert_eq!(g.tick(&[1, 2, 3], 75.0, 45.0, MOVE).0, vec![Due { volume: 3, fire: true, bound: true, anchor: 2, stragglers: vec![1, 3], also: vec![] }]);
        assert!(g.is_empty() && g.tick(&[1, 2, 3], 200.0, 45.0, MOVE).0.is_empty());
        assert_eq!((g.held, g.fired, g.bounds), (4, 3, 1));
    }

    /// (round 472) The bound reached and the straggler cannot be moved (no checked spot): the box does not fire and the end does
    /// not name them as moved (runs 1208: tower box 0010908A fired with a player outside, whose game said "You were brought").
    #[test]
    fn r472_an_unmovable_straggler_keeps_the_hold() {
        let mut g = Gates::default();
        assert!(!g.enter(9, 1, &[1, 2], &[1], 0.0, || vec![0x1075D]).0);
        let (dues, lines) = g.tick(&[1, 2], 45.0, 45.0, STUCK);
        assert!(dues.iter().all(|d| !d.fire), "fired with #2 outside and unmoved: {dues:?}");
        assert!(lines.iter().any(|l| l.contains("is kept: #2 could not be moved")) && lines.contains(&"no spot".to_string()), "{lines:?}");
        let n = g.notices(&[1, 2], 45.0, 45.0, |_| None);
        assert!(n.iter().all(|n| !n.moved.contains(&2)), "told #2 was moved: {n:?}");
        assert_eq!((n[0].phase, n[0].left_s, n[0].roles_payload()), ("begin", RESEND_S, "begin 00000009 1:in,2:stuck".to_string()));
        // retried only every RESEND_S; still nowhere: kept; then a spot appears: moved, it fires, the end says so
        let mut tries = 0;
        assert!(g.tick(&[1, 2], 49.9, 45.0, |_, _, _, _| { tries += 1; (false, vec![]) }).0.is_empty() && tries == 0);
        assert!(g.tick(&[1, 2], 50.0, 45.0, STUCK).0.is_empty() && g.hold(9).is_some());
        let (dues, _) = g.tick(&[1, 2], 55.0, 45.0, MOVE);
        assert_eq!(dues, vec![Due { volume: 9, fire: true, bound: true, anchor: 1, stragglers: vec![2], also: vec![] }]);
        let n = g.notices(&[1, 2], 55.0, 45.0, |_| None);
        assert_eq!((n[0].phase, n[0].payload().ends_with("1 - 2"), n[0].roles_payload()), ("end", true, "end 00000009 1:in,2:moved".to_string()));
        assert_eq!((g.bounds, g.kept, g.fired), (1, 2, 1));
    }

    /// (round 472) Kept, then the stuck one walks in: fires, and the end names them as the last arrival; a stuck one who goes down
    /// (or disconnects: not in the living, connected party) is no longer waited for: fires.
    #[test]
    fn r472_a_kept_hold_ends_by_arrival_or_by_the_straggler_going_down() {
        let mut g = Gates::default();
        assert!(!g.enter(9, 1, &[1, 2, 3], &[1], 0.0, || vec![0x1075D]).0);
        assert!(g.tick(&[1, 2, 3], 45.0, 45.0, STUCK).0.is_empty());
        let _ = g.notices(&[1, 2, 3], 45.0, 45.0, |_| None);
        assert!(!g.enter(9, 2, &[1, 2, 3], &[1, 2], 46.0, Vec::new).0, "#3 is still outside");
        assert!(g.enter(9, 3, &[1, 2, 3], &[1, 2, 3], 47.0, Vec::new).0);
        let n = g.notices(&[1, 2, 3], 47.0, 45.0, |_| None);
        assert_eq!(n[0].payload().split(' ').nth(8), Some("1,2,3"), "the end names the arrival that completed the party");
        assert_eq!(n[0].roles_payload(), "end 00000009 1:in,2:in,3:last");
        assert!(!g.enter(4, 1, &[1, 2], &[1], 100.0, || vec![1]).0);
        assert!(g.tick(&[1, 2], 145.0, 45.0, STUCK).0.is_empty());
        assert_eq!(g.tick(&[1], 146.0, 45.0, STUCK).0, vec![Due { volume: 4, fire: true, bound: false, anchor: 1, stragglers: vec![], also: vec![] }]);
    }

    /// (r487, server.log 396: D9622 and C7902 held again with the SAME walls after firing, their fire switching nothing; round 472's
    /// "stages done changed" let any unrelated stage re-arm them) A fired box is held again only when the walls its firing would switch
    /// now differ from those predicted at its fire.
    #[test]
    fn r487_a_fired_box_holds_again_only_when_its_walls_changed() {
        let mut g = Gates::default();
        assert!(!g.enter(5, 1, &[1, 2], &[1], 0.0, || vec![1, 3]).0);
        assert!(g.enter(5, 2, &[1, 2], &[1, 2], 1.0, Vec::new).0);
        // an unrelated stage set since: the walls are what the fire predicted (in another order): not held
        let (pass, lines) = g.enter(5, 2, &[1, 2], &[2], 10.0, || vec![3, 1]);
        assert!(pass && lines[0].contains("not held again"), "{lines:?}");
        // nobody outside: passes without asking the walls
        assert!(g.enter(5, 1, &[1, 2], &[1, 2], 11.0, || panic!("not asked: nobody outside")).0);
        // the walls prediction changed: held again
        assert!(!g.enter(5, 2, &[1, 2], &[2], 20.0, || vec![1]).0, "its walls changed: held again");
        assert_eq!(g.held, 2);
        // a fired box whose walls are now none: an ordinary box, passes
        assert!(g.enter(5, 1, &[1, 2], &[1, 2], 21.0, Vec::new).0);
        assert!(g.enter(5, 1, &[1, 2], &[1], 22.0, Vec::new).0);
        // the merged gate's other boxes remember the gate's walls too
        assert!(!g.enter(0xA, 1, &[1, 2], &[1], 30.0, || vec![7]).0);
        assert!(!g.enter(0xB, 1, &[1, 2], &[1], 31.0, || vec![7]).0);
        assert!(g.enter(0xB, 2, &[1, 2], &[1, 2], 32.0, || panic!("held already")).0);
        assert!(g.enter(0xB, 2, &[1, 2], &[2], 40.0, || vec![7]).0);
    }

    /// (round 505, diag 1208f A3: 000FBC39 fired with 19 walls; 000C7902, predicting the same 19, was then held 24 s; 000D7D79 repeated
    /// 000D9622's 8) A fired gate is remembered by the walls it switched, not only by its box: entering another box whose firing
    /// predicts the same wall set, with a mate outside, is not held. A box with other walls still holds.
    #[test]
    fn r505_a_box_with_a_fired_gates_walls_does_not_hold_again() {
        let mut g = Gates::default();
        assert!(!g.enter(0xFBC39, 1, &[1, 2], &[1], 0.0, || vec![0xE245D, 0xE2466]).0);
        assert!(g.enter(0xFBC39, 2, &[1, 2], &[1, 2], 5.0, Vec::new).0);
        let (pass, lines) = g.enter(0xC7902, 1, &[1, 2], &[1], 60.0, || vec![0xE2466, 0xE245D]);
        assert!(pass && lines[0].contains("000FBC39 fired with"), "the same walls fired already: {lines:?}");
        assert!(g.hold(0xC7902).is_none());
        assert_eq!(g.held, 1);
        assert!(!g.enter(0xD7D79, 1, &[1, 2], &[1], 61.0, || vec![0xE245D]).0, "other walls: held");
    }

    #[test]
    fn queued_move_recheck_keeps_real_arrivals_and_the_original_deadline() {
        let party = [1, 2, 3];
        for (at, occupants, expected) in [(45.1, vec![2], vec![2]), (47.1, vec![1, 2], vec![1, 2])] {
            let mut g = Gates::default();
            assert!(!g.enter(10, 2, &party, &[2], 0., || vec![0x11]).0);
            assert!(!g.enter(20, 1, &party, &[1], 5., || vec![0x22]).0);
            g.tick(&party, 45., 45., |_, _, _, _| (true, vec![]));
            g.refresh(&party, 45.02, |_| vec![1]);
            assert!(g.hold(20).is_none());
            assert!(g.enter_gate(20, 2, &party, &[1, 2], 45.05, || vec![0x22]).0.is_empty());
            g.refresh(&party, at, |_| occupants.clone());
            let hold = g.hold(20).unwrap();
            assert_eq!(hold.entered.iter().copied().collect::<Vec<_>>(), expected);
            assert_eq!(hold.since, 5.);
            let (due, _) = g.tick(&party, 50., 45., |_, _, _, _| (true, vec![]));
            assert_eq!(due.len(), 1);
            assert!(due[0].fire && due[0].bound && g.is_empty());
        }
    }

    #[test]
    fn a_refused_move_does_not_defer_an_unrelated_gate() {
        let mut g = Gates::default();
        let party = [1, 2];
        assert!(!g.enter(10, 2, &party, &[2], 0., || vec![0x11]).0);
        assert!(!g.enter(20, 1, &party, &[1], 5., || vec![0x22]).0);
        g.tick(&party, 45., 45., STUCK);
        assert!(g.moving_until.is_empty());
        assert!(g.hold(10).is_some());
    }

    // 01e6d426: the keep entrance still saw both previous positions when the
    // earlier gate sent its moves. Only the following samples showed the exits.
    #[test]
    fn a_queued_story_box_rechecks_people_just_moved_out_by_the_previous_gate() {
        let party = [1, 2, 3];
        let mut g = Gates::default();
        let (a, b) = (0x5B4A7, 0x1041AB);
        assert!(!g.enter(a, 2, &party, &[2], 0., || vec![stage_key(0x3372B, 255)]).0);
        assert!(!g.enter(b, 1, &party, &[1, 3], 5.5, || vec![stage_key(0x3372B, 270)]).0);
        let (fired, _) = g.tick(&party, 45., 45., |_, _, _, _| (true, vec![]));
        assert_eq!(fired[0].stragglers, vec![1, 3]);
        g.refresh(&party, 45.02, |_| vec![1, 3]);
        g.refresh(&party, 45.10, |_| vec![3]);
        g.refresh(&party, 45.20, |_| vec![]);
        assert!(g.is_empty(), "a pending gate adopted stale occupants after the first gate moved them");
        let (due, _) = g.tick(&party, 51., 45., STUCK);
        assert!(due.is_empty(), "no return move and no early quest stage");
        assert!(g.enter(b, 1, &party, &party, 52., || vec![stage_key(0x3372B, 270)]).0);
    }

    /// (round 505, diag 1208f A2, build 399 20:24:45-20:25:40) #2 entered 000D9629 (then #1), awaiting #3; #3 then entered 000DB8EC,
    /// 000C7902 and 000E151B (other walls) within 3 s and each opened a rival hold awaiting #1 and #2: the screens pointed opposite ways.
    /// One hold per party at a time: the later boxes wait behind D9629, nobody is awaited by two holds, and once D9629 ends the
    /// waiting boxes are looked at again.
    #[test]
    fn r505_one_hold_per_party_at_a_time() {
        let party = [1, 2, 3];
        let mut g = Gates::default();
        assert!(!g.enter(0xD9629, 2, &party, &[2], 0.0, || vec![0xA1]).0);
        assert!(!g.enter(0xD9629, 1, &party, &[1, 2], 2.0, Vec::new).0);
        for (k, b) in [0xDB8EC, 0xC7902, 0xE151B].into_iter().enumerate() {
            let (fire, lines) = g.enter_gate(b, 3, &party, &[3], 10.0 + k as f64, || vec![0xB0 + k as u32]);
            assert!(fire.is_empty() && lines.iter().any(|l| l.contains("waits behind")), "{lines:?}");
            assert!(g.hold(b).is_none(), "{b:08X} opened a rival hold");
        }
        let n = g.notices(&party, 12.0, 45.0, |_| None);
        assert_eq!(n.iter().map(|n| n.roles_payload()).collect::<Vec<_>>(), vec!["begin 000D9629 1:in,2:in,3:awaited".to_string()]);
        // #3 walks to D9629: everyone is in it now, it fires; then the boxes #3 left are looked at: nobody in them, dropped
        let (fire, _) = g.enter_gate(0xD9629, 3, &party, &[1, 2, 3], 20.0, Vec::new);
        assert_eq!(fire, vec![0xD9629]);
        let lines = g.refresh(&party, 21.0, |v| if v == 0xD9629 { vec![1, 2, 3] } else { Vec::new() });
        assert_eq!(lines.iter().filter(|l| l.contains("dropped")).count(), 3, "{lines:?}");
        assert!(g.is_empty());
        // the party then stands together in 000C7902, entered while D9629 was held: it passes once D9629 has fired
        let mut g = Gates::default();
        assert!(!g.enter(0xD9629, 2, &party, &[2], 0.0, || vec![0xA1]).0);
        assert!(g.enter_gate(0xC7902, 3, &party, &[3], 1.0, || vec![0xB1]).0.is_empty());
        assert!(g.enter_gate(0xD9629, 1, &party, &[1, 2], 2.0, Vec::new).0.is_empty(), "#3 is still awaited at D9629");
        assert!(!g.enter_gate(0xD9629, 3, &party, &[1, 2, 3], 3.0, Vec::new).0.is_empty());
        g.refresh(&party, 4.0, |v| if v == 0xC7902 { vec![1, 2, 3] } else { Vec::new() });
        let (dues, _) = g.tick(&party, 4.0, 45.0, STUCK);
        assert_eq!(dues, vec![Due { volume: 0xC7902, fire: true, bound: false, anchor: 1, stragglers: vec![], also: vec![] }]);
    }

    /// (r884, sim-1220-132716-m1/d03970e8-1, section-00-mq101-160-180) #2 crossed 000D8C81 (MQ101DragonAttack 160) while 001095D8 was
    /// held; when that hold ended nobody stood in 000D8C81 and it was dropped: 160 never set, the section stalled. With
    /// SK_PARTY_GATE_PENDING_OWED a story box that still owes its stage is held empty (its bound brings the party in, then it fires);
    /// one whose stage is done now (its key empty), or a wall box, is dropped as before; the switch off drops all of them.
    #[test]
    fn r884_a_waiting_story_box_is_held_not_dropped() {
        let party = [1, 2, 3];
        let (held, story, done, walls) = (0x1095D8, 0xD8C81, 0xB817D, 0xC7902);
        let k160 = stage_key(0xD0593, 160);
        for owed_on in [true, false] {
            let mut g = Gates { in_box: true, pending_owed: owed_on, ..Gates::default() };
            assert!(!g.enter(held, 1, &party, &[1], 0.0, || vec![stage_key(0xD0593, 130)]).0);
            for (b, k) in [(story, k160), (done, stage_key(0xD0593, 155)), (walls, 0xA1)] {
                assert!(g.enter_gate(b, 2, &party, &[2], 5.0, || vec![k]).0.is_empty(), "{b:08X} waits behind the hold");
            }
            assert!(g.enter_gate(held, 2, &party, &[1, 2], 6.0, Vec::new).0.is_empty(), "#3 is still awaited");
            let (fire, _) = g.enter_gate(held, 3, &party, &[1, 2, 3], 7.0, Vec::new);
            assert_eq!(fire, vec![held]);
            // nobody in the waiting boxes now; 155 is done (its key now empty), 160 is not
            let lines = g.refresh_keyed(&party, 130.0, |_| Vec::new(), |v| Some(if v == story { vec![k160] } else if v == done { vec![] } else { vec![0xA1] }));
            if owed_on {
                assert!(lines.iter().any(|l| l.contains("000D8C81") && l.contains("still owes the story")), "{lines:?}");
                assert!(g.hold(story).is_some_and(|h| h.entered.is_empty() && h.since == 5.0), "held empty, its bound counted from the entry");
                assert!(lines.iter().any(|l| l.contains("000B817D") && l.contains("dropped")), "{lines:?}");
                assert!(g.hold(walls).is_none(), "a wall box waits behind the new hold (one at a time)");
                // the bound (45 s from the entry, long past) moves everyone into the box and it fires
                let (dues, _) = g.tick(&party, 131.0, 45.0, |_, _, _, _| (true, Vec::new()));
                assert!(dues.iter().any(|d| d.volume == story && d.fire), "{dues:?}");
            } else {
                assert!(lines.iter().any(|l| l.contains("000D8C81") && l.contains("dropped")), "{lines:?}");
                assert!(g.hold(story).is_none());
            }
        }
    }

    /// (round 505, diag 1208f A2: "000D9629 fires (1 inside)" with #1 and #2 counted in, though they had walked out) Who is in a held
    /// gate is who stands in it NOW: a member who walked out is awaited again, and the bound moves them in like any straggler.
    #[test]
    fn r505_inside_is_who_is_in_the_box_now() {
        let party = [1, 2, 3];
        let mut g = Gates::default();
        assert!(!g.enter(0xD9629, 2, &party, &[2], 0.0, || vec![0xA1]).0);
        assert!(!g.enter(0xD9629, 1, &party, &[1, 2], 1.0, Vec::new).0);
        let lines = g.refresh(&party, 5.0, |v| if v == 0xD9629 { vec![2] } else { Vec::new() });
        assert!(lines.iter().any(|l| l.contains("#1 left the held box 000D9629")), "{lines:?}");
        assert_eq!(g.hold(0xD9629).map(|h| h.entered.iter().copied().collect::<Vec<_>>()), Some(vec![2]));
        let mut asked = Vec::new();
        let (dues, _) = g.tick(&party, 45.0, 45.0, |_, w, anchors, _| {
            asked.push((w, anchors.to_vec()));
            (true, Vec::new())
        });
        assert_eq!(asked, vec![(1, vec![2]), (3, vec![2])], "the bound moves #1 too, beside the one in the box");
        assert_eq!(dues[0].stragglers, vec![1, 3]);
        // everybody walked out before the bound: let go unfired, not fired as if they were in
        let mut g = Gates::default();
        assert!(!g.enter(0xD9629, 2, &party, &[2], 0.0, || vec![0xA1]).0);
        g.refresh(&party, 5.0, |_| Vec::new());
        let (dues, _) = g.tick(&party, 45.0, 45.0, STUCK);
        assert!(dues.iter().all(|d| !d.fire), "{dues:?}");
    }

    /// (r487, builds 395/396: 000FBC39, 000DB8FB and 000C7902 switch the same walls and were held at once, three holds and three
    /// notices for one gate) Boxes whose firing switches the same walls are ONE gate: the second box entered joins the first's hold
    /// (one hold, one notice), a member counts as in when they enter any of its boxes, and its end fires every box entered.
    #[test]
    fn r487_boxes_with_the_same_walls_are_one_hold() {
        let mut g = Gates::default();
        let walls = || vec![0xE2466, 0xE245D];
        assert!(!g.enter(0xFBC39, 1, &[1, 2, 3], &[1], 0.0, walls).0);
        // #2 enters the other box 1 s later: the walls are the same set (in another order): it joins the one hold
        assert!(!g.enter(0xDB8FB, 2, &[1, 2, 3], &[2], 1.0, || vec![0xE245D, 0xE2466]).0);
        assert!(g.hold(0xDB8FB).is_none(), "a second hold for the same walls");
        assert_eq!(g.hold(0xFBC39).map(|h| h.entered.iter().copied().collect::<Vec<_>>()), Some(vec![1, 2]));
        let n = g.notices(&[1, 2, 3], 1.0, 45.0, |_| None);
        assert_eq!(n.iter().map(|n| n.roles_payload()).collect::<Vec<_>>(), vec!["begin 000FBC39 1:in,2:in,3:awaited".to_string()]);
        // a box with other walls is another gate: (round 505) it waits behind the open hold, no rival hold
        assert!(!g.enter(0xD9620, 1, &[1, 2, 3], &[1], 1.5, || vec![0xE248C]).0);
        assert!(g.hold(0xD9620).is_none());
        // #3 walks into the second box: the gate is complete, and both boxes fire, the first box first
        let (fire, lines) = g.enter_gate(0xDB8FB, 3, &[1, 2, 3], &[2, 3], 2.0, || panic!("held already"));
        assert_eq!(fire, vec![0xFBC39, 0xDB8FB], "{lines:?}");
        assert!(g.hold(0xFBC39).is_none());
        // (round 505) the gate's hold ended: the box waiting behind it, #1 still in it, opens its own hold
        g.refresh(&[1, 2, 3], 2.5, |v| if v == 0xD9620 { vec![1] } else { Vec::new() });
        assert!(g.hold(0xD9620).is_some());
        // at the bound, a merged hold's due names its other boxes
        let mut g = Gates::default();
        assert!(!g.enter(0xA, 1, &[1, 2], &[1], 10.0, || vec![7]).0);
        assert!(!g.enter(0xB, 1, &[1, 2], &[1], 11.0, || vec![7]).0);
        let (dues, _) = g.tick(&[1, 2], 55.0, 45.0, MOVE);
        assert_eq!(dues.iter().find(|d| d.volume == 0xA).map(|d| (d.fire, d.also.clone())), Some((true, vec![0xB])));
    }

    /// (r487, client item 2) The box's exact shape is told as `gatebox` with the numbers the server's inside test uses, and its floor.
    #[test]
    fn r487_the_box_is_told_with_its_shape() {
        let mut g = Gates::default();
        assert!(!g.enter(0xD9624, 1, &[1, 2], &[1], 0.0, || vec![7]).0);
        let shape = Shape { half: [100.0, 50.0, 80.0], rot: [0.0, 0.0, 1.5708], sphere: false };
        let n = g.notices(&[1, 2], 0.0, 45.0, |_| Some(Place { space: 0x3C, centre: [17000.0, -80000.0, 8400.0], reach: 138.0, shape: Some(shape) }));
        assert_eq!(n[0].box_payload().as_deref(), Some("begin 000D9624 box 17000.0 -80000.0 8400.0 100.0 50.0 80.0 0.0000 0.0000 1.5708 8320.0"));
        // a box tipped a quarter turn about x stands on its y extent; a sphere on its radius; no shape: no line
        let tipped = Shape { half: [100.0, 50.0, 80.0], rot: [std::f32::consts::FRAC_PI_2, 0.0, 0.0], sphere: false };
        assert!((tipped.floor([0.0, 0.0, 0.0]) + 50.0).abs() < 0.01, "{}", tipped.floor([0.0; 3]));
        assert_eq!(Shape { half: [150.0, 150.0, 150.0], rot: [0.0; 3], sphere: true }.floor([0.0, 0.0, 10.0]), -140.0);
        let n = g.notices(&[1, 2], 10.0, 45.0, |_| None);
        assert_eq!((n[0].phase, n[0].box_payload()), ("still", None));
    }

    /// (r487) The games' inside test (`Shape::holds`, GateGuide.h `InShape`) agrees with the server's (zones.rs `overlaps`, the human
    /// controller) on a grid around unrotated, turned, tipped and sphere boxes, except within 12 units of the shell.
    #[test]
    fn r487_the_games_inside_test_matches_the_servers() {
        use sk_sim::zones::{overlaps, Controller, Volume};
        use sk_sim::Vec3;
        let body = Controller::human(true);
        let shapes = [
            Shape { half: [120.0, 60.0, 90.0], rot: [0.0; 3], sphere: false },
            Shape { half: [120.0, 60.0, 90.0], rot: [0.0, 0.0, 0.7], sphere: false },
            Shape { half: [120.0, 60.0, 90.0], rot: [0.15, -0.2, 2.1], sphere: false },
            Shape { half: [30.0, 200.0, 20.0], rot: [0.0, 0.0, -1.1], sphere: false },
            Shape { half: [150.0, 150.0, 150.0], rot: [0.0; 3], sphere: true },
        ];
        let c = [1000.0f32, -2000.0, 300.0];
        let server = |s: &Shape, p: [f32; 3]| {
            let v = Volume { half: Vec3::new(s.half[0], s.half[1], s.half[2]), rot: Vec3::new(s.rot[0], s.rot[1], s.rot[2]), sphere: s.sphere, items: false };
            overlaps(&v, Vec3::new(c[0], c[1], c[2]), Vec3::new(p[0], p[1], p[2]), &body)
        };
        let (mut n, mut agree, mut inside) = (0, 0, 0);
        for s in &shapes {
            let mut x = -360.0f32;
            while x <= 360.0 {
                let mut y = -360.0f32;
                while y <= 360.0 {
                    let mut z = -400.0f32;
                    while z <= 300.0 {
                        let p = [c[0] + x, c[1] + y, c[2] + z];
                        let (want, got) = (server(s, p), s.holds(c, p));
                        n += 1;
                        inside += want as u32;
                        if want == got {
                            agree += 1;
                        } else {
                            let near = (0..3).any(|i| [-12.0f32, 12.0].iter().any(|d| {
                                let mut q = p;
                                q[i] += d;
                                server(s, q) == got
                            }));
                            assert!(near, "{s:?} at {:?} from the centre: server {want}, games {got}, not near the shell", [x, y, z]);
                        }
                        z += 20.0;
                    }
                    y += 20.0;
                }
                x += 20.0;
            }
        }
        assert!(inside > 1000 && agree * 100 >= n * 97, "{agree}/{n} agree, {inside} inside");
        // the games' own fixtures (client/test/gate_guide_test.cpp, tools/linux/test_gate_guide.py "box:"): the same answers here
        let thin = Shape { half: [300.0, 40.0, 80.0], rot: [0.0; 3], sphere: false };
        let tc = [1000.0, 2000.0, 8400.0];
        assert!(!thin.holds(tc, [1000.0, 2200.0, 8330.0]) && thin.holds(tc, [1250.0, 2030.0, 8320.0]));
        let turned = Shape { rot: [0.0, 0.0, 1.5708], ..thin };
        assert!(turned.holds(tc, [1000.0, 2200.0, 8330.0]) && !turned.holds(tc, [1200.0, 2000.0, 8330.0]));
    }

    /// (round 472) The holds and the fired boxes survive a restart: the record read back resumes the hold with its time held, and
    /// a torn or foreign record restores nothing.
    #[test]
    fn r472_a_restart_mid_hold_resumes_it() {
        let mut g = Gates::default();
        assert!(!g.enter(5, 1, &[1, 2], &[1], 0.0, || vec![1]).0);
        assert!(g.enter(5, 2, &[1, 2], &[1, 2], 1.0, Vec::new).0);
        assert!(!g.enter(6, 1, &[1, 2, 3], &[1], 100.0, || vec![2]).0);
        assert!(g.tick(&[1, 2, 3], 145.0, 45.0, |_, w, _, _| (w == 2, vec![])).0.iter().all(|d| !d.fire), "#2 moved, #3 stuck: kept");
        let rec = g.record(147.0);
        assert_eq!(rec, "partygate 2\ndone 00000005 00000001\nhold 00000006 47.000 00000002 1 2 3 2.000\nend 2\n");
        let mut r = Gates::default();
        assert!(r.restore(&rec).is_ok());
        assert!(r.enter(5, 1, &[1, 2], &[1], 10.0, || vec![1]).0, "fired before the restart, the same walls");
        // the server's clock restarted at 10: held 47 s, tried 2 s ago: the next try is at 13
        assert!(r.tick(&[1, 2, 3], 12.9, 45.0, |_, _, _, _| panic!("not before RESEND_S")).0.is_empty());
        let n = r.notices(&[1, 2, 3], 12.9, 45.0, |_| None);
        assert_eq!((n[0].phase, n[0].roles_payload()), ("begin", "begin 00000006 1:in,2:moved,3:stuck".to_string()), "resumed and told again");
        assert_eq!(r.tick(&[1, 2, 3], 13.0, 45.0, MOVE).0[0].stragglers, vec![3]);
        for bad in ["partygate 1\nhold 6\nend 1\n", "partygate 1\ndone 00000005 3\nend 2\n", "partygate 3\nend 0\n"] {
            let mut x = Gates::default();
            assert!(x.restore(bad).is_err() && x.is_empty() && !x.has_fired(5), "{bad:?}");
        }
        // (r487) a version 1 record still reads: its fired boxes with unknown walls (held again when someone is outside)
        let mut x = Gates::default();
        assert!(x.restore("partygate 1\ndone 00000005 3\nend 1\n").is_ok() && x.has_fired(5));
        assert_eq!(x.record(0.0), "partygate 2\ndone 00000005 ?\nend 1\n");
        assert!(!x.enter(5, 1, &[1, 2], &[1], 0.0, || vec![1]).0);
    }

    /// (r528, diag-tower-403 A: the server's MQ101DragonAttack stayed at 50 for the whole tower leg) Helgen's tower-top box 00107A90
    /// (DragonAttack 40: Alduin's smash loop, then the wall's 103) was held at least 12 times and never fired: the one in it stepped out of the
    /// thin box (44 units deep) within seconds each time, the hold was let go unfired, and the next entry opened a NEW hold whose 45 s
    /// started again (the neighbour 001093B4, stage 35, took turns with it the same way). A party that never gathers (a mate down in
    /// the street) then never reaches the bound, and the story stops for everyone. The bound counts from the party's FIRST entry into
    /// the box, across holds let go and re-entries, until it fires.
    #[test]
    fn r528_the_bound_counts_from_the_first_entry_across_re_entries() {
        let party = [1, 2, 3];
        let mut g = Gates::default();
        let (mut fired_at, mut t) = (None, 0.0);
        while t < 120.0 && fired_at.is_none() {
            // #1 steps in for 4 s of every 10 (the bot holding still at the tower top, jostled in and out); #2 #3 far below
            let inside = (t % 10.0) < 4.0;
            if (t % 10.0) == 0.0 {
                let (fire, _) = g.enter_gate(0x107A90, 1, &party, &[1], t, || vec![0x8000_0040]);
                if !fire.is_empty() {
                    fired_at = Some(t);
                }
            }
            g.refresh(&party, t, |v| if v == 0x107A90 && inside { vec![1] } else { Vec::new() });
            let (dues, _) = g.tick(&party, t, 45.0, |_, _, _, _| (true, Vec::new()));
            if dues.iter().any(|d| d.fire && d.volume == 0x107A90) {
                fired_at = Some(t);
            }
            t += 1.0;
        }
        let at = fired_at.expect("the box never fired in 120 s: each re-entry restarted the 45 s bound");
        assert!((45.0..=51.0).contains(&at), "fires at the first entry within the bound after 45 s from the first entry: {at}");
        // fired: a later hold of the same box (its walls changed) counts afresh
        assert!(g.is_empty());
    }

    /// (r536, diag-tower-405 A) A main-quest pick decided while a hold is open is owed to it and paid when it fires; a side quest's
    /// pick, or one with no hold open, runs at once; the owed picks are in the record; a story hold keeps entrants who step out, a
    /// wall hold does not (round 505), and its let-go line says why.
    #[test]
    fn r536_owed_picks_wait_for_the_hold_and_survive_a_restart() {
        let party = [1, 2, 3];
        let mut g = Gates::default();
        assert_eq!(g.owe(0x3372B, 210, true, 0.0), None, "no hold open: runs now");
        assert!(!g.enter(0x5B4A6, 1, &party, &[1], 0.0, || vec![stage_key(0x3372B, 180)]).0);
        assert_eq!(g.owe(0x3372B, 210, false, 1.0), None, "a side quest's pick: runs now");
        assert!(g.owe(0x3372B, 210, true, 30.0).is_some_and(|l| l.contains("OWED") && l.contains("0005B4A6")));
        assert!(g.take_paid().is_empty());
        let rec = g.record(30.0);
        assert!(rec.contains("owe 0005B4A6 0003372B 210\n"), "{rec}");
        let mut r = Gates::default();
        assert!(r.restore(&rec).is_ok());
        assert_eq!(r.hold(0x5B4A6).map(|h| h.owed.clone()), Some(vec![(0x3372B, 210)]));
        // #1 steps out: still counted (a story hold); the bound moves #2 #3 and fires; the pick is paid once
        g.refresh(&party, 31.0, |_| Vec::new());
        assert_eq!(g.hold(0x5B4A6).map(|h| h.entered.len()), Some(1));
        let (dues, _) = g.tick(&party, 46.0, 45.0, |_, _, _, _| (true, Vec::new()));
        assert!(dues.iter().any(|d| d.fire && d.volume == 0x5B4A6));
        assert_eq!(g.take_paid(), vec![(0x3372B, 210)]);
        assert!(g.take_paid().is_empty());
        // a wall hold whose entrant stepped out: let go, and the line says they stepped out (not "left the party")
        let mut w = Gates::default();
        assert!(!w.enter(0xD9629, 2, &party, &[2], 0.0, || vec![0xA1]).0);
        w.refresh(&party, 5.0, |_| Vec::new());
        let (_, lines) = w.tick(&party, 6.0, 45.0, |_, _, _, _| (true, Vec::new()));
        assert!(lines.iter().any(|l| l.contains("let go unfired: everyone who entered it stepped out")), "{lines:?}");
    }

    /// (r696, leg 00 on build 424, batch-1212-2104/8d0e0bdc-1) #3 is the first into a story box (MQ101 500's 000BA02E past the
    /// drawbridge) and walks back out to her mates. r536's rule (off): the bound anchors the stragglers' moves on #3, who is outside,
    /// and fires the box with nobody in it (the run: the bridge broke with the whole party on the near side). `in_box` on: #3 is
    /// awaited again, the hold is kept while nobody is in it, and at the bound every member is moved into the box (no anchor: the
    /// in-box spot) before it fires; a member still in the box is the anchor, and only those outside are moved.
    #[test]
    fn r696_a_story_hold_fires_only_with_the_party_in_its_box() {
        let party = [1, 2, 3];
        let key = || vec![stage_key(0x3372B, 500)];
        let run = |in_box: bool, inside_at_bound: Vec<u32>| {
            let mut g = Gates { in_box, ..Default::default() };
            assert!(!g.enter(0xBA02E, 3, &party, &[3], 0.0, key).0, "#3 alone: held");
            g.refresh(&party, 5.0, |_| Vec::new()); // #3 walked back out: nobody in the box
            let (dues, lines) = g.tick(&party, 6.0, 45.0, MOVE);
            assert!(dues.is_empty(), "before the bound: nothing fires, nothing is let go: {lines:?}");
            assert!(g.hold(0xBA02E).is_some(), "the story hold is kept: {lines:?}");
            let inside = inside_at_bound.clone();
            g.refresh(&party, 45.5, move |_| inside.clone());
            let mut asked = Vec::new();
            let (dues, lines) = g.tick(&party, 46.0, 45.0, |_, w, anchors, _| {
                asked.push((w, anchors.to_vec()));
                (true, Vec::new())
            });
            (asked, dues.iter().any(|d| d.fire && d.volume == 0xBA02E), lines, g)
        };
        // r536 (off): the moves are anchored on #3, who is not in the box, and the box fires with nobody in it
        let (asked, fired, lines, _) = run(false, Vec::new());
        assert_eq!(asked, vec![(1, vec![3]), (2, vec![3])], "today's rule: beside #3, outside the box: {lines:?}");
        assert!(fired);
        // in_box: nobody in the box at the bound: everyone (#3 too) to a checked spot IN the box (no anchor), then it fires
        let (asked, fired, lines, g) = run(true, Vec::new());
        assert_eq!(asked, vec![(1, vec![]), (2, vec![]), (3, vec![])], "every member into the box: {lines:?}");
        assert!(fired, "and it fires once they are sent: {lines:?}");
        assert!(lines.iter().any(|l| l.contains("into the box")), "{lines:?}");
        assert!(g.hold(0xBA02E).is_none());
        // in_box with #2 in the box at the bound: #2 is the anchor, #1 and #3 are moved beside it
        let (asked, fired, lines, _) = run(true, vec![2]);
        assert_eq!(asked, vec![(1, vec![2]), (3, vec![2])], "{lines:?}");
        assert!(fired);
        // a wall hold is unchanged by in_box: its entrant stepped out, let go unfired (round 505)
        let mut w = Gates { in_box: true, ..Default::default() };
        assert!(!w.enter(0xD9629, 2, &party, &[2], 0.0, || vec![0xA1]).0);
        w.refresh(&party, 5.0, |_| Vec::new());
        let (_, lines) = w.tick(&party, 6.0, 45.0, MOVE);
        assert!(lines.iter().any(|l| l.contains("let go unfired")), "{lines:?}");
        // in_box, the party gone (nobody connected): a story hold is let go as before
        let mut e = Gates { in_box: true, ..Default::default() };
        assert!(!e.enter(0xBA02E, 3, &party, &[3], 0.0, key).0);
        e.refresh(&[], 5.0, |_| Vec::new());
        let (dues, _) = e.tick(&[], 6.0, 45.0, MOVE);
        assert!(dues.iter().any(|d| !d.fire) && e.hold(0xBA02E).is_none());
    }

    /// (r705) main.rs's wiring of one story box (MQ101 500's 000BA02E) through the gate, with what its scripts hear: `told` is each
    /// entry or leave told, with the member it is credited to (0: nobody), in order. `inside` is the trigger module's view.
    struct Wire {
        g: Gates,
        party: Vec<u32>,
        inside: Vec<u32>,
        told: Vec<(u32, bool)>,
    }

    const BRIDGE: u32 = 0x000B_A02E;

    impl Wire {
        fn new(in_box: bool, held_leave: bool) -> Wire {
            Wire { g: Gates { in_box, held_leave, ..Gates::default() }, party: vec![1, 2, 3], inside: Vec::new(), told: Vec::new() }
        }

        /// main.rs `triggers_of_player` -> `party_gate_crossings`: an entry through the gate (told if it passes and `entry_told`), a
        /// leave told if `leave_told`
        fn pose(&mut self, who: u32, enter: bool, now: f64) {
            if enter {
                self.inside.push(who);
                self.inside.sort_unstable();
            } else {
                self.inside.retain(|p| *p != who);
                if self.g.leave_told(BRIDGE, who) {
                    self.told.push((who, false));
                }
                return;
            }
            let inside = self.inside.clone();
            let (fire, _) = self.g.enter_gate(BRIDGE, who, &self.party, &inside, now, || vec![stage_key(0x0003_372B, 500)]);
            for v in fire {
                assert_eq!(v, BRIDGE, "one box");
                if self.g.entry_told(v, who) {
                    self.told.push((who, true));
                }
            }
        }

        /// main.rs `tick_party_gate`: refresh, tick (the bound sends the moves of the members in `placed`), each fire told once and
        /// credited (`credit_fire`, `Due::ahead`); the members moved, for their games to place them (`pose`) when the test says
        fn tick(&mut self, now: f64, placed: &[u32]) -> Vec<u32> {
            let inside = self.inside.clone();
            self.g.refresh(&self.party, now, |_| inside.clone());
            let mut moved = Vec::new();
            let (dues, lines) = self.g.tick(&self.party, now, 45.0, |_, w, _, _| {
                let sent = placed.contains(&w);
                if sent {
                    moved.push(w);
                }
                (sent, Vec::new())
            });
            for d in dues.into_iter().filter(|d| d.fire) {
                let w = self.g.credit_fire(d.volume, d.anchor, &inside, &d.ahead(d.volume));
                self.told.push((w.unwrap_or(0), true));
            }
            let _ = lines;
            moved
        }

        /// main.rs `on_disconnect`: the trigger module's leaves (told if `leave_told`), then the boxes the scripts still count it in
        /// (`take_heard`)
        fn disconnect(&mut self, who: u32) {
            if self.inside.contains(&who) {
                self.inside.retain(|p| *p != who);
                if self.g.leave_told(BRIDGE, who) {
                    self.told.push((who, false));
                }
            }
            for v in self.g.take_heard(who) {
                assert_eq!(v, BRIDGE);
                self.told.push((who, false));
            }
            self.party.retain(|p| *p != who);
        }

        /// The engine's order for each body: enter, leave, enter, ... (never a leave first, never two entries running), and no entry
        /// credited to nobody; Err: the first body out of order
        fn in_order(&self) -> Result<(), String> {
            let mut counted: BTreeSet<u32> = BTreeSet::new();
            for &(w, enter) in &self.told {
                if w == 0 {
                    return Err(format!("an entry credited to nobody: {:?}", self.told));
                }
                let ok = if enter { counted.insert(w) } else { counted.remove(&w) };
                if !ok {
                    return Err(format!("#{w}: {} out of order: {:?}", if enter { "a second entry" } else { "a leave of no entry" }, self.told));
                }
            }
            Ok(())
        }
    }

    /// (r705) Both switches on: the scripts hear each body in the engine's order, the fire's entry goes to a body in the box (credited
    /// ahead to one the bound moves in when nobody is in it yet), a credited member's own entry is not told again, and one credited
    /// ahead that disconnects first has its leave told. Each switch alone keeps its own rule (r696's and r702's sequences, pinned).
    #[test]
    fn r705_both_on_the_scripts_hear_each_body_in_order() {
        // #3 first into the box (held) and straight back out (leg 00's bridge), then the bound
        let start = |w: &mut Wire| {
            w.pose(3, true, 0.0);
            w.pose(3, false, 2.4);
            assert!(w.tick(5.0, &[]).is_empty());
            assert!(w.g.hold(BRIDGE).is_some(), "kept");
        };

        // A. both on, the bound with nobody in the box places all three at once: the fire is credited ahead to the first moved, whose
        // own entry is then not told; the others' entries and every leave are told once
        let mut w = Wire::new(true, true);
        start(&mut w);
        assert_eq!(w.told, vec![], "#3's held entry and her leave: neither told");
        assert_eq!(w.tick(46.0, &[1, 2, 3]), vec![1, 2, 3], "the bound moves the party into the box");
        assert_eq!(w.told, vec![(1, true)], "the fire's entry, credited ahead to #1 (nobody in the box yet)");
        for p in [1, 2, 3] {
            w.pose(p, true, 46.5); // (their games place them in the box)
        }
        for p in [1, 2, 3] {
            w.pose(p, false, 60.0);
        }
        assert_eq!(w.told, vec![(1, true), (2, true), (3, true), (1, false), (2, false), (3, false)], "#1's own entry is the fire's");
        w.in_order().unwrap();

        // B. both on, the leg's own case (two in-box spots, the third at the next try beside a placed mate): the anchor in the box
        // is credited; the held entries of the others in it stay unheard with their leaves; the one moved now is told on arrival
        let mut w = Wire::new(true, true);
        start(&mut w);
        assert_eq!(w.tick(46.0, &[1, 2]), vec![1, 2], "two placed, #3 stuck: kept");
        w.pose(1, true, 46.5);
        w.pose(2, true, 46.6);
        assert_eq!(w.told, vec![], "their entries are held (the hold waits for #3)");
        assert_eq!(w.tick(51.5, &[3]), vec![3]);
        assert_eq!(w.told, vec![(1, true)], "the fire: credited to the anchor #1, in the box");
        w.pose(3, true, 52.0);
        for p in [1, 2, 3] {
            w.pose(p, false, 60.0);
        }
        assert_eq!(w.told, vec![(1, true), (3, true), (1, false), (3, false)]);
        w.in_order().unwrap();

        // C. both on, credited ahead and gone before its game placed it: its leave is told at the disconnect
        let mut w = Wire::new(true, true);
        start(&mut w);
        w.tick(46.0, &[1, 2, 3]);
        w.disconnect(1);
        for p in [2, 3] {
            w.pose(p, true, 47.0);
        }
        for p in [2, 3] {
            w.pose(p, false, 60.0);
        }
        assert_eq!(w.told, vec![(1, true), (1, false), (2, true), (3, true), (2, false), (3, false)]);
        w.in_order().unwrap();
        // whom a fire may be credited ahead to: this bound's own moves first, then the anchor (moved in at an earlier try); never on
        // the gate's other boxes
        let d = Due { volume: BRIDGE, fire: true, bound: true, anchor: 1, stragglers: vec![3], also: vec![0xB] };
        assert_eq!((d.ahead(BRIDGE), d.ahead(0xB)), (vec![3, 1], vec![]));

        // D. in_box alone (r696): the held entrant's leave is told, the fire credited to nobody, every arrival and leave told
        let mut w = Wire::new(true, false);
        start(&mut w);
        w.tick(46.0, &[1, 2, 3]);
        for p in [1, 2, 3] {
            w.pose(p, true, 46.5);
        }
        assert!(w.g.take_heard(1).is_empty());
        assert_eq!(w.told, vec![(3, false), (0, true), (1, true), (2, true), (3, true)], "r696 alone, unchanged");

        // E. held_leave alone (r702): the entrant who stepped out counts as in (r536), the bound moves #1 #2 beside her and fires
        // credited to nobody (she is not in the box); a later entry is told; nothing at a disconnect beyond the trigger's leaves
        let mut w = Wire::new(false, true);
        start(&mut w);
        assert_eq!(w.tick(46.0, &[1, 2, 3]), vec![1, 2], "beside #3, who counts as in");
        w.pose(1, true, 50.0);
        w.disconnect(2);
        assert_eq!(w.told, vec![(0, true), (1, true)], "r702 alone, unchanged");
        assert!(w.g.take_heard(1).is_empty(), "r702 alone: no leave owed at a disconnect");
    }
}
