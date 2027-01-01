//! (mq-run round 273) Interior regions and the hand-over of story-held actors to them by capability.
//!
//! One machinery for every NPC (docs/design/npc-authority.md, "who still runs NPC AI in a game"): the region sim (simhost `Region`)
//! drives an alias actor whose current procedure it can run, and the story keeps its holds on top (scene phases, forced places,
//! escort walks, forcegreets, seats the story holds). While a hold is active the story's place wins and the region does not have the
//! actor; when it ends the region takes it again from the server's current place. One actor, one place, one authority.
//!
//! - **An interior region per loaded interior** (`Interiors::sync`): the party's interior cells, each built from the same data as the
//!   inn's (simhost `Region::for_interior`: the cell's placed references from the world index, the furniture markers and collision of
//!   the cell export, the cell's navmesh from all.sknav). Made when a player enters, dropped when the last one leaves, at most
//!   `MAX_REGIONS` live and `MAX_ACTORS` driven in each.
//! - **What a region runs** (`region_runs`): only what sk-sim's runner and brain implement -- Sandbox (brain.rs), Travel, Find,
//!   Sit / Sleep (runner.rs leaves; a Sit / Sleep only where the region has furniture markers), Wait (round 278), Patrol (round 369),
//!   Guard (r636), Flee (r716), Escort (r757, `SK_ESCORT_LEAF`, default off: a running quest's alias only). UseIdleMarker as a
//!   procedure, Orbit, ForceGreet, Follow, FollowTo, UseWeapon: runner.rs has no leaf for them (`Leaf::Unwired`), so they are not
//!   claimed (r636's notes: the decompile each needs).
//!
//! Switches: `SK_INTERIOR_REGIONS` (round 278: default on; 0: nothing is built), `SK_REGION_HANDOVER` (default on;
//! 0: the regions are built but take no alias actor).
use crate::simhost::Region;
use sk_sim::state::{Entity, Kind, Vec3};
use std::collections::{BTreeMap, BTreeSet};

/// (r980, 12-23) `SK_REGION_AHEAD` (default on; 0: off): the region of a place is built while a player is still on his way to a load door into it
/// (`Interiors::expect`), and Tamriel's alias region stands from the server's start and is not dropped while the party is indoors, so it
/// is there when he comes. Off, the build began when a player was already there, and everyone in the place stood with no driver until it
/// was done: the residents of 17 of build 459's runs (3.4 s typical, 4.8 s at most), and at Helgen (sim-1223-165100-p1, section 160-180)
/// Elenwen, the priest and the wall's archers, refused with "its space has no interior region" a second before the region was in.
pub fn region_ahead_on() -> bool {
    std::env::var("SK_REGION_AHEAD").map_or(true, |v| v.trim() != "0") // (r980, 12-23) default on; 0: off
}

/// (r980, 12-23) `SK_ENTRY_PASS` (default on; 0: off): the interiors' pass runs at once when the party's spaces change, when a region a member
/// waits for is built, and right after (its residents are offered then) (`Interiors::due`). Off, each of these waited for the next
/// once-a-second pass: up to 3 s of the wait, whatever the build took.
pub fn entry_pass_on() -> bool {
    std::env::var("SK_ENTRY_PASS").map_or(true, |v| v.trim() != "0") // (r980, 12-23) default on; 0: off
}

/// (r980) STAND-IN (no engine rule: the engine loads a cell behind its loading screen): how near a load door a player is for the place
/// behind it to be built, and how far he goes before it is dropped again. A run is about 370 units a second, a build 0.6 to 3 s on the PC.
pub const AHEAD_NEAR: f32 = 3000.0;
pub const AHEAD_FAR: f32 = 4500.0;
const TAMRIEL: u32 = 0x3C;

/// At most this many interior regions live at once (3 players: at most 3 interiors; one spare for a door crossing).
pub const MAX_REGIONS: usize = 4;
/// (r628) An exterior alias actor's navmesh window reaches its packages' Location references this far away at most (game units: about
/// 12 grid cells, a box of at most 17 x 17 cells): a farther one is walked toward as far as the window goes.
pub const EXT_REACH: f32 = 12.0 * 4096.0;
/// At most this many actors a region drives (the exterior regions' cap is 96 a space; an interior is smaller).
pub const MAX_ACTORS: usize = 64;
/// The procedures a region runs (sk-sim brain.rs Sandbox; runner.rs Travel, Find, Sit, Sleep).
/// (round 278: Wait, runner.rs' leaf from AI.md 17.1.)
/// (round 369: Patrol, runner.rs' leaf from AI.md 17.4.)
/// (r636: Guard, runner.rs' leaf from AI.md 17.3: it holds; an actor inside its area is noted, not judged.)
pub const REGION_PROCEDURES: &[&str] = &["Sandbox", "Travel", "Find", "Sit", "Sleep", "Wait", "Patrol", "Guard", "Flee", "HoldPosition", "Eat"]; // (r716: Flee, AI.md 25.3)

pub fn interior_regions_on() -> bool {
    std::env::var("SK_INTERIOR_REGIONS").map_or(true, |v| v != "0") // (round 278: on by default; 0 is the off switch)
}

/// (round 278) `SK_WAIT_LEAF` (default on): runner.rs runs Wait (AI.md 17.1); 0: Wait is unwired (the NPC stands, never done).
pub fn wait_leaf_on() -> bool {
    std::env::var("SK_WAIT_LEAF").map_or(true, |v| v != "0")
}

/// (r852) `SK_LOCK_LEAF` (default on; 0: off): runner_lock.rs runs LockDoors / UnlockDoors (AI.md 17.2): the Sleep and Eat trees' door
/// step, its doors' locks the state pipeline's facts.
pub fn lock_leaf_on() -> bool {
    std::env::var("SK_LOCK_LEAF").map_or(true, |v| v != "0")
}

/// (r898, 2026-12-20) `SK_UNLOCK_AT_START` (default on; 0: off, as before): a package with PKDT flag 0x40 ("unlock doors at package
/// start") unlocks its owner's doors within 5000 when it is set (0x1405E38D0, runner_lock.rs `unlock_at_start`): the shop's door opens
/// in the morning, and with it the cell's off-limits bit (trespass.rs, docs/re/CRIME.md 3b).
pub fn unlock_at_start_on() -> bool {
    std::env::var("SK_UNLOCK_AT_START").map_or(true, |v| v != "0")
}

/// (r849) `SK_EAT_LEAF` (default on; 0: off): runner.rs runs Eat (AI.md 15.2), so a meal's package sits him at the table. The eat idle is
/// not shown: no event carries it to the games.
pub fn eat_leaf_on() -> bool {
    std::env::var("SK_EAT_LEAF").map_or(true, |v| v != "0")
}

/// (r869) `SK_USEWEAPON_LEAF` (default on; 0: off): runner.rs runs UseWeapon (AI.md 17.9, sk-sim ai/useweapon.rs: the walk into its
/// Location, the aim at its target, the barrages and the procedure's end), so an archer's or a guard's UseWeapon package is the
/// server's: leg 00's Helgen tower archer 000D56D7 (dunCGUseWeaponArcher 000E4918, Never End) was held standing for want of it. The
/// attack itself is not shown (no wire for a region NPC's shot). Off: UseWeapon is unwired, as before.
pub fn use_weapon_leaf_on() -> bool {
    std::env::var("SK_USEWEAPON_LEAF").map_or(true, |v| v != "0")
}

/// (r852) `SK_HOLD_LEAF` (default on; 0: off): runner.rs runs HoldPosition (AI.md 17.8: it stands; the Location only tethers its combat).
pub fn hold_leaf_on() -> bool {
    std::env::var("SK_HOLD_LEAF").map_or(true, |v| v != "0")
}

/// (r852: default ON, 0 off: the branch conditions, tree.rs, and r851's answers decide which Guard runs) (r636) `SK_GUARD_LEAF`: runner.rs runs Guard (AI.md 17.3: BGSProcedureGuard moves no one and never ends; with no
/// living actor inside its area the engine's update holds, which the server decides without detection) and a region takes an NPC
/// whose package's procedure is Guard (11 of the leg replays' game-run actors, r628: the guards of CWPatrolAndGuardWhileHoldContested
/// and its kin, whose Guard nodes run beside a Patrol / Travel / Sandbox). An actor inside the area is noted, not judged: the guard's
/// detection of the region's actors and the protected target's match are AI.md 17.4a's OPEN, and the confront's temporary package
/// (procedure 0xE, type 0x27) is not decompiled. Off by default: tests/r636_guard_leaf.rs shows the replays' Riverwood guard 0001B743
/// (CWPatrolAndGuardWhileHoldContested) taken by the hand-over yet standing, his Guard nodes' conditions (GetDestroyed on his linked
/// reference) undecidable; the hand-over must judge the tree's runnable nodes first. Off: Guard stays its game's, as before.
pub fn guard_leaf_on() -> bool {
    match GUARD_LEAF.load(std::sync::atomic::Ordering::Relaxed) {
        1 => false,
        2 => true,
        _ => std::env::var("SK_GUARD_LEAF").map_or(true, |v| v != "0"),
    }
}
static GUARD_LEAF: std::sync::atomic::AtomicU8 = std::sync::atomic::AtomicU8::new(0);
/// (r636) Tests: `SK_GUARD_LEAF` for this process (None: the environment's).
pub fn set_guard_leaf(v: Option<bool>) {
    GUARD_LEAF.store(match v { None => 0, Some(false) => 1, Some(true) => 2 }, std::sync::atomic::Ordering::Relaxed);
}

/// (r1137, 12-29) `SK_HOLD_LOADED_GROUND` (default on; `0`: off, as before): the void hold is judged only where the exterior region's
/// collision is loaded. Origin: leg 06 on g12c (batch-1229-2151/7af82806): Arngeir 000886B3 came near in Tamriel's region while it held
/// Kynesgrove's cells only; "no ground within 200 units under it" froze him in High Hrothgar's courtyard, his 12:00 package (the meditation
/// inside) never walked, and the party never gave the horn back. Gerdur 00013489 and the hired hands of Riverwood froze the same way.
pub fn hold_loaded_ground_on() -> bool {
    match HOLD_LOADED_GROUND.load(std::sync::atomic::Ordering::Relaxed) {
        1 => false,
        2 => true,
        _ => std::env::var("SK_HOLD_LOADED_GROUND").map_or(true, |v| v.trim() != "0"),
    }
}
static HOLD_LOADED_GROUND: std::sync::atomic::AtomicU8 = std::sync::atomic::AtomicU8::new(0);
/// (r1137) Tests: `SK_HOLD_LOADED_GROUND` for this process (None: the environment's).
pub fn set_hold_loaded_ground(v: Option<bool>) {
    HOLD_LOADED_GROUND.store(match v { None => 0, Some(false) => 1, Some(true) => 2 }, std::sync::atomic::Ordering::Relaxed);
}

/// (r989, 12-23) `SK_GROUND_SEAM` (default on; `0`: off): an actor whose centre is on the seam of two floor tiles has that floor under him
/// (four more lines, `SEAM` to each side) and runs his package; before he was held standing as over a hole in the data.
pub fn ground_seam_on() -> bool {
    match GROUND_SEAM.load(std::sync::atomic::Ordering::Relaxed) {
        1 => false,
        2 => true,
        // (r989, 12-23) default on; `0`: off
        _ => std::env::var("SK_GROUND_SEAM").map_or(true, |v| v.trim() != "0"),
    }
}
static GROUND_SEAM: std::sync::atomic::AtomicU8 = std::sync::atomic::AtomicU8::new(0);
/// (r989, tests) force `ground_seam_on` (None: the environment's).
pub fn set_ground_seam(v: Option<bool>) {
    GROUND_SEAM.store(match v { None => 0, Some(false) => 1, Some(true) => 2 }, std::sync::atomic::Ordering::Relaxed);
}
/// How far to each side of his centre a body still stands on a floor (units; a stand-in: under the bodies' half width of 14 to 22 in NPC_ bounds).
const SEAM: f32 = 8.0;

/// (r989, 12-23) `SK_TRAVEL_PLACES` (default on; `0`: off, such a Travel held its actor in his placed pose): a Travel package whose place
/// the regions did not resolve walks its actor: near the player (WE29CourierTravelNearPlayer), near his editor
/// location (MQ101StayAtEditorLocationNoCombatAlert), and, from an interior, near a quest alias's reference in another space.
pub fn travel_places_on() -> bool {
    match TRAVEL_PLACES.load(std::sync::atomic::Ordering::Relaxed) {
        1 => false,
        2 => true,
        // (r989, 12-23) default on; `0`: off
        _ => std::env::var("SK_TRAVEL_PLACES").map_or(true, |v| v.trim() != "0"),
    }
}
static TRAVEL_PLACES: std::sync::atomic::AtomicU8 = std::sync::atomic::AtomicU8::new(0);
/// (r989, tests) force `travel_places_on` (None: the environment's).
pub fn set_travel_places(v: Option<bool>) {
    TRAVEL_PLACES.store(match v { None => 0, Some(false) => 1, Some(true) => 2 }, std::sync::atomic::Ordering::Relaxed);
}

/// (r757) `SK_ESCORT_LEAF` (default ON since r850; 0 off): runner.rs runs Escort (docs/re/AI.md 17.7 / 25.1, sk-sim ai/escort.rs: the wait test
/// with the hysteresis while it walks, the one-second cadence, the arrival inside the Destination when no follower holds it; co-op:
/// every party member is the player and the nearest one decides) and a region takes a running quest's alias actor whose package's
/// procedure is Escort: the escorter walks the region's navmesh to the Destination and waits for the party, one Hadvar on every
/// screen (the region's NPC batch). The escort template's own player-distance branch (EscortPlayerWhenNear 00069665: Escort while the
/// player is within input 0F, else its Travel alone) is judged as the runner runs, from where the party is (simhost `live_nodes`).
/// A resident's (no alias) Escort stays its game's (round 369's follower rule). Off: Escort stays its game's, as before (leg 01's
/// Hadvar 0002BFA2 on MQ102HadvarEscortPlayerToRiverwood 0005421A, game-run from Riverwood's edge until scene 0002BFAC takes him).
pub fn escort_leaf_on() -> bool {
    match ESCORT_LEAF.load(std::sync::atomic::Ordering::Relaxed) {
        1 => false,
        2 => true,
        _ => std::env::var("SK_ESCORT_LEAF").map_or(true, |v| v != "0"), // (r757; r850: on by default, the owner's rule: no game runs a character)
    }
}
static ESCORT_LEAF: std::sync::atomic::AtomicU8 = std::sync::atomic::AtomicU8::new(0);
/// (r850) `SK_STORY_LEAVES` (default on; 0: off): runner.rs runs Follow and FollowTo (AI.md 10.3 / 25.2), Activate (17.6; on a furniture:
/// getting into it) and UseIdleMarker (15.4: the walk to the marker and the stay there), a region takes an actor whose package is one of
/// them, and its packages' Locations near itself, its start, its linked reference or its quest's alias are resolved (PLDT 2, 3, 6, 8, 12).
/// Off: such an actor had no server driver (Esbern behind the party to Riverwood, Helgen's villagers and tower Stormcloak).
pub fn story_leaves_on() -> bool {
    match STORY_LEAVES.load(std::sync::atomic::Ordering::Relaxed) {
        1 => false,
        2 => true,
        _ => std::env::var("SK_STORY_LEAVES").map_or(true, |v| v != "0"), // (r850, 12-18)
    }
}
static STORY_LEAVES: std::sync::atomic::AtomicU8 = std::sync::atomic::AtomicU8::new(0);
/// (r850) Tests: `SK_STORY_LEAVES` for this process (None: the environment's).
pub fn set_story_leaves(v: Option<bool>) {
    STORY_LEAVES.store(match v { None => 0, Some(false) => 1, Some(true) => 2 }, std::sync::atomic::Ordering::Relaxed);
}
/// (r850) The procedures `SK_STORY_LEAVES` adds to a region's runner.
pub const STORY_PROCEDURES: &[&str] = &["Follow", "FollowTo", "Activate", "UseIdleMarker"];

/// (r757) Tests: `SK_ESCORT_LEAF` for this process (None: the environment's).
pub fn set_escort_leaf(v: Option<bool>) {
    ESCORT_LEAF.store(match v { None => 0, Some(false) => 1, Some(true) => 2 }, std::sync::atomic::Ordering::Relaxed);
}

/// (r757) `SK_ALIAS_COND_FORMS` (default ON since r850; 0 off): the packages a region parses after it was built (its alias packages:
/// simhost `ensure_alias_packages`, `decide_packages`; the own lists `ensure_own_list` / `adopt` / `prepare_procedure` bring) carry their
/// conditions' forms (each item's parameters and reference: their record types, placed cells, base objects, links) from the whole world
/// index (simhost `Region::set_cond_index`, `add_cond_forms`), as the region's own NPCs' packages do from its build (`inn_full`). The inn's region keeps world.txt only
/// for its own NPCs' condition forms, so an alias package naming any other form could not be decided there: leg 01 (r754), Hadvar's
/// MQ102HadvarEscortPlayerToRiverwood 0005421A reads GetGlobalValue(0004679E) ("T 0004679E GLOB" in world.txt): "no alias package
/// walked: the conditions read what the server doesn't know: GetGlobalValue: a form's record type (world.txt T line)", so the server
/// never walked his escort (round 151's alias Escort walk). Off: as before.
pub fn alias_cond_forms_on() -> bool {
    match ALIAS_COND_FORMS.load(std::sync::atomic::Ordering::Relaxed) {
        1 => false,
        2 => true,
        _ => std::env::var("SK_ALIAS_COND_FORMS").map_or(true, |v| v != "0"), // (r757; r850: on by default)
    }
}
static ALIAS_COND_FORMS: std::sync::atomic::AtomicU8 = std::sync::atomic::AtomicU8::new(0);
/// (r757) Tests: `SK_ALIAS_COND_FORMS` for this process (None: the environment's).
pub fn set_alias_cond_forms(v: Option<bool>) {
    ALIAS_COND_FORMS.store(match v { None => 0, Some(false) => 1, Some(true) => 2 }, std::sync::atomic::Ordering::Relaxed);
}

/// (r716) A disabled alias actor is not counted by the replay's census nor by its drivers (legreplay `tick_story_actors`, `tick_interiors`):
/// no game's engine runs a disabled reference (no package, no AI: story.rs's alias walks say the same), and the live census counts only
/// actors a game reports, which a disabled one never is (Helgen's villagers 000AAF97/98/99/9B, disabled from MQ101 28 on, counted
/// game-run on leg 00b once their engine-order package was MQ101DragonAttack's wounded SitTarget). (r1002) The regions' offers leave them
/// out as well (norun.rs SK_DISABLED_NO_DRIVER). r716 had measured that and left it (leg 00's census 16 -> 18, three keep soldiers at MQ101
/// 450 with "no package fits"); on r1002's base the same leg's census is 0 with it.
pub fn skips_disabled_alias(enabled: bool) -> bool {
    !enabled
}

/// (round 369) `SK_PATROL_LEAF` (default on): runner.rs runs Patrol (AI.md 17.4) and a region takes an NPC on a Patrol package; 0: a
/// Patrol stays its game's, as before.
pub fn patrol_leaf_on() -> bool {
    std::env::var("SK_PATROL_LEAF").map_or(true, |v| v != "0")
}

/// (r852) `SK_CELL_LOCATION` (default on; 0: off): a package's Location that is a cell (PLDT 1: 78 Sleep, 104 Eat, 25 Travel packages and
/// others) is that cell for every procedure: he is there when he is in it, else he walks to it through its load door (simhost
/// `cell_location`). Off, as before: unresolved, the Travel failed and he stood (Whiterun's night guards never went home).
pub fn cell_location_on() -> bool {
    std::env::var("SK_CELL_LOCATION").map_or(true, |v| v != "0")
}

/// (r850) `SK_PATROL_LEAF_INPUTS` (default on): a Patrol's inputs are read through its leaf's parameter list in whatever tree it is
/// (sk-sim packages.rs `patrol_leaves`; AI.md 17.4), "Start At Nearest?" with them, and a streamed exterior's region has the place of
/// every reference its actors' packages go by (streamnpcs.rs `package_place_refs`). 0: as before: only a package whose template is Patrol
/// itself, its start at input 0 (the towns' guards, 000587DC, had none: they stood), and the nearest node never asked for.
pub fn patrol_leaf_inputs_on() -> bool {
    match PATROL_LEAF_INPUTS.load(std::sync::atomic::Ordering::Relaxed) {
        1 => false,
        2 => true,
        _ => std::env::var("SK_PATROL_LEAF_INPUTS").map_or(true, |v| v != "0"),
    }
}
static PATROL_LEAF_INPUTS: std::sync::atomic::AtomicU8 = std::sync::atomic::AtomicU8::new(0);
/// (tests) force `patrol_leaf_inputs_on` (None: the environment's).
pub fn set_patrol_leaf_inputs(v: Option<bool>) {
    PATROL_LEAF_INPUTS.store(match v { None => 0, Some(false) => 1, Some(true) => 2 }, std::sync::atomic::Ordering::Relaxed);
}

/// (r576) Does a Patrol package whose start is the actor's linked reference (PTDA type 3, 99 of the catalogue's 422 Patrol packages:
/// Olfina's WhiterunOlfinaPatrolWhiterun9x4 00092A36, the Whiterun and Riften guards' patrols) start at that link of the actor's own
/// placed reference (`SK_PATROL_LINKED_START=0`: no start, as before: the runner's Leaf::Unwired, "the NPC stands")? Default on.
pub fn patrol_linked_start_on() -> bool {
    match PATROL_LINKED_START.load(std::sync::atomic::Ordering::Relaxed) {
        1 => false,
        2 => true,
        _ => std::env::var("SK_PATROL_LINKED_START").map_or(true, |v| v != "0"),
    }
}
static PATROL_LINKED_START: std::sync::atomic::AtomicU8 = std::sync::atomic::AtomicU8::new(0);

/// (r578) Does the server walk a story actor no game reports, whose own Patrol applies (none of its alias packages does), to that
/// Patrol's start node, as the engine moves a low-process actor (docs/re/AI.md 22.1: `follow_virtual`, speed x elapsed along the path,
/// a load door's teleport crossed whole; the long catch-up hands a Patrol its start), through the load doors when the route is in
/// another space (`SK_PATROL_OTHER_SPACE`, default ON since r588; 0: off)? Arngeir after MQ206's MoveTo 0010C04B outside High
/// Hrothgar: his Patrol 00109501 starts inside (001094F7, 00087764). r588: on by default once leg 07's +2 (the MQ201Party guests'
/// GetActorValue, hidden by the off run's overwrite) was closed by story.rs `story_actor_values`: no replay count rises with it on.
pub fn patrol_other_space_on() -> bool {
    match PATROL_OTHER_SPACE.load(std::sync::atomic::Ordering::Relaxed) {
        1 => false,
        2 => true,
        _ => std::env::var("SK_PATROL_OTHER_SPACE").map_or(true, |v| v != "0"),
    }
}
static PATROL_OTHER_SPACE: std::sync::atomic::AtomicU8 = std::sync::atomic::AtomicU8::new(0);
/// (tests) force `patrol_other_space_on` (None: the environment's).
pub fn set_patrol_other_space(v: Option<bool>) {
    PATROL_OTHER_SPACE.store(match v { None => 0, Some(false) => 1, Some(true) => 2 }, std::sync::atomic::Ordering::Relaxed);
}
/// (tests) force `patrol_linked_start_on` (None: the environment's).
pub fn set_patrol_linked_start(v: Option<bool>) {
    PATROL_LINKED_START.store(match v { None => 0, Some(false) => 1, Some(true) => 2 }, std::sync::atomic::Ordering::Relaxed);
}

/// (r577) Do streamed exterior regions (simhost `Region::for_space`) walk on their space's navmesh (`SK_REGION_NAV=0`: no navmesh and
/// the brain's space 0, as before: every Travel / Patrol leg there "can't ask for a path" and the NPC stands)? Default on.
pub fn region_nav_on() -> bool {
    match REGION_NAV.load(std::sync::atomic::Ordering::Relaxed) {
        1 => false,
        2 => true,
        _ => std::env::var("SK_REGION_NAV").map_or(true, |v| v != "0"),
    }
}
static REGION_NAV: std::sync::atomic::AtomicU8 = std::sync::atomic::AtomicU8::new(0);
/// (tests) force `region_nav_on` (None: the environment's).
pub fn set_region_nav(v: Option<bool>) {
    REGION_NAV.store(match v { None => 0, Some(false) => 1, Some(true) => 2 }, std::sync::atomic::Ordering::Relaxed);
}

/// (r630, `SK_NAV_FLOOR`, default on; `0` off) An interior region's world takes the navmesh as its floor where the cell's collision
/// export has none near a navmesh triangle (phys.rs `CellWorld::with_nav_floor`): a stale export (High Hrothgar's of 10-27, built
/// before geometry.py 32dfd7b6, the west hall with no floor) never drops an NPC under the floor the game has. A cell whose collision
/// agrees with its navmesh is unchanged.
pub fn nav_floor_on() -> bool {
    std::env::var("SK_NAV_FLOOR").map_or(true, |v| v != "0")
}

/// (r922, `SK_INTERIOR_BANK_WALLS`, default on; `0` off) An interior with no `i-<cell>-col.npz` in the catalogue takes its walls,
/// its floor and its line of sight from the cell bank's cell (simhost.rs `interior_bank_world`, detect.rs `Live::want`). A cell
/// whose npz is there is unchanged: the developers' catalogue has one for every interior it has an export of.
pub fn bank_walls_on() -> bool {
    std::env::var("SK_INTERIOR_BANK_WALLS").map_or(true, |v| v != "0")
}

/// (r959, 22 Dec 2026, `SK_INTERIOR_BANK_FIRST`, default on; `0`: the npz always, as before) An interior whose `i-<cell>-col.npz` has walls the
/// game starts without (`export_has_absent_walls`) takes its walls, floor and line of sight from the cell bank, which leaves them out. Only the
/// developers' machines have npz files (prepare_data.py makes none). Origin: Act 1, Helgen's keep: the npz has the rubble that is off
/// until the ceiling comes down (0010AB21 and its siblings, children of 0010AB26), and the pool room's patrol (0004D367, 0004E1CD) stood
/// against it for good; on the bank's cell they walk round and round. Not every cell yet: High Hrothgar's staircase 00087785, which its npz
/// lacks, is 44 under the navmesh in the bank (`r630_arngeir_is_not_lost_under_high_hrothgars_floor_before_his_package`, bound 40).
pub fn bank_first_on() -> bool {
    static ENV: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    bank_walls_on() && BANK_FIRST.get().unwrap_or_else(|| *ENV.get_or_init(|| std::env::var("SK_INTERIOR_BANK_FIRST").map_or(true, |v| v != "0")))
}
thread_local! {
    static BANK_FIRST: std::cell::Cell<Option<bool>> = const { std::cell::Cell::new(None) };
}
/// (r959) Whether the cell export beside `col` (`<site>-refs.json`) has a static with collision that is off when the game starts.
pub fn export_has_absent_walls(col: &std::path::Path) -> bool {
    use sk_sim::colimport::{parse_json, Json};
    let refs = col.file_name().and_then(|n| n.to_str()).and_then(|n| n.strip_suffix("-col.npz")).map(|site| col.with_file_name(format!("{site}-refs.json")));
    let Some(refs) = refs.and_then(|p| std::fs::read_to_string(p).ok()).and_then(|t| parse_json(&t).ok()) else { return false };
    let absent = |r: &Json| {
        r.get("type").and_then(Json::str) == Some("STAT")
            && r.get("col_tris").and_then(Json::num).is_some_and(|n| n > 0.0)
            && matches!(r.get("on").and_then(|o| o.get("start")), Some(Json::Bool(false)))
    };
    // (r970, SK_SERVER_GATES) or a portcullis or raising bridge: the npz's triangles do not say whose they are, so it could never be opened
    let gate = |r: &Json| {
        let base = r.get("base").and_then(Json::str).and_then(|b| u32::from_str_radix(b, 16).ok());
        crate::regiongates::server_gates_on() && base.is_some_and(|b| crate::regiongates::OPEN_HOLDS_NOTHING_BASES.contains(&b))
    };
    refs.get("refs").and_then(Json::arr).unwrap_or(&[]).iter().any(|r| absent(r) || gate(r))
}
/// (r959) Tests: `SK_INTERIOR_BANK_FIRST` for this thread alone (None: the environment's).
pub fn set_bank_first(v: Option<bool>) {
    BANK_FIRST.set(v);
}

/// (r763, 12-16) `SK_BACKGROUND_BUILDS` (DEFAULT ON since 12-17, the coordinator's batch 446; "0" = off): the server's own builds leave its
/// tick thread. In game (build 021c0a2f, the combined A/B with it on): Helgen 368-380, 560-30 and 560-630 passed, 8 of 9 drills passed
/// (fight-armed-bandit fails with every single switch and at the defaults), and r789 traced the one failed section (485-550) to
/// SK_RUNTIME_RECORD_WINS, not to this switch (its region build began after MQ101 500 was set). r762 measured up to 1.3 s
/// of `sim_interiors` (and 0.4-0.95 s of `sim_npcs` / `sim_stream`) in one pass on the sim lane: every game sees the world freeze, and the
/// sim's 1% stall rule throws short passing runs out. With it on (out/reports/r763/NOTES.md has the measurements):
///   - a region's per-process constants are read once (simhost `loadout_catalog`, the assault catalogue, `running_flags`), not per region;
///   - an interior region's collision (its cell's `CellWorld` and the navmesh floor) is built on the region's build thread
///     (simhost `interior_parts_world`), so the tick's half is assembly only;
///   - a base's package lists come from packages.txt's one parse (sk-sim `ParsedText::packages_for`), not a pass of the whole text per
///     base on the tick (simhost `prepare_procedure`, `adopt`), and that one parse is made on a thread at the start (main.rs) and shared by
///     every copy of the text (sk-sim `set_parse_by_content`);
///   - the interiors' set-up (the navmesh store, the world index's own copy with its side files, its cells) is built on the world index's
///     thread (storyactors `Procedures::take_interiors_prep`), not in the pass that first sees the index;
///   - the stream's world of a space's loaded cells is built on a thread and put in by the first pass that sees it done (worldstream.rs,
///     sk-sim `Streamer::set_deferred_worlds`): until then the space keeps the world it had, as it does while its cells load.
/// Every background build is seen finished through the journal (`journal::ready`): a replay lands it on the same pass. Nothing is handed to a
/// game while a build runs. Off (`SK_BACKGROUND_BUILDS=0`): every build in its pass, as before.
pub fn background_builds_on() -> bool {
    match BACKGROUND_BUILDS.load(std::sync::atomic::Ordering::Relaxed) {
        1 => false,
        2 => true,
        _ => std::env::var("SK_BACKGROUND_BUILDS").map_or(true, |v| v != "0"),
    }
}
static BACKGROUND_BUILDS: std::sync::atomic::AtomicU8 = std::sync::atomic::AtomicU8::new(0);
/// (r952) `SK_SIGHT_READY` (default on; `0`: off): when an interior's region starts building on its thread, the cell bank's cell gets its
/// colliders built on another. The fights' sight and arena (createdfoes.rs `Sight`, fights.rs `arena`) stand on that cell, not on the
/// region's own export, and the first of them built it in the pass that first saw a foe: 510 ms of one pass inside Bleak Falls Barrow
/// (0371DE) on the quiet game PC, every character frozen on every screen. The colliders are the same whoever builds them; a pass that asks
/// before they are done builds them itself, as before.
pub fn sight_ready_on() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var("SK_SIGHT_READY").map_or(true, |v| v.trim() != "0"))
}

/// (r763) Tests: `SK_BACKGROUND_BUILDS` for this process (None: the environment's).
pub fn set_background_builds(v: Option<bool>) {
    BACKGROUND_BUILDS.store(match v { None => 0, Some(false) => 1, Some(true) => 2 }, std::sync::atomic::Ordering::Relaxed);
}

/// (r640) `SK_HANDOVER_TREE` (default on; `0` off: the hand-over judges the package's first procedure name only, as before): the region
/// takes an actor only when the procedure tree its runner will run reaches leaves it has, through conditions it decides
/// (simhost `tree_runs`); else the actor stays its game's with the node and the reason.
pub fn handover_tree_on() -> bool {
    match HANDOVER_TREE.load(std::sync::atomic::Ordering::Relaxed) {
        1 => false,
        2 => true,
        _ => std::env::var("SK_HANDOVER_TREE").map_or(true, |v| v != "0"),
    }
}
static HANDOVER_TREE: std::sync::atomic::AtomicU8 = std::sync::atomic::AtomicU8::new(0);
/// (r640) Tests: `SK_HANDOVER_TREE` for this process (None: the environment's).
pub fn set_handover_tree(v: Option<bool>) {
    HANDOVER_TREE.store(match v { None => 0, Some(false) => 1, Some(true) => 2 }, std::sync::atomic::Ordering::Relaxed);
}

pub fn region_handover_on() -> bool {
    std::env::var("SK_REGION_HANDOVER").map_or(true, |v| v != "0")
}

/// (r722) The interiors' world index takes each furniture's MNAM (bits 0-23 its enabled markers,
/// the only ones the engine's free-marker search tries: docs/re/AI.md 4.3.2) from `furn_mnam.txt` beside the activate-parents file (the
/// live server's --activate-parents or its default, `set_activate_parents`; SK_ACTIVATE_PARENTS headless): its `FM` lines, written by
/// tools/re/world_export.py --fm-only. The gym extracts it into each build's folder beside activate_parents.txt (gym.sh); a line of
/// world.txt's own wins. Not in the activate-parents file itself: that file's bytes are the data guard's (catalog_manifest.json). The
/// shared world.txt of 2026-11-04 has no FM lines: without this every furniture has no enabled marker on the server, and no region Sit /
/// Sleep / Sandbox seat is ever entered. (`SK_FURN_MNAM`, r722, productionized by r760: on with SK_PACKAGE_OWN_TREE in stall-mq103-30-claw's
/// PASS on build 431, batch-1213-2216/99a037c8, the barrow's draugr in their alcoves and Arvel in his web as the server's puppets, and in
/// legs 03 (433), 06 (435) and 13 (433) passing in full; its own scene greybeard-in-region failed both ways on a check window r759 fixed.
/// Its off path, the index without the file, is gone; a machine with no furn_mnam.txt (this Mac's proof inputs) reads none, as before.)

static ACTIVATE_PARENTS: std::sync::OnceLock<String> = std::sync::OnceLock::new();

/// (r722) The live server's activate-parents file (main.rs: --activate-parents, else its default): `SK_FURN_MNAM` reads the
/// `furn_mnam.txt` beside it. Set once, at the story's load.
pub fn set_activate_parents(path: &str) {
    let _ = ACTIVATE_PARENTS.set(path.to_string());
}

/// (r722) The file `SK_FURN_MNAM` reads: `furn_mnam.txt` beside the live server's activate-parents file (`set_activate_parents`), else
/// beside SK_ACTIVATE_PARENTS. None: no activate-parents file is named.
pub fn furn_mnam_path() -> Option<std::path::PathBuf> {
    let ap = ACTIVATE_PARENTS.get().cloned().filter(|p| !p.is_empty()).or_else(|| std::env::var("SK_ACTIVATE_PARENTS").ok().filter(|p| !p.is_empty()))?;
    Some(std::path::Path::new(&ap).with_file_name("furn_mnam.txt"))
}

/// (r1126, 12-29) `SK_FURN_FILE_FIRST` (default on; 0: off): the server names its activate-parents file, and so the furn_mnam.txt beside it,
/// before the streamed exteriors' data is built on its thread. Off: only the story's load named it, which comes after that thread has
/// started, so on a live server (the gym names the file on the command line, never in the environment, as the proofs do) the exteriors never
/// had the file: no interaction keyword outdoors, `Region::may_use` true for everyone, and the server sent Riverwood's chicken 001066DF and
/// the rabbits to people's furniture on every screen (leg 01, batch-1229-1046_38d6ce33: 91-95 refused idles a game).
pub fn furn_file_first_on() -> bool {
    std::env::var("SK_FURN_FILE_FIRST").map_or(true, |v| v.trim() != "0") // (r1126, 12-29) default on; 0: off
}

/// Can a region run this procedure? `furniture`: the region has furniture markers (a Sit / Sleep needs a seat it can place).
pub fn region_runs(procedure: &Result<String, String>, furniture: bool) -> Result<(), String> {
    match procedure {
        Ok(p) if matches!(p.as_str(), "Sit" | "Sleep") && !furniture => Err(format!("its package's procedure {p}: the region has no furniture markers")),
        Ok(p) if p == "Wait" && !wait_leaf_on() => Err("its package's procedure Wait (SK_WAIT_LEAF=0: the runner's Wait leaf is off)".into()),
        Ok(p) if p == "Patrol" && !patrol_leaf_on() => Err("its package's procedure Patrol (SK_PATROL_LEAF=0: the runner's Patrol leaf is off)".into()),
        Ok(p) if p == "Eat" && !eat_leaf_on() => Err("its package's procedure Eat (SK_EAT_LEAF=0: the runner's Eat leaf is off)".into()),
        Ok(p) if p == "UseWeapon" && use_weapon_leaf_on() => Ok(()), // (r869, AI.md 17.9)
        Ok(p) if p == "HoldPosition" && !hold_leaf_on() => Err("its package's procedure HoldPosition (the region's runner has no leaf for it)".into()),
        Ok(p) if p == "Guard" && !guard_leaf_on() => Err("its package's procedure Guard (the region's runner has no leaf for it)".into()),
        Ok(p) if p == "Escort" && escort_leaf_on() => Ok(()), // (r757: runner.rs' Escort leaf, AI.md 17.7 / 25.1)
        Ok(p) if STORY_PROCEDURES.contains(&p.as_str()) && story_leaves_on() => Ok(()), // (r850)
        Ok(p) if REGION_PROCEDURES.contains(&p.as_str()) => Ok(()),
        Ok(p) => Err(format!("its package's procedure {p} (the region's runner has no leaf for it)")),
        Err(why) if why.starts_with("its tree ") => Err(why.clone()), // (r640: simhost tree_runs, the node and the reason)
        Err(why) => Err(format!("its package cannot be decided: {why}")),
    }
}

/// (mq-run round 278) The one rule for a region (an interior's, or a streamed exterior's: streamnpcs) taking a running quest's alias
/// actor: never while a story hold is on it (a puppet's walk / wait / seat, a scene phase, a forced place: the story's place wins), and
/// only when the region runs its package's procedure (`region_runs`). `furniture`: the region has furniture markers.
pub fn region_takes_alias(held: bool, procedure: &Result<String, String>, furniture: bool) -> Result<(), String> {
    if held {
        return Err("a story hold is on it (the story's place wins)".into());
    }
    region_runs(procedure, furniture)
}

/// (r731; behind `SK_ALIAS_SERVER_RUN` until r736, the only path since: proven in the game on 13-14 Dec, the Dragonstone step on
/// dev/r733 and leg 03 to MQ103 180, the server running the boss) A running quest's alias actor in an interior a party member is in is
/// offered to that interior's region wherever it stands in the cell, as the interior's other NPCs are (round 369's residents), not only within
/// `storyactors::NEAR` of a member. The engine loads an interior whole, so every game in it reports such an actor and, with no server
/// driver holding it, its first report claims it (main.rs's NPC batch): the census's catch-all "a running quest's alias (the story's
/// scenes drive it; the owner's engine runs its packages)" (`npc_run_class`: its procedure never asked, beyond every member's NEAR). Leg 03
/// (gym batch-1213-2003/6a75c5e0, dev/r729): Bleak Falls Sanctum's boss 0009BCD6 (MQ103 alias 52, the Dragonstone In him) was game-run
/// from the party's entry, 14,300 from his sarcophagus, for about 3 minutes, until a member came within 10,240 and the region took him.
/// The region runs his packages (his alias stack first, then his own list: ambushSleepPackage in his sarcophagus 000480B7 until the
/// word wall's 000493B7 wakes him, masterAmbushScript's Variable01 and Aggression read from the story by the region's next package pass)
/// from the first second, and a story scene still takes the actor when its package action names it (the region's story hold).
/// What stays a game's under it, named by the census (the shrinking list): a procedure no region runs (Escort, Follow, UseIdleMarker ...:
/// `region_runs`), a seat the runner's walk never finishes (`seat_refusal`), the cap (MAX_ACTORS), an exterior beyond NEAR (a game loads
/// only its grid there, which NEAR covers). (Round 273's offer within NEAR only, the old path, is gone with the switch.)
///
/// How a running quest's alias actor at `pos` in `space` stands to the party for the regions' offer (main.rs `tick_interiors_live`, the
/// replay's `tick_interiors`): `Near` with a member within `storyactors::NEAR` of it in its space (round 273's offer: the census and the
/// drivers count only these); `InCell` with only a member elsewhere in the same interior (offered too: `alias_reach`); `Away` otherwise.
/// `interior`: the space is an interior cell (the story's `space_is_exterior` false).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AliasReach {
    Near,
    InCell,
    Away,
}

/// (r731) Hold a game's first claim of an actor (main.rs's NPC batch)? A game's report can come before the region's
/// next pass (once a second) takes the actor, and the first report claims it: its engine would run it until then, and the census would
/// say the class once more. So a first claim (`first_claim`: no game owns it) of a running quest's alias actor the
/// story has in that interior (`alias`: its region is offered it there; one the story has elsewhere never is, so it is not held) reported
/// in an interior (`interior`) the reporter's player stands in (`reporter_in_space`), whose region is there or being
/// built (`region_coming`) and has not refused it (`refused`: its refusal is said, interiors.rs `refusal_of`), is held: no game owns it,
/// the report is not relayed, until the region takes it (then the server's: the batch's first rule tells the game it is a puppet) or
/// refuses it (then the claim is granted, the census naming why). `held_since`: when this actor's first claim was first held. Past
/// `streamnpcs::REGION_HOLD_S` it is granted as before (`Expired`, said once). r637's rule for a streamed exterior, for one actor.
#[allow(clippy::too_many_arguments)]
pub fn hold_alias_claim(first_claim: bool, alias: bool, interior: bool, reporter_in_space: bool, region_coming: bool, refused: bool, held_since: Option<f64>, now: f64) -> crate::streamnpcs::RegionHold {
    use crate::streamnpcs::RegionHold;
    if !first_claim || !alias || !interior || !reporter_in_space || !region_coming || refused {
        return RegionHold::No;
    }
    match held_since {
        Some(t) if now - t >= crate::streamnpcs::REGION_HOLD_S => RegionHold::Expired,
        _ => RegionHold::Hold,
    }
}

/// (r731) `AliasReach` for an actor at `pos` in `space` (`interior`: an interior cell): a member within NEAR, else one anywhere in the
/// same interior, else away.
pub fn alias_reach(party: &[(u32, [f32; 3])], space: u32, pos: [f32; 3], interior: bool) -> AliasReach {
    let near = crate::storyactors::NEAR;
    if party.iter().any(|&(ps, pp)| ps == space && ((pp[0] - pos[0]).powi(2) + (pp[1] - pos[1]).powi(2)).sqrt() <= near) {
        return AliasReach::Near;
    }
    if interior && space != 0 && party.iter().any(|&(ps, _)| ps == space) {
        return AliasReach::InCell;
    }
    AliasReach::Away
}

/// (r869) `SK_EXT_LOADED_CELLS` (default on; 0: off): an exterior alias actor is offered to the exterior's region wherever it stands in a
/// cell a party member's game has loaded, not only within `storyactors::NEAR` of a member. The engine's rule (docs/re/AI.md 19,
/// `FUN_1405ECA20`): an actor in a loaded cell runs (high process in the player's attached grid, middle-high / middle-low in a loaded one
/// beyond it); only one outside every loaded cell is low process. A game holds the uGridsToLoad 5 x 5 square round its centre cell, and
/// its centre lags the player's cell by at most one (AI.md 25.5, `TES::UpdateGridForPosition`), so the cells a game may hold are always
/// inside the 7 x 7 square round the player's own cell (`EXT_LOADED_HALF`): never too little. Leg 00 (section-00-mq101-560-30, r868):
/// Elenwen 000198BC (MQ101 alias 9) stood in Helgen 5,000 beyond NEAR of the party at the keep's exit, in their games' grid, so their
/// engines ran her; the story let her go and no region was offered her: held standing. Off: NEAR only, as before (r731).
pub fn ext_loaded_cells_on() -> bool {
    std::env::var("SK_EXT_LOADED_CELLS").map_or(true, |v| v != "0")
}

/// (r869) Half the side of the square of exterior cells round a player's cell that its game may hold (AI.md 25.5: 7 x 7).
pub const EXT_LOADED_HALF: i32 = 3;

/// (r869) Is the exterior position `pos` in a cell a party member in `space` may have loaded (`EXT_LOADED_HALF` cells of the member's own,
/// each 4096 units)?
pub fn in_loaded_cell(party: &[(u32, [f32; 3])], space: u32, pos: [f32; 3]) -> bool {
    let cell = |v: f32| (v / 4096.0).floor() as i32;
    space != 0 && party.iter().any(|&(ps, pp)| ps == space && (cell(pp[0]) - cell(pos[0])).abs() <= EXT_LOADED_HALF && (cell(pp[1]) - cell(pos[1])).abs() <= EXT_LOADED_HALF)
}

/// (r869) `alias_reach` for the regions' offer: an exterior actor beyond NEAR in a member's loaded cell (`in_loaded_cell`) is `InCell`
/// with `SK_EXT_LOADED_CELLS` on, as one anywhere in a member's interior is (the engine runs both).
pub fn offer_reach(party: &[(u32, [f32; 3])], space: u32, pos: [f32; 3], interior: bool) -> AliasReach {
    match alias_reach(party, space, pos, interior) {
        AliasReach::Away if !interior && ext_loaded_cells_on() && in_loaded_cell(party, space, pos) => AliasReach::InCell,
        r => r,
    }
}

/// (mq-run round 369) `SK_REGION_RESIDENTS` (default on; 0 is the off switch): an interior's region is offered every NPC of its
/// interior -- the references placed there and those the games report there -- not only the running quests' alias actors.
pub fn region_residents_on() -> bool {
    std::env::var("SK_REGION_RESIDENTS").map_or(true, |v| v != "0")
}

/// (mq-run round 369) The rule for a region taking an NPC of its interior no running quest's alias holds: never a temporary reference
/// (FF......: a summon or a spawn is its maker's game's, npc-authority.md "followers/pets"), never a disabled one (no game shows it),
/// and only when the region runs the procedure of the package the engine's selection gives it from its own list (`region_runs`: a
/// follower's Follow, an Escort stay their game's).
pub fn region_takes_resident(form: u32, enabled: bool, procedure: &Result<String, String>, furniture: bool) -> Result<(), String> {
    if form >= 0xFF00_0000 {
        return Err("a temporary reference (a summon or a spawn: its maker's game keeps it)".into());
    }
    if !enabled {
        return Err("it is disabled".into());
    }
    // (r757) a resident's Escort (no running quest's alias on it) was left to its game; (r850) no game runs a character: the region's too
    if escort_leaf_on() && !story_leaves_on() && matches!(procedure, Ok(p) if p == "Escort") {
        return Err("its package's procedure Escort: a resident's escort stays its game's (the region takes only a running quest's alias on one, r757)".into());
    }
    region_runs(procedure, furniture)
}

/// (mq-run round 369) An interior's NPC offered to its region: what `Interiors::drive` takes.
pub struct Offer {
    pub actor: u32,
    pub base: u32,
    pub place: (u32, [f32; 3]),
    pub procedure: Result<String, String>,
}

/// (mq-run round 278) `SK_EXTERIOR_HANDOVER`: the streamed exteriors' regions take a quest-alias actor by `region_takes_alias`
/// (default off: they skip every alias actor, as before).
pub fn exterior_handover_on() -> bool {
    std::env::var("SK_EXTERIOR_HANDOVER").is_ok_and(|v| v == "1")
}

/// (r628) `SK_EXTERIOR_ALIAS_REGIONS` (default on; 0: off, as before): a running quest's alias actor near the party in an exterior
/// (a worldspace) is run by a region the interiors keep for that space, by the interiors' own rule (`drive`: a story hold or a scene
/// holds it -> the story's; a fight -> the fight's; else the region runs its package, its alias packages first), never handed to a game.
/// Before, `drive` answered every exterior alias actor "its space has no interior region (an exterior: streamnpcs' regions skip alias
/// actors)": the skip is stream-npcs' original scope (round 140s: "a running quest's alias holds it (the story's)"), and round 278's
/// `SK_EXTERIOR_HANDOVER` (streamnpcs' own regions adopting them) stayed off "until a live or headless exterior run shows it": no real
/// case excluded them. Build 413's leg 14 (r625): Odahviing 00045921 on Dragonsreach's porch, game-run "as a running quest's alias", was
/// flown off by the first claimer's engine. The leg replays' largest game-run class (14 of 34 on legs 04, 07, 13).
pub fn exterior_alias_regions_on() -> bool {
    match EXTERIOR_ALIAS_REGIONS.load(std::sync::atomic::Ordering::Relaxed) {
        1 => false,
        2 => true,
        _ => std::env::var("SK_EXTERIOR_ALIAS_REGIONS").map_or(true, |v| v != "0"),
    }
}
static EXTERIOR_ALIAS_REGIONS: std::sync::atomic::AtomicU8 = std::sync::atomic::AtomicU8::new(0);
/// (tests) force `exterior_alias_regions_on` (None: the environment's).
pub fn set_exterior_alias_regions(v: Option<bool>) {
    EXTERIOR_ALIAS_REGIONS.store(match v { None => 0, Some(false) => 1, Some(true) => 2 }, std::sync::atomic::Ordering::Relaxed);
}

/// (r628b) `SK_REGION_DOOR_CROSSING` (default on; 0: off, r628's first cut): an exterior alias region's navmesh window holds the load
/// doors and the meshes on both sides of each door its actors' Travel routes take (`ext_window`), a package Location in another space is
/// reached through them, and an actor at a door is taken through it (`Interiors::cross`). The case: Irileth 0001A69C at MQ104 45-46
/// stands outside Whiterun's gate in Whiterun's worldspace 0001A26F (cell 0001A27A, grid (5,-2): Tamriel has no navmesh there), and her
/// alias Travel MQ104IrilethFortTravel1 0005C9E7 goes to 0005C9E4 in Tamriel: off, her region had no place for the marker and no door.
pub fn region_door_crossing_on() -> bool {
    match REGION_DOOR_CROSSING.load(std::sync::atomic::Ordering::Relaxed) {
        1 => false,
        2 => true,
        _ => std::env::var("SK_REGION_DOOR_CROSSING").map_or(true, |v| v != "0"),
    }
}
static REGION_DOOR_CROSSING: std::sync::atomic::AtomicU8 = std::sync::atomic::AtomicU8::new(0);
/// (tests) force `region_door_crossing_on` (None: the environment's).
pub fn set_region_door_crossing(v: Option<bool>) {
    REGION_DOOR_CROSSING.store(match v { None => 0, Some(false) => 1, Some(true) => 2 }, std::sync::atomic::Ordering::Relaxed);
}

/// (r1090, 12-27) `SK_FIGHT_HANDOVER` (default on; 0: off, as before): the interiors' pass runs in the tick a fight lets an NPC go alive, and its
/// region takes it where the fight left it. Off, the NPC waited for the pass's next once-a-second turn, KEPT standing with no server
/// driver on every screen: Ustengrav's skeletons and draugr, section 05c's sims at 7b4722536 and 1da67ce78, 1.0 to 1.8 s each (that turn's
/// 0 to 1 s, and one second more for `SK_RESIDENT_FACTS_FIRST`'s fault). The mirror of norun.rs `SK_LET_GO_HANDOVER` (the story actors').
pub fn fight_handover_on() -> bool {
    std::env::var("SK_FIGHT_HANDOVER").map_or(true, |v| v.trim() != "0") // (r1090, 12-27) default on; 0: off
}

/// (r1090, 12-27) `SK_RESIDENT_FACTS_FIRST` (default on; 0: off, as before): an interior's resident is judged on the story's facts about itself
/// (`Interiors::resident_facts`). Off, its first offer was refused ("its package cannot be decided: the conditions read what the server
/// doesn't know: GetActorValue: actor values") though the story has the value: the region had not asked for it, and asked only after the
/// refusal; the next pass, a second later, took it. The same runs; each time a fight handed one back, and at the first entry. The streamed
/// exteriors had this fault and lost it in r849 (streamnpcs.rs, "the facts THESE actors' own packages read").
pub fn resident_facts_first_on() -> bool {
    std::env::var("SK_RESIDENT_FACTS_FIRST").map_or(true, |v| v.trim() != "0") // (r1090, 12-27) default on; 0: off
}

/// (r807, 12-17) `SK_HAND_STORY_ONCE=1`: `Interiors::hand_story` (once a second) reads every actor's alias packages once, from one read of
/// the running quests and the playing scenes' cast (`Story::alias_packages_of`). Off (=0): `Story::alias_packages` four times
/// an actor, each reading every running quest (113 in Helgen at MQ101 160) and every playing scene's cast: 100-420 ms of every second's
/// pass on the PC's sim lane in Helgen's yard (`interiors_hand_story`), the section's sim runs thrown out by the 1% stall rule. The
/// packages are the same either way (the story is read only there).
/// On by default since 12-17 (batch 449; =0 off): its in-game proof, dev/r807 with the S2 switches (batch-1217-1401/0ca239e3): helgen-release-after-load, host-puppet-helgen-release, nav-helgen-keep, stall-mq101-368-soldiers and stall-mq101-485-activate 5/5 PASS with it on, the servers' stalls 7 + 3 (longest 972 ms).
pub fn hand_story_once_on() -> bool {
    match HAND_STORY_ONCE.load(std::sync::atomic::Ordering::Relaxed) {
        1 => false,
        2 => true,
        _ => std::env::var("SK_HAND_STORY_ONCE").map_or(true, |v| v != "0"), // (on by default since batch 449, =0 off: the doc line above)
    }
}
static HAND_STORY_ONCE: std::sync::atomic::AtomicU8 = std::sync::atomic::AtomicU8::new(0);
/// (r807) Tests: `SK_HAND_STORY_ONCE` for this process (None: the environment's).
pub fn set_hand_story_once(v: Option<bool>) {
    HAND_STORY_ONCE.store(match v { None => 0, Some(false) => 1, Some(true) => 2 }, std::sync::atomic::Ordering::Relaxed);
}

/// (r628b) `SK_EXTERIOR_ALIAS_COLLISION` (default on since r968; 0: off): an exterior alias region walks its actors on the cell bank's
/// collision (the same baked cells the streamed exteriors' regions build their world from, worldstream.rs `build_world`): the 5 x 5 grid
/// cells round each actor it drives, rebuilt when one changes grid cell. The engine stands an actor on its cells' collision (the character
/// controller), never on the navmesh, which is only what it plans its path over. Off, she walks at the navmesh's height: MQ106's Delphine
/// up to 69 over the ground where one navmesh triangle spans a dip at (140619, 12651) (r959, r965), Irileth 24 under the road's top.
/// The live server builds the cells off its tick thread (`background_builds_on`; 45-1700 ms of one pass before): until they are in, the
/// actors walk on the navmesh's height as with the switch off, then stand on the collision (simhost `stand_on_collision`). Where the bank
/// has nothing under a body the navmesh is still its ground (`exterior_alias_ground_on`).
pub fn exterior_alias_collision_on() -> bool {
    match EXTERIOR_ALIAS_COLLISION.load(std::sync::atomic::Ordering::Relaxed) {
        1 => false,
        2 => true,
        // (r968, 12-23) default on; `0`: the navmesh's height is an exterior alias walker's ground, no collision loaded.
        _ => std::env::var("SK_EXTERIOR_ALIAS_COLLISION").map_or(true, |v| v != "0"),
    }
}
static EXTERIOR_ALIAS_COLLISION: std::sync::atomic::AtomicU8 = std::sync::atomic::AtomicU8::new(0);
/// (tests) force `exterior_alias_collision_on` (None: the environment's).
pub fn set_exterior_alias_collision(v: Option<bool>) {
    EXTERIOR_ALIAS_COLLISION.store(match v { None => 0, Some(false) => 1, Some(true) => 2 }, std::sync::atomic::Ordering::Relaxed);
}
/// (r972, 23 Dec 2026, `SK_EXTERIOR_STORY_STATICS`, default on; 0: the plugin's placing) An exterior alias region's collision leaves out what the
/// story has disabled or raised. Origin: leg 00 in Helgen, on the real ground: Ingrid 000AAF9A stood 363 s at 0008C173, Gunnar 000AAF96
/// 403 s at the west gate 000AA7C8, both walls the bank holds from the plugin whatever the story did.
pub fn exterior_story_statics_on() -> bool {
    match EXTERIOR_STORY_STATICS.load(std::sync::atomic::Ordering::Relaxed) {
        1 => false,
        2 => true,
        _ => std::env::var("SK_EXTERIOR_STORY_STATICS").map_or(true, |v| v != "0"),
    }
}
static EXTERIOR_STORY_STATICS: std::sync::atomic::AtomicU8 = std::sync::atomic::AtomicU8::new(0);
/// (r977, tests) force `exterior_story_statics_on` (None: the environment's).
pub fn set_exterior_story_statics(v: Option<bool>) {
    EXTERIOR_STORY_STATICS.store(match v { None => 0, Some(false) => 1, Some(true) => 2 }, std::sync::atomic::Ordering::Relaxed);
}

/// (r968, 12-23) The worldspaces whose exterior alias walkers do NOT stand on the real ground yet: they keep the navmesh's height, as with
/// `SK_EXTERIOR_ALIAS_COLLISION=0`. A stand-in, not a rule of the game. Sovngarde 0002EE41: MQ305's Tsun 0004F829 stood ~36 s at the lip
/// of rock 000EAF2B at (63602, 83147, 7884) (tests/r716_travel_to_radius.rs is red without this entry). sk-sim charproxy `is_step` casts
/// its ray against all collision, where the game casts against the contact's own shape (its doc says so), so ground rising behind a low lip
/// makes the lip a wall. The entry goes when that step test is ported; the list only goes down (`r968_real_ground_not_yet_only_goes_down`).
/// (r972) With the ported step test (sk-sim `SK_STEP_OWN_SHAPE`=1, default off) the list is not used: r716 is green without it.
pub const REAL_GROUND_NOT_YET: &[u32] = &[0x0002_EE41];

/// (r968) How far over its navmesh place an adopted actor's collision floor is looked for (units): as far as sk-sim nav::ground counts
/// a surface as the body's ground (`COLLISION_DEPTH`); under it, `ADOPT_GROUND`.
const FLOOR_LIFT: f32 = sk_sim::nav::ground::COLLISION_DEPTH;

/// (r968) An exterior region's collision being built off the tick thread: its grid cells, and the world of those the bank has.
type ExtCollisionJob = (BTreeSet<(i32, i32)>, std::thread::JoinHandle<Option<sk_sim::phys::CellWorld>>);

/// (r968) The bank's `cells` of worldspace `space` as one world. None: the bank has none of them.
fn ext_cells_world(bank: &sk_sim::cellbank::Bank, space: u32, cells: &BTreeSet<(i32, i32)>) -> Option<sk_sim::phys::CellWorld> {
    let cells: Vec<_> = cells.iter().filter_map(|&(x, y)| bank.get(&sk_sim::cellbank::CellKey { world: space, x, y })).collect();
    if cells.is_empty() {
        return None;
    }
    sk_sim::phys::CellWorld::from_cells_phase(&cells, sk_sim::cellbank::PHASE_START).ok()
}

/// (r632) `SK_EXTERIOR_ALIAS_GROUND` (default on; 0: off, r628's open world): an exterior alias region's world has ground. Where its
/// collision (the bank's cells, `exterior_alias_collision_on`) has nothing under a body (with the collision off: everywhere), the
/// navmesh window's triangle under it is its ground (sk-sim nav::ground `NavGround`): an actor the server walks outdoors keeps to the
/// terrain along its whole route, and one standing stands on it. Off, Irileth walked from Whiterun's gate (z -3595 at the door's far
/// side) 19 km to the watchtower's marker (z -5440) at -3595 all the way (r632's diagnostic: the navmesh had a triangle under her at
/// every sample, within 32 units of the bank's collision height). The games show the height the server sends (kNpcBatch).
pub fn exterior_alias_ground_on() -> bool {
    match EXTERIOR_ALIAS_GROUND.load(std::sync::atomic::Ordering::Relaxed) {
        1 => false,
        2 => true,
        _ => std::env::var("SK_EXTERIOR_ALIAS_GROUND").map_or(true, |v| v != "0"),
    }
}
static EXTERIOR_ALIAS_GROUND: std::sync::atomic::AtomicU8 = std::sync::atomic::AtomicU8::new(0);
/// (tests) force `exterior_alias_ground_on` (None: the environment's).
pub fn set_exterior_alias_ground(v: Option<bool>) {
    EXTERIOR_ALIAS_GROUND.store(match v { None => 0, Some(false) => 1, Some(true) => 2 }, std::sync::atomic::Ordering::Relaxed);
}

/// (r628) An exterior alias region's navmesh window for its `actors` (form, position in `space`): per actor, the box round it and the
/// places its packages lead to (`targets`, within EXT_REACH), 2 grid cells wider; (r628b) a place in another space adds the load doors of
/// the route there (sk-sim route.rs `door_chain_in`, the engine's door search: AI.md 7.2) and the box on each side of each door (an
/// interior on the way: its cell's meshes whole). Returns ((worldspace, grid x, grid y) cells, interior cells).
/// (r809, 12-17) `SK_EXT_WINDOW_MEMO` (default on since r933, 21 Dec: the same drivers, navmesh and places, tests/r809_start_stalls.rs; 0: off): `ext_window`'s door chains (a target in another space: the doors on its way)
/// are kept (`Interiors::chain_memo`) instead of searched again for every actor the region drives at each adoption. The first sync after
/// the world index came in (section-00-mq101-160-180 at +16.0 s on the PC's workbench, r807 try 2: `interiors_drive` 992 ms) offered
/// MQ101's alias actors near the party at once; each one's `drive` built the window over every actor already driven, each with a
/// `door_chain_in` search (a pass over every load door of the store for each space it expands), so N adoptions ran N(N+1)/2 searches
/// (16 actors: 136; 30: 465). A chain is a function of (from space, from place, to space) and the store's doors (fixed), so a kept chain
/// is the one the search would find: the same window, the same regions, the same world on every screen.
pub fn ext_window_memo_on() -> bool {
    match EXT_WINDOW_MEMO.load(std::sync::atomic::Ordering::Relaxed) {
        1 => false,
        2 => true,
        _ => std::env::var("SK_EXT_WINDOW_MEMO").map_or(true, |v| v != "0"), // (r809, 12-17; on since r933) SK_EXT_WINDOW_MEMO: the window's door chains kept; default on, =0 off
    }
}
static EXT_WINDOW_MEMO: std::sync::atomic::AtomicU8 = std::sync::atomic::AtomicU8::new(0);
/// (tests) force `ext_window_memo_on` (None: the environment's).
pub fn set_ext_window_memo(v: Option<bool>) {
    EXT_WINDOW_MEMO.store(match v { None => 0, Some(false) => 1, Some(true) => 2 }, std::sync::atomic::Ordering::Relaxed);
}

/// (r809, 12-17) `SK_NAV_WINDOW_REUSE` (default on since r933, 21 Dec: the same drivers, navmesh and places, tests/r809_start_stalls.rs; 0: off): when an exterior alias region's navmesh window changes (simhost
/// `set_nav_window`), the meshes it held already are kept and only the new ones are read from the store. Helgen's window at MQ101 160
/// holds ~6,400 meshes (a target's door chain spans the box) and the store's cache 512 (`installed_nav`), so each of the first
/// adoption's window changes read and parsed every mesh again from all.sknav (r809's test: 3 changes, most of the drives' remaining
/// cost with `SK_EXT_WINDOW_MEMO`). A mesh is the store's parse of its record either way: the same window, the same routes.
pub fn nav_window_reuse_on() -> bool {
    match NAV_WINDOW_REUSE.load(std::sync::atomic::Ordering::Relaxed) {
        1 => false,
        2 => true,
        _ => std::env::var("SK_NAV_WINDOW_REUSE").map_or(true, |v| v != "0"), // (r809, 12-17; on since r933) SK_NAV_WINDOW_REUSE: a window's meshes kept across its changes; default on, =0 off
    }
}
static NAV_WINDOW_REUSE: std::sync::atomic::AtomicU8 = std::sync::atomic::AtomicU8::new(0);
/// (tests) force `nav_window_reuse_on` (None: the environment's).
pub fn set_nav_window_reuse(v: Option<bool>) {
    NAV_WINDOW_REUSE.store(match v { None => 0, Some(false) => 1, Some(true) => 2 }, std::sync::atomic::Ordering::Relaxed);
}

/// (r993, 12-24) `SK_NAV_RENAMES_WALKS` (default on; 0: off, as before): when a region's navmesh first brings the worlds' names (simhost
/// `set_nav_window`: Tamriel 0000003C is 00000D74 from then), the places its actors' packages were given before it (a Travel's Location, a
/// Patrol's walk, a Sandbox's Location) take the new name with the region. Origin: the streamed exterior's region adopts its actors
/// as its cells come in, the navmesh store comes with the world index, a thread's work: on a machine under load the actors were first, kept
/// a goal in space 0000003C while they stood in 00000D74, no load doors join the two, and every path they asked failed for as long
/// as the package ran (the three wisps 00108FD3..5, MQ101's Hadvar 0002BFA2 and others: they stood still on every screen).
pub fn nav_renames_walks_on() -> bool {
    NAV_RENAMES_WALKS_HERE.with(|c| c.get()).unwrap_or_else(|| std::env::var("SK_NAV_RENAMES_WALKS").map_or(true, |v| v != "0")) // (r993, 12-24) default on, =0 off
}
thread_local! {
    static NAV_RENAMES_WALKS_HERE: std::cell::Cell<Option<bool>> = const { std::cell::Cell::new(None) };
}
/// (r993) Tests: `SK_NAV_RENAMES_WALKS` on this thread (None: the environment's).
pub fn set_nav_renames_walks_here(v: Option<bool>) {
    NAV_RENAMES_WALKS_HERE.with(|c| c.set(v));
}

/// (r817, 12-17) `SK_REGION_CLOCK_NOW` (on by default since batch 449, =0 off): a region the interiors make (an interior cell's, or an exterior alias
/// region's: `sync`) starts its clock at the server's present at its first `advance` (simhost `Region::start_clock_at`), instead of at
/// tick 0. Off (as before), a region opened T s into the server's run replays T s of its NPCs in catch-up passes of 108 ticks
/// (simhost `advance`): Helgen Keep opened at 149 s ran 75 of them, the burst of 200-500 ms `npcs_advance` passes on the PC's lane
/// (r815, sim-1217-152748-p1), its soldiers fast-forwarded through time no game saw, every pass's batches stamped one moment 2 s back;
/// a Realm region opened after hours would replay hours. The engine runs no such replay: an actor in a cell no player has loaded is
/// low process and its cell's load takes it where it is (docs/re/AI.md 22, 22.1). On, the actors start where the build places them
/// (the hand-over's place: a game's report, else the story's, else the plugin's) and their packages run from there in real time.
/// On by default since batch 449 (a sim-side fidelity switch: the engine runs no replay): the workbench's section-00-mq101-160-180
/// on PASS (MQ101 180 at +191 s, 0.00% stalled, "its clock starts at the server's present (160.41 s)"), off INVALID (1.74% stalled, 9647
/// ticks to catch up, npcs_advance passes of 142-636 ms; out/reports/r817/NOTES.md).
pub fn region_clock_now_on() -> bool {
    match REGION_CLOCK_NOW.load(std::sync::atomic::Ordering::Relaxed) {
        1 => false,
        2 => true,
        _ => std::env::var("SK_REGION_CLOCK_NOW").map_or(true, |v| v != "0"), // (r817, 12-17) SK_REGION_CLOCK_NOW: a new region from the present (on by default since batch 449, =0 off: the doc line above)
    }
}
static REGION_CLOCK_NOW: std::sync::atomic::AtomicU8 = std::sync::atomic::AtomicU8::new(0);
/// (tests) force `region_clock_now_on` (None: the environment's).
pub fn set_region_clock_now(v: Option<bool>) {
    REGION_CLOCK_NOW.store(match v { None => 0, Some(false) => 1, Some(true) => 2 }, std::sync::atomic::Ordering::Relaxed);
}

/// (r809) A door chain's key: (from space, the from place's bits, to space), the navmesh's names for the spaces.
type ChainKey = (u32, [u32; 3], u32);
/// (r809) The most door chains `Interiors::chain_memo` keeps (the actors move: their places' keys change; cleared when full).
const CHAIN_MEMO_CAP: usize = 4096;

/// `door_chain_in` with the store's doors from `p` in `from` to space `to` (the navmesh's names), kept in `memo` when given (r809).
fn door_chain(doors: &BTreeMap<u32, sk_sim::nav::sknav::LoadDoor>, locked: &BTreeSet<u32>, from: u32, p: [f32; 3], to: u32, memo: Option<&mut BTreeMap<ChainKey, Option<Vec<u32>>>>, runs: &mut u64) -> Option<Vec<u32>> {
    let mut search = || {
        *runs += 1;
        sk_sim::nav::route::door_chain_in(doors, from, p, to, &|d| locked.contains(&d))
    };
    let Some(memo) = memo else { return search() };
    let key = (from, [p[0].to_bits(), p[1].to_bits(), p[2].to_bits()], to);
    if let Some(c) = memo.get(&key) {
        return c.clone();
    }
    if memo.len() >= CHAIN_MEMO_CAP {
        memo.clear();
    }
    let c = search();
    memo.insert(key, c.clone());
    c
}

fn ext_window(store: &sk_sim::nav::store::Store, (doors, locked): (&BTreeMap<u32, sk_sim::nav::sknav::LoadDoor>, &BTreeSet<u32>), space: u32, actors: &[(u32, [f32; 3])], targets: &BTreeMap<u32, Vec<(u32, [f32; 3])>>, interiors: &BTreeSet<u32>, mut memo: Option<&mut BTreeMap<ChainKey, Option<Vec<u32>>>>, runs: &mut u64) -> (BTreeSet<(u32, i32, i32)>, BTreeSet<u32>) {
    let nav = |w: u32| store.worlds.get(&w).copied().or((w == 0x3C).then_some(0xD74)).unwrap_or(w);
    let world = |c: u32| store.worlds.iter().find(|(_, &x)| x == c).map(|(&w, _)| w).or((c == 0xD74).then_some(0x3C)).unwrap_or(c);
    let mut pts: BTreeMap<u32, Vec<[f32; 3]>> = BTreeMap::new();
    for &(f, p) in actors {
        pts.entry(space).or_default().push(p);
        for &(ts, tp) in targets.get(&f).into_iter().flatten() {
            if ts == space {
                if dist(&tp, &p) <= EXT_REACH {
                    pts.entry(space).or_default().push(tp);
                }
                continue;
            }
            if !region_door_crossing_on() {
                continue;
            }
            let Some(chain) = door_chain(doors, locked, nav(space), p, nav(ts), memo.as_deref_mut(), runs) else { continue };
            for d in chain.iter().filter_map(|d| doors.get(d)) {
                pts.entry(world(d.cell)).or_default().push(d.pos);
                pts.entry(world(d.dest_cell)).or_default().push(d.dest_pos);
            }
            pts.entry(ts).or_default().push(tp);
        }
    }
    let g = |v: f32| (v / 4096.0).floor() as i32;
    let (mut grids, mut cells) = (BTreeSet::new(), BTreeSet::new());
    for (sp, v) in pts {
        if interiors.contains(&sp) {
            cells.insert(sp);
            continue;
        }
        let (x0, x1) = (v.iter().map(|q| g(q[0])).min().unwrap() - 2, v.iter().map(|q| g(q[0])).max().unwrap() + 2);
        let (y0, y1) = (v.iter().map(|q| g(q[1])).min().unwrap() - 2, v.iter().map(|q| g(q[1])).max().unwrap() + 2);
        grids.extend((x0..=x1).flat_map(|x| (y0..=y1).map(move |y| (sp, x, y))));
    }
    (grids, cells)
}

/// (r628) `SK_REGION_ALIAS_PACKAGES` (default on; 0: off, as before): an interior / exterior region is told the quest-alias packages of
/// the alias actors it is offered and drives (`hand_story`), so its selection takes them before the actor's own list, at adoption and
/// each re-evaluation (AI.md 4.1 step 1, SE 36404: the forced alias package first) -- as the inn's region (main.rs) and the hand-over's
/// own procedure (storyactors `for_handover`) already did. Before, these regions' `alias_packages` stayed empty: the rule judged an
/// actor by its alias package and the region then ran its own list's package.
pub fn region_alias_packages_on() -> bool {
    match REGION_ALIAS_PACKAGES.load(std::sync::atomic::Ordering::Relaxed) {
        1 => false,
        2 => true,
        _ => std::env::var("SK_REGION_ALIAS_PACKAGES").map_or(true, |v| v != "0"),
    }
}
static REGION_ALIAS_PACKAGES: std::sync::atomic::AtomicU8 = std::sync::atomic::AtomicU8::new(0);
/// (tests) force `region_alias_packages_on` (None: the environment's).
pub fn set_region_alias_packages(v: Option<bool>) {
    REGION_ALIAS_PACKAGES.store(match v { None => 0, Some(false) => 1, Some(true) => 2 }, std::sync::atomic::Ordering::Relaxed);
}

/// (r607) `SK_INTERIOR_KEEPS_ALIAS` (default on; 0: off, the old take-back): an interior region keeps the scoped quest's alias actor
/// its own `drive` gave it. Before, the story's take-back (main.rs `tick_story_actors`) judged every region by the exterior's rule
/// (`region_takes_alias(.., furniture false)`), so an actor on a Sit / Sleep package that the interior took (its region has furniture
/// markers) was taken back every tick and adopted again at the next sync: build 412 (658d1f2e-1) logged 6,220 "given up by its
/// exterior's region" lines in Helgen's keep (0005CEED / 0005CEEF at the storeroom's table, 0004E1CB, 0005CEEC, 000B1694, FD0000AA-AC,
/// FD000065), two owners for each, and no fight run for them.
pub fn interior_keeps_alias_on() -> bool {
    std::env::var("SK_INTERIOR_KEEPS_ALIAS").map_or(true, |v| v != "0")
}

/// (r607) The story's take-back of a scoped quest's alias actor from the region that adopted it before its quest ran: one rule for
/// the live server (main.rs `tick_story_actors`) and the leg replay. `alias_ok`: the exterior's rule lets a region keep it
/// (`SK_EXTERIOR_HANDOVER`); `exterior`: a streamed exterior's region drives it; `interior`: an interior region drives it (its own
/// `drive` decides it each sync, holds included: never taken back here with `interior_keeps_alias_on`).
pub fn story_takes_back(alias_ok: bool, exterior: bool, interior: bool) -> bool {
    !alias_ok && (exterior || (interior && !interior_keeps_alias_on()))
}

/// (r607) The story actors leave an actor to the interior region that drives it (their `taken`): with `interior_keeps_alias_on`, unless
/// a scene the server plays holds it (`scene_held`: the region's `drive` yields that one to the story, so the story takes it at once and
/// no tick has neither owner). Off: as main.rs had it (every interior actor is the region's).
pub fn story_leaves_to_interior(interior: bool, scene_held: bool) -> bool {
    interior && !(interior_keeps_alias_on() && scene_held)
}

/// Who drives an alias actor now.
#[derive(Clone, Debug, PartialEq)]
pub enum Driver {
    /// a story hold (a puppet's walk / wait / seat, a scene phase, a forced place): the story's place wins
    Hold,
    /// the interior region of this cell
    Region(u32),
    /// no server driver, and why: main.rs keeps it standing where the server has it and names it (norun.rs `Owners::keep`, the
    /// `no-game-run: KEPT` line); no game may run it (`Owners::grant` refuses every game). Missing server work, never an end state
    Nobody(String),
}

impl Driver {
    pub fn class(&self) -> &'static str {
        match self {
            Driver::Hold => "story hold",
            Driver::Region(_) => "region",
            Driver::Nobody(_) => "no driver",
        }
    }
}

/// (r632) Where an exterior alias region adopts an actor: on its navmesh's ground at that (x, y) (the triangle nearest its height), as
/// the engine drops a loaded actor onto the ground (`exterior_alias_ground_on`). The place a story or a game gave may be over it (a
/// report's eye height) or under it (r632: the bots' talk goal at Whiterun's gate, 58 under the terrain); a standing actor whose
/// package is done never runs the controller again, so it would keep that height. Off the navmesh, or the switch off: unchanged.
fn ext_on_ground(r: &Region, space: u32, at: [f32; 3]) -> [f32; 3] {
    if !exterior_alias_ground_on() {
        return at;
    }
    match r.nav_height(space, at) {
        // (r968) and on the collision there: the navmesh's height may be under the ground's surface or over it
        Some(z) => [at[0], at[1], r.collision_floor([at[0], at[1], z], FLOOR_LIFT, ADOPT_GROUND).unwrap_or(z)],
        None => at,
    }
}

/// (r628b) An exterior region's navmesh window: ((worldspace, grid x, grid y) cells, interior cells).
/// (r1136, 12-29) `SK_DROP_OFF_TICK` (default on; 0: off, as before): a region that ends gives its copy of the world's facts (hundreds of thousands
/// of map entries) back on a thread of its own. Off, the tick frees it entry by entry: 16-27 ms a region on the Mac, and a party that leaves
/// ends two or three at once (`interiors_sync` 108-159 ms in the pass of "has no player: its region ends", batch-1229-1721 and nine others).
/// Nothing reads the copy any more: no decision, message or journal line rests on when it is gone.
pub fn drop_off_tick_on() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    DROP_OFF_TICK.get().unwrap_or_else(|| *ON.get_or_init(|| std::env::var("SK_DROP_OFF_TICK").map_or(true, |v| v.trim() != "0"))) // (r1136, 12-29) default on; 0: off
}
thread_local! {
    static DROP_OFF_TICK: std::cell::Cell<Option<bool>> = const { std::cell::Cell::new(None) };
}
/// (r1136) Tests: `SK_DROP_OFF_TICK` for this thread alone (None: the environment's).
pub fn set_drop_off_tick(on: Option<bool>) {
    DROP_OFF_TICK.set(on);
}
/// Free `x` on a thread of its own (no thread to be had: here).
pub fn free_off_tick<T: Send + 'static>(x: T) {
    if drop_off_tick_on() {
        let _ = std::thread::Builder::new().name("freed".into()).spawn(move || drop(x));
    }
}

type ExtWindow = (BTreeSet<(u32, i32, i32)>, BTreeSet<u32>);

/// (r854) The load doors and the navmesh's names of the worldspaces.
pub type LoadDoors = (BTreeMap<u32, sk_sim::nav::sknav::LoadDoor>, BTreeMap<u32, u32>);

/// (r854) An actor on the far side of a load door: where he came out, and what his region there must know of his packages.
#[derive(Clone, Debug)]
pub struct Through {
    pub form: u32,
    pub base: u32,
    /// the package that took him through
    pub pkg: u32,
    pub space: u32,
    pub pos: [f32; 3],
    pub yaw: f32,
    /// his alias packages, and the references his packages go by with their places
    pub stack: Vec<u32>,
    pub refs: Vec<(u32, (u32, [f32; 3]))>,
}

/// (r854) `form`, driven by `r` (the region of `from`), leaves it through load `door`: out of that region, and what `Interiors::enter` needs.
pub fn leave_through(store: &sk_sim::nav::store::Store, r: &mut Region, from: u32, form: u32, door: u32) -> Option<Through> {
    let t = through(store, r, form, door)?;
    r.release(form)?;
    println!("interiors: {form:08X}: through load door {door:08X} from {from:08X} to {:08X} at ({:.0}, {:.0}, {:.0})", t.space, t.pos[0], t.pos[1], t.pos[2]);
    Some(t)
}

/// (r1099) `leave_through` before he leaves: what the far side needs of `form`, whom `r` still drives.
pub fn through(store: &sk_sim::nav::store::Store, r: &mut Region, form: u32, door: u32) -> Option<Through> {
    let (space, pos, yaw) = crate::doorway::far_side(store, door).filter(|_| r.driven(form))?;
    let stack = r.alias_packages.get(&form).cloned().unwrap_or_default();
    let base = r.base_of(form);
    let pkg = r.package_now(form).unwrap_or(0);
    let mut names = r.package_location_refs(&stack, base);
    names.extend(r.package_places(form, &stack, base));
    names.sort_unstable();
    names.dedup();
    let refs = names.into_iter().filter_map(|x| r.placed_ref(x).map(|p| (x, p))).collect();
    Some(Through { form, base, pkg, space, pos, yaw, stack, refs })
}

/// (r915, 12-21, simhost `takeover_state_on`: `SK_TAKEOVER_STATE`) What the server holds of an actor a region is about to take, so the
/// region starts it from that and never from a blank entity: `seat` the furniture the server's ledger has it in (its `furn` fact: the
/// first look's, a story hold's, a region's own before it let go; 0: none), `yaw` its heading where the server kept it (None: unknown).
/// Its place is the offer's (`resident_offers`: the kept record's, the story's, the data's).
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Held {
    pub seat: u32,
    pub yaw: Option<f32>,
}

/// The interior regions and the actors handed to them.
#[derive(Default)]
pub struct Interiors {
    /// (r854) the streamed exteriors run beside these regions (streamnpcs.rs): who goes through a load door is theirs to place
    pub beside_streamed: bool,
    /// (r854, r1099) who is at a load door, for the streamed exteriors (`take_at_doors`)
    at_doors: Vec<(u32, u32, u32)>,
    /// (r854) the load doors no one goes through now (`hand_locks`: locked), and who waits at one (said once)
    pub locked: std::sync::Arc<BTreeSet<u32>>,
    waits_at: BTreeSet<(u32, u32)>,
    /// (r854) the load doors there are now (a disabled one, or one with a disabled far side, is none) with the worldspaces' names, and
    /// those left out
    pub doors_now: Option<std::sync::Arc<LoadDoors>>,
    doors_gone: BTreeSet<u32>,
    let_by: BTreeSet<(u32, u32)>,
    pub regions: BTreeMap<u32, Region>,
    packages: Option<std::rc::Rc<String>>,
    /// (round 369c) the same text for a build's thread (an `Rc` does not cross threads): copied once, at load
    packages_shared: Option<std::sync::Arc<String>>,
    world: Option<std::sync::Arc<sk_sim::worlddata::WorldData>>,
    nav: Option<std::sync::Arc<sk_sim::nav::store::Store>>,
    /// each build: (cell, milliseconds, what it holds and what it lacks)
    pub built: Vec<(u32, f64, String)>,
    /// cells the cap refused a region
    pub refused: BTreeSet<u32>,
    /// actor -> the cell whose region drives it
    handed: BTreeMap<u32, u32>,
    /// actor -> where the region had it when a story hold took it, and the story's place then (the region resumes from its own place
    /// unless the story's place has changed since: a script's move, a puppet's walk)
    released: BTreeMap<u32, ((u32, [f32; 3]), Option<(u32, [f32; 3])>)>,
    /// hand-overs and take-backs, for the census and the tests
    pub handovers: u64,
    pub takebacks: u64,
    /// (r534) every actor a region's world held over a void (a hole in its collision data: phys.rs `VOID_DEPTH`), once each: (cell, form).
    /// The census prints it; with the collision exports current it stays empty.
    pub void_holds: Vec<(u32, u32)>,
    /// (r915, simhost `takeover_state_on`) what the server holds of each actor offered in this pass (main.rs `takeover_held`, from its
    /// own ledger and kept list): `drive` starts the region's entity from it
    pub held: BTreeMap<u32, Held>,
    released_yaw: BTreeMap<u32, f32>,
    /// microseconds spent in `advance`, and its calls
    pub tick_us: u64,
    pub ticks: u64,
    /// every cell a reference is placed in (an interior space is one of them; an exterior space is a worldspace, never one)
    cells: BTreeSet<u32>,
    /// (round 369) cell -> the NPCs placed in it (world.txt: reference, base, placed position, disabled as placed), read once a region
    residents: BTreeMap<u32, Vec<(u32, u32, [f32; 3], bool)>>,
    /// (round 369) actor -> the last reason its region refused it, said once a reason (`refusal_news`)
    refusal_said: BTreeMap<u32, String>,
    /// (round 278) the live server's builds: off the tick thread (`asynchronous`), cell -> its parts' thread and when it started
    pub asynchronous: bool,
    /// (round 278) the live server's last `tick_interiors` (once a second)
    pub synced_at: f64,
    /// (r980, SK_REGION_AHEAD) the spaces behind the load doors the players are near (`expect`), nearest first
    pub expected: Vec<u32>,
    /// (r980, SK_REGION_AHEAD) this instance's switch (None: the process's env), for the tests
    pub region_ahead: Option<bool>,
    /// (r980, SK_ENTRY_PASS) the same
    pub entry_pass: Option<bool>,
    /// (r1090, `fight_gave_back`) form -> (space, position, heading): let go by a fight since the last pass; that pass empties it
    pub handed_back: BTreeMap<u32, (u32, [f32; 3], f32)>,
    /// (tests) `SK_FIGHT_HANDOVER` / `SK_RESIDENT_FACTS_FIRST` for this one (None: the environment's)
    pub fight_handover: Option<bool>,
    pub facts_first: Option<bool>,
    /// (r980, SK_ENTRY_PASS) the party's spaces at the last pass, and whether that pass finished a region (its residents come next)
    entry_spaces: BTreeSet<u32>,
    fresh_region: bool,
    building: BTreeMap<u32, (std::thread::JoinHandle<crate::simhost::InteriorParts>, std::time::Instant)>,
    /// (r628) the exterior spaces' regions being built (the world index's clone, off the tick thread when `asynchronous`)
    building_ext: BTreeMap<u32, std::thread::JoinHandle<sk_sim::worlddata::WorldData>>,
    /// (r628) an exterior region's navmesh grid cells now (around the actors it drives and the one being adopted)
    ext_cells: BTreeMap<u32, (BTreeSet<(u32, i32, i32)>, BTreeSet<u32>)>,
    /// (r849) the places of the references packages name, by space (streamnpcs `Shared::build`'s), for every region made here
    #[allow(clippy::type_complexity)]
    pub places: std::sync::Arc<BTreeMap<u32, Vec<(u32, Vec3, f32)>>>,
    /// (r849) the same, the furniture and idle markers
    #[allow(clippy::type_complexity)]
    pub ext_objects: std::sync::Arc<BTreeMap<(u32, i16, i16), Vec<(u32, sk_sim::brain::Object)>>>,
    /// (r628) an exterior alias actor -> the places of its packages' Location references (its navmesh window reaches them)
    pub ext_targets: BTreeMap<u32, Vec<(u32, [f32; 3])>>,
    /// (r628b) the actors an exterior region took through a load door, with where they came out (space, position): the caller tells
    /// the story (`take_crossed`; Story::server_moved)
    crossed: Vec<(u32, u32, [f32; 3])>,
    /// (r850) (actor, reference) its packages go by and the story places nowhere: each said once
    unplaced: BTreeSet<(u32, u32)>,
    /// (r989) the party as `set_party` last had it, for a region made after
    party_now: Vec<(u32, [f32; 3])>,
    /// (r850) the activations its actors' Activate procedures made (actor, target, count): `take_activations`
    activations: Vec<(u32, u32, i32)>,
    /// (r1028) simhost.rs `seats_loaded` of its regions (actor, furniture)
    pub seats_loaded: Vec<(u32, u32)>,
    /// (r628b) the cell bank (the games' baked cells: their collision), opened at the first exterior alias region; None: not found
    bank: Option<Option<std::sync::Arc<sk_sim::cellbank::Bank>>>,
    /// (r628b) an exterior region's collision cells now (the 5 x 5 grid round each actor it drives); (r632) with the navmesh window its
    /// ground was built over
    col_cells: BTreeMap<u32, (BTreeSet<(i32, i32)>, Option<ExtWindow>)>,
    /// (r968) the collision's key by space (sk-sim `CellWorld::cached`: the same cells over another navmesh window)
    col_keys: BTreeMap<u32, sk_sim::phys::CollisionKey>,
    /// (r972) the placed references of `col_cells`, by space, and which of them the story has out of the way (`follow_story_statics`; none
    /// once its world is another)
    col_placed: BTreeMap<u32, (Vec<u32>, Option<Vec<(u32, bool)>>)>,
    /// (r968) the collision being built off the tick thread, by space
    col_jobs: BTreeMap<u32, ExtCollisionJob>,
    /// (r809, 12-17; `SK_EXT_WINDOW_MEMO`) the window's door chains asked so far: (from space, from place's bits, to space) -> the
    /// chain (`door_chain_in` is a function of these and the store's doors alone), at most `CHAIN_MEMO_CAP` (then cleared)
    chain_memo: BTreeMap<ChainKey, Option<Vec<u32>>>,
    /// (r809) the door-chain searches `ext_window` ran (`door_chain_in`): the tests' work count
    pub chain_runs: u64,
}

/// (r763) The slow, thread-safe half of `Interiors::new`: the world index's own copy with its side files read into it (a shared index is
/// copied whole by `Arc::make_mut`), its cells, packages.txt's copy for the build threads, and the navmesh store. With
/// `SK_BACKGROUND_BUILDS` the world index's own thread makes it (storyactors `Procedures::take_interiors_prep`), so the pass that first
/// sees the index only assembles (`Interiors::from_prepared`); `new` is the two halves in one call, as before.
pub struct Prepared {
    world: Option<std::sync::Arc<sk_sim::worlddata::WorldData>>,
    nav: Option<std::sync::Arc<sk_sim::nav::store::Store>>,
    cells: BTreeSet<u32>,
    packages_shared: Option<std::sync::Arc<String>>,
    /// what the set-up says of its side files, in order (`new` prints them at once; a background set-up's are printed by the pass that
    /// assembles the interiors)
    pub notes: Vec<String>,
}

impl Prepared {
    /// `world`: the whole world index, shared; `nav`: the navmesh store; `packages`: packages.txt's text.
    pub fn build(world: Option<std::sync::Arc<sk_sim::worlddata::WorldData>>, nav: Option<std::sync::Arc<sk_sim::nav::store::Store>>, packages: Option<&str>) -> Prepared {
        let mut world = world;
        let mut notes = Vec::new();
        // (round 369) `SK_PATROL_IDLE=<file>`: the patrol side file (tools/re/patrol_idle_side.sh: the idle times and links a catalogue
        // made before them lacks), read once here, at load. Unset or unreadable: the index as it is (said by the Patrol leaf's note).
        if let (Some(w), Some(text)) = (world.as_mut(), std::env::var("SK_PATROL_IDLE").ok().filter(|p| !p.is_empty()).and_then(|p| std::fs::read_to_string(p).ok())) {
            let (idle, links) = std::sync::Arc::make_mut(w).add_patrol_idle(&text);
            notes.push(format!("interiors: SK_PATROL_IDLE: {idle} patrol idle times, {links} links read"));
        }
        // (r722) each furniture's MNAM from furn_mnam.txt beside the activate-parents file, read once here (SK_FURN_MNAM productionized by r760)
        {
            match (world.as_mut(), furn_mnam_path()) {
                (Some(w), Some(p)) => match std::fs::read_to_string(&p) {
                    Ok(text) => {
                        let n = std::sync::Arc::make_mut(w).add_furn_mnam(&text);
                        notes.push(format!("interiors: SK_FURN_MNAM: {n} furniture MNAM read from {}", p.display()));
                        let u = &w.users;
                        notes.push(if u.known {
                            format!("interiors: SK_FURN_KEYWORD: {} furniture ask for an interaction keyword", u.keywords.len())
                        } else {
                            "interiors: SK_FURN_KEYWORD: furn_mnam.txt has no interaction keywords (no FKV line: made before r1007): an animal may be sent to a furniture it cannot use (world_export.py --fm-only writes them)".to_string()
                        });
                    }
                    Err(e) => notes.push(format!("interiors: SK_FURN_MNAM: {}: {e}: no furniture has an enabled marker (world_export.py --fm-only writes it)", p.display())),
                },
                (Some(_), None) => notes.push("interiors: SK_FURN_MNAM: no activate-parents file named (--activate-parents, SK_ACTIVATE_PARENTS), so no furn_mnam.txt beside it: no furniture has an enabled marker".to_string()),
                (None, _) => {}
            }
        }
        let cells = world.as_ref().map(|w| w.ref_cell.values().copied().collect()).unwrap_or_default();
        let packages_shared = packages.map(|t| std::sync::Arc::new(t.to_string()));
        Prepared { world, nav, cells, packages_shared, notes }
    }

    /// The live server's navmesh store, as main.rs `tick_interiors_live` opens it (all.sknav, 512 meshes cached).
    pub fn installed_nav() -> Option<std::sync::Arc<sk_sim::nav::store::Store>> {
        sk_sim::nav::sknav::find("all.sknav").and_then(|p| sk_sim::nav::store::Store::open(&p, 512).ok()).map(std::sync::Arc::new)
    }
}

/// (r923) A player is in an interior this data was not prepared for (no `i-<cell>-refs.json` beside world.txt: a folder made by an
/// older prepare_data.py, or a cell of a plugin it did not read): the region is built with nobody in it. Before, the only sign was a
/// note at the end of the region's ordinary line; now one line that names the cell and what to do. `what`: the region line's notes
/// (simhost `interior_parts`). None: the cell has its export. There is no in-game notice yet: the players see the place without the
/// server's NPCs.
pub fn unprepared_line(cell: u32, what: &str) -> Option<String> {
    if what.contains("no collision export (the Open world)") {
        // (r1176) no wall and no floor but the navmesh: a missing collision is a loud line, never a silent open world
        return Some(format!(
            "DATA MISSING: a player is in interior i-{cell:08X} and this data has no walls or floor for it (neither col.npz beside world.txt nor i-{cell:08X}.skc in \
             the cell bank): the server's characters there walk through everything."
        ));
    }
    what.contains("no cell export (refs.json)").then(|| {
        format!(
            "DATA MISSING: a player is in interior i-{cell:08X} and this data has no i-{cell:08X}-refs.json beside world.txt: the server runs NOBODY there \
             (no resident, no seat, no bed). Make the data again with tools/install/prepare_data.py (it prepares every interior) and start with --data."
        )
    })
}

impl Interiors {
    /// (r852) the door chains kept (`chain_memo`): each one was searched once.
    pub fn chains_kept(&self) -> usize {
        self.chain_memo.len()
    }

    /// (r852) the kept door chains' (from space, to space), for the tests
    pub fn chains_asked(&self) -> Vec<(u32, u32)> {
        self.chain_memo.keys().map(|k| (k.0, k.2)).collect()
    }

    /// `world`: the whole world index (world.txt parsed for every form: storyactors `Procedures`' index), shared.
    pub fn new(packages: Option<std::rc::Rc<String>>, world: Option<std::sync::Arc<sk_sim::worlddata::WorldData>>, nav: Option<std::sync::Arc<sk_sim::nav::store::Store>>) -> Interiors {
        let p = Prepared::build(world, nav, packages.as_deref().map(|t| t.as_str()));
        for l in &p.notes {
            println!("{l}");
        }
        Self::from_prepared(packages, p)
    }

    /// (r763) The interiors from their set-up (`Prepared::build`, made off the tick thread): the quick half of `new`. `packages`: the
    /// packages.txt the set-up copied (an `Rc` does not cross threads).
    pub fn from_prepared(packages: Option<std::rc::Rc<String>>, p: Prepared) -> Interiors {
        let Prepared { world, nav, cells, packages_shared, notes: _ } = p;
        Interiors { packages, packages_shared, world, nav, cells, ..Default::default() }
    }

    /// The installed catalogue's (packages.txt, world.txt indexed whole, all.sknav). Blocking: headless and tests only.
    pub fn installed() -> Interiors {
        let read = |n: &str| crate::simhost::find_catalog(n).and_then(|p| std::fs::read_to_string(p).ok());
        let pk = read("packages.txt").map(std::rc::Rc::new);
        let wd = read("world.txt").map(|w| std::sync::Arc::new(sk_sim::worlddata::WorldData::parse(&w, &Default::default())));
        let nav = sk_sim::nav::sknav::find("all.sknav").and_then(|p| sk_sim::nav::store::Store::open(&p, 512).ok()).map(std::sync::Arc::new);
        Interiors::new(pk, wd, nav)
    }

    /// (r763, `SK_BACKGROUND_BUILDS`) The cell bank the exterior alias regions' collision is read from: the stream's (main.rs), so the
    /// first exterior region's collision opens no bank of its own on the tick (a scan of the bank's ~53,000 files) and finds the cells
    /// the stream decoded. The same directory and cache size `ext_collision` opens by itself.
    pub fn set_bank(&mut self, bank: std::sync::Arc<sk_sim::cellbank::Bank>) {
        self.bank = Some(Some(bank));
    }

    /// The world index the regions are built from.
    pub fn world(&self) -> Option<&sk_sim::worlddata::WorldData> {
        self.world.as_deref()
    }

    /// (r757) The same index, shared (the inn's region takes later packages' condition forms from it: simhost `set_cond_index`).
    pub fn world_arc(&self) -> Option<std::sync::Arc<sk_sim::worlddata::WorldData>> {
        self.world.clone()
    }

    /// Is `space` an interior cell (a cell of the world data, not a worldspace)?
    pub fn is_interior(&self, space: u32) -> bool {
        self.cells.contains(&space)
    }

    /// (r577) The navmesh store (all.sknav) the interior regions' meshes come from: the exterior regions share it (`SK_REGION_NAV`).
    pub fn nav_store(&self) -> Option<&std::sync::Arc<sk_sim::nav::store::Store>> {
        self.nav.as_ref()
    }

    fn nav_of(&self, cell: u32) -> Option<sk_sim::nav::sknav::NavData> {
        let store = self.nav.as_ref()?;
        let forms = store.of_cell(cell).to_vec();
        if forms.is_empty() {
            return None;
        }
        Some(sk_sim::nav::sknav::NavData { set: store.set_of(&forms), infos: BTreeMap::new(), doors: BTreeMap::new(), worlds: BTreeMap::new() })
    }

    /// (r628) The exterior spaces' regions (`SK_EXTERIOR_ALIAS_REGIONS`): each `want` space without one gets one (Region::for_space over
    /// the world index's clone, made off the tick thread when `asynchronous`; no cap: at most one a worldspace the party is in). The
    /// dropping is `sync`'s, as an interior's.
    fn sync_exteriors(&mut self, want: &BTreeSet<u32>, stages: &BTreeMap<u32, u16>, clock: bool, hour: Option<f64>) -> Vec<String> {
        let mut log = Vec::new();
        let done: Vec<u32> = self.building_ext.iter().filter(|(c, j)| crate::journal::ready(&format!("exterior-{c:08X}"), || j.is_finished())).map(|(&c, _)| c).collect();
        let mut ready: Vec<(u32, sk_sim::worlddata::WorldData)> = Vec::new();
        for c in done {
            if let Ok(wd) = sk_sim::phys::join_build(self.building_ext.remove(&c).unwrap()) {
                if want.contains(&c) {
                    ready.push((c, wd));
                } else {
                    free_off_tick(wd); // (r1136)
                }
            }
        }
        for &c in want {
            if self.regions.contains_key(&c) || self.building_ext.contains_key(&c) || ready.iter().any(|x| x.0 == c) {
                continue;
            }
            if self.asynchronous {
                let world = self.world.clone();
                // (r948, SK_READY_OFF_TICK) and its worldspace's navmesh, parsed there: the first adoption's window reads none of it on the tick
                let nav = self.nav.clone().filter(|_| sk_sim::nav::store::ready_off_tick_on());
                self.building_ext.insert(c, std::thread::spawn(move || {
                    if let Some(s) = nav {
                        s.keep_world(c);
                    }
                    world.as_deref().cloned().unwrap_or_default()
                }));
                log.push(format!("interiors: exterior {c:08X}: its alias actors' region is being built (off the tick thread)"));
            } else {
                ready.push((c, self.world.as_deref().cloned().unwrap_or_default()));
            }
        }
        for (c, wd) in ready {
            let mut wd = wd;
            wd.ext_objects = self.ext_objects.clone(); // (r849) the furniture and idle markers outdoors
            let mut r = Region::for_space(c, self.packages.clone(), wd, stages, clock);
            r.hour = hour;
            self.ext_cells.remove(&c);
            self.col_cells.remove(&c); // (r968) this region's world is new: the last one's collision is not under it
            if let Some(s) = &self.nav {
                r.set_load_doors(s); // (r852)
            }
            if crate::simhost::sandbox_anywhere_on() {
                r.add_places(&self.places);
            }
            if travel_places_on() {
                r.set_party(&self.party_now); // (r989) before its first package begins: a Travel to the player asks where he is then
            }
            self.regions.insert(c, r);
            log.push(format!("interiors: a region for exterior {c:08X} (the server runs the running quests' alias actors near the party there)"));
        }
        log
    }

    /// (r628) Is `space`'s region an exterior one (a worldspace's alias actors)?
    pub fn is_exterior_region(&self, space: u32) -> bool {
        self.regions.contains_key(&space) && !self.is_interior(space)
    }

    /// (r628) An exterior region lets go of every actor it drives that was not offered this pass (`offered`: the alias actors near the
    /// party): one no running quest's alias holds any more, or gone from the party's reach, is not this region's to keep (streamnpcs'
    /// regions or the story have it again). The actors let go, with where the region had them.
    pub fn release_unoffered_exterior(&mut self, offered: &BTreeSet<u32>) -> Vec<(u32, u32, [f32; 3])> {
        let drop: Vec<(u32, u32)> = self.handed.iter().filter(|(f, c)| !offered.contains(f) && !self.cells.contains(c)).map(|(&f, &c)| (f, c)).collect();
        let mut out = Vec::new();
        for (f, c) in drop {
            self.handed.remove(&f);
            if let Some((e, _, _)) = self.regions.get_mut(&c).and_then(|r| r.release(f)) {
                let p = [e.pos.x, e.pos.y, e.pos.z];
                self.released.insert(f, ((c, p), None));
                out.push((f, c, p));
            }
            self.takebacks += 1;
        }
        out
    }

    /// (r1002, norun.rs `SK_DISABLED_NO_DRIVER`) Every region lets go of the actors the story has disabled: the engine processes no disabled
    /// reference. Each stays where it is in the story's record; enabled again, it is offered as any other and taken where it was let go,
    /// unless the story moved it since. The actors let go, with where the region had them.
    pub fn release_disabled(&mut self, enabled: &dyn Fn(u32) -> bool, story_place: &dyn Fn(u32) -> Option<(u32, [f32; 3])>) -> Vec<(u32, u32, [f32; 3])> {
        let off: Vec<(u32, u32)> = self.handed.iter().filter(|(&f, _)| !enabled(f)).map(|(&f, &c)| (f, c)).collect();
        let mut out = Vec::new();
        for (f, c) in off {
            self.handed.remove(&f);
            if let Some((e, _, _)) = self.regions.get_mut(&c).and_then(|r| r.release(f)) {
                let p = [e.pos.x, e.pos.y, e.pos.z];
                self.released.insert(f, ((c, p), story_place(f)));
                self.released_yaw.insert(f, e.yaw);
                out.push((f, c, p));
            }
            self.takebacks += 1;
        }
        out
    }

    /// Build `cell`'s region now (the cap is the caller's): its build time and notes go to `built`.
    pub fn build(&mut self, cell: u32, stages: &BTreeMap<u32, u16>, clock: bool, hour: Option<f64>) -> Vec<String> {
        let t0 = std::time::Instant::now();
        let wd = self.world.as_deref().cloned().unwrap_or_default();
        let nav = self.nav_of(cell);
        let parts = Region::interior_parts(cell, wd, nav, self.packages_shared.as_ref().map(|t| t.as_str()));
        self.finish(cell, parts, t0, stages, clock, hour)
    }

    /// (round 278) Is `cell`'s region being built (off the tick thread)?
    pub fn is_building(&self, cell: u32) -> bool {
        self.building.contains_key(&cell)
    }

    /// (round 278) Start `cell`'s build on a thread: the world index's clone, the cell export, its models' furniture markers, its
    /// collision (everything slow; `Region` itself is not `Send`). `collect` makes the region once the thread is done.
    fn start(&mut self, cell: u32) {
        let world = self.world.clone();
        let nav = self.nav_of(cell);
        let packages = self.packages_shared.clone();
        // (r763, SK_BACKGROUND_BUILDS) and its collision world (the statics, the navmesh floor): the tick's half is assembly only
        let with_world = background_builds_on();
        if sight_ready_on() {
            if let Some(Some(b)) = self.bank.clone() {
                // (its own thread: the region is ready no later than it was)
                std::thread::spawn(move || b.get(&sk_sim::cellbank::CellKey::interior(cell)).iter().for_each(|c| {
                    if crate::groundbuilds::ground_off_tick_on() {
                        // (r990, SK_GROUND_OFF_TICK) the whole world, kept by its key: the first asker's build finds it done
                        let _ = sk_sim::phys::CellWorld::from_cells(std::slice::from_ref(c));
                    } else {
                        sk_sim::cellworld::warm(c)
                    }
                }));
            }
        }
        let job = std::thread::spawn(move || {
            let wd = world.as_deref().cloned().unwrap_or_default();
            let pk = packages.as_ref().map(|t| t.as_str());
            if with_world {
                Region::interior_parts_world(cell, wd, nav, pk)
            } else {
                Region::interior_parts(cell, wd, nav, pk)
            }
        });
        self.building.insert(cell, (job, std::time::Instant::now()));
    }

    /// (round 278) The builds whose threads are done become regions (the quick half, on the tick thread); a cell no player is in any
    /// more is thrown away.
    fn collect(&mut self, want: &BTreeSet<u32>, stages: &BTreeMap<u32, u16>, clock: bool, hour: Option<f64>) -> Vec<String> {
        let done: Vec<u32> = self.building.iter().filter(|(c, (j, _))| crate::journal::ready(&format!("interior-{c:08X}"), || j.is_finished())).map(|(&c, _)| c).collect();
        let mut log = Vec::new();
        for c in done {
            let (job, t0) = self.building.remove(&c).unwrap();
            let Ok(parts) = sk_sim::phys::join_build(job) else {
                log.push(format!("interiors: i-{c:08X}: its build failed (the thread panicked): its NPCs stay their games'"));
                continue;
            };
            if want.contains(&c) {
                log.extend(self.finish(c, parts, t0, stages, clock, hour));
            } else {
                free_off_tick(parts.world_data); // (r1136: built for nobody, the player went elsewhere)
            }
        }
        log
    }

    fn finish(&mut self, cell: u32, mut parts: crate::simhost::InteriorParts, t0: std::time::Instant, stages: &BTreeMap<u32, u16>, clock: bool, hour: Option<f64>) -> Vec<String> {
        let t1 = std::time::Instant::now();
        self.residents.insert(cell, std::mem::take(&mut parts.residents));
        let (mut r, notes) = Region::from_interior_parts(self.packages.clone(), parts, stages, clock);
        r.hour = hour;
        let quick = t1.elapsed().as_secs_f64() * 1000.0;
        let ms = t0.elapsed().as_secs_f64() * 1000.0;
        let notes: Vec<String> = notes.into_iter().chain(self.asynchronous.then(|| format!("{quick:.0} ms of it on the tick thread"))).collect();
        let (objs, furn, markers) = r.sandbox_refs();
        let what = format!("{objs} references ({furn} furniture, {markers} furniture markers){}{}", if notes.is_empty() { "" } else { "; " }, notes.join("; "));
        self.built.push((cell, ms, what.clone()));
        if let Some(s) = &self.nav {
            r.set_load_doors(s); // (r852)
        }
        if crate::simhost::sandbox_anywhere_on() {
            r.add_places(&self.places);
        }
        // (r964, SK_SERVER_DOORS) its swinging doors
        let nav = self.nav.clone().filter(|_| crate::regiondoors::server_doors_on());
        if let Some(n) = nav {
            r.seat_doors(&crate::regiondoors::interior_doors(cell), |f| n.doors.contains_key(&f));
        }
        if crate::regiongates::server_gates_on() {
            r.seat_gates(crate::regiongates::interior_placed(cell)); // (r970, SK_SERVER_GATES)
        }
        if travel_places_on() {
            r.set_party(&self.party_now); // (r989)
        }
        self.regions.insert(cell, r);
        let mut log = vec![format!("interiors: a region for i-{cell:08X} (the server runs its NPCs), built in {ms:.0} ms: {what}")];
        log.extend(unprepared_line(cell, &what));
        log
    }

    /// (r980, SK_REGION_AHEAD) The spaces a player may enter next: for each player the nearest load door of his space, within AHEAD_NEAR (one
    /// expected already: within AHEAD_FAR, so a player walking by does not start and drop it by turns). A jump (a script's MoveTo, the
    /// party's travel) is not seen coming: `due` alone shortens that wait.
    pub fn expect(&mut self, party: &[(u32, [f32; 3])]) {
        let had = std::mem::take(&mut self.expected);
        let Some(store) = self.nav.clone().filter(|_| self.region_ahead.unwrap_or_else(region_ahead_on)) else { return };
        let space_of = |c: u32| store.worlds.iter().find(|(_, &p)| p == c).map(|(&w, _)| w).or((c == 0xD74).then_some(TAMRIEL)).unwrap_or(c);
        let inside: BTreeSet<u32> = party.iter().map(|p| p.0).collect();
        let mut next: Vec<(f32, u32)> = Vec::new();
        for &(space, at) in party {
            let near = store
                .doors
                .values()
                .map(|d| (dist(&d.pos, &at), d))
                .filter(|(r, _)| *r <= AHEAD_FAR)
                .map(|(r, d)| (r, space_of(d.dest_cell), space_of(d.cell)))
                .filter(|(r, to, from)| *from == space && *to != 0 && !inside.contains(to) && (*r <= AHEAD_NEAR || had.contains(to)))
                .min_by(|a, b| a.0.total_cmp(&b.0).then(a.1.cmp(&b.1)));
            next.extend(near.map(|(r, to, _)| (r, to)));
        }
        next.sort_by(|a, b| a.0.total_cmp(&b.0).then(a.1.cmp(&b.1)));
        for (_, c) in next {
            if !self.expected.contains(&c) {
                self.expected.push(c);
            }
        }
    }

    /// (r1090, SK_FIGHT_HANDOVER) A fight let `form` go alive at `pos` / `yaw` in `space` (fights.rs `Out::Calm`): where a region runs there,
    /// the next pass is due at once and takes it where the fight left it. False: the switch is off, or no region is there to take it.
    pub fn fight_gave_back(&mut self, form: u32, space: u32, pos: [f32; 3], yaw: f32) -> bool {
        let ok = self.fight_handover.unwrap_or_else(fight_handover_on) && self.regions.contains_key(&space);
        if ok {
            self.handed_back.insert(form, (space, pos, yaw));
        }
        ok
    }

    /// (r980, SK_ENTRY_PASS) Must the interiors' pass run now, `since` the last one (seconds; once a second is the rule)? At once when a
    /// player came into another space, when the build of a region a member stands in is done, and right after the pass that put one in.
    pub fn due(&self, since: f64, party_spaces: &[u32]) -> bool {
        if !(0.0..1.0).contains(&since) || !self.handed_back.is_empty() {
            return true; // (r1090: or a fight just let one go, SK_FIGHT_HANDOVER)
        }
        self.entry_pass.unwrap_or_else(entry_pass_on)
            && (self.fresh_region
                || party_spaces.iter().copied().collect::<BTreeSet<u32>>() != self.entry_spaces
                || self.building.iter().any(|(c, (j, _))| party_spaces.contains(c) && crate::journal::ready(&format!("interior-{c:08X}"), || j.is_finished()))
                || self.building_ext.iter().any(|(c, j)| party_spaces.contains(c) && crate::journal::ready(&format!("exterior-{c:08X}"), || j.is_finished())))
    }

    /// (r980) No build is under way (the tests wait for the threads, never for a time).
    pub fn all_built(&self) -> bool {
        self.building.iter().all(|(c, (j, _))| crate::journal::ready(&format!("interior-{c:08X}"), || j.is_finished()))
            && self.building_ext.iter().all(|(c, j)| crate::journal::ready(&format!("exterior-{c:08X}"), || j.is_finished()))
    }

    /// The party's spaces now: a region for each interior one (up to `MAX_REGIONS`), the others dropped. A dropped region's actors go
    /// back to their story (its place is the region's last: `released`).
    pub fn sync(&mut self, party_spaces: &[u32], stages: &BTreeMap<u32, u16>, clock: bool, hour: Option<f64>) -> Vec<String> {
        let want: BTreeSet<u32> = party_spaces.iter().copied().filter(|&s| self.is_interior(s)).collect();
        // (r980, SK_REGION_AHEAD) and the interiors a player is about to enter, in the room the entered ones leave
        let ahead: Vec<u32> = self.expected.iter().copied().filter(|c| self.is_interior(*c) && !want.contains(c)).take(MAX_REGIONS.saturating_sub(want.len())).collect();
        let keep: BTreeSet<u32> = want.iter().copied().chain(ahead.iter().copied()).collect();
        self.entry_spaces = party_spaces.iter().copied().collect();
        let had = party_spaces.iter().filter(|c| self.regions.contains_key(c)).count();
        // (r857) every live region keeps the world clock's hour, not the hour it was built at: before, an interior built at 20:00 ran its
        // NPCs' 20:00 packages all day (a night guard home in the barracks at 07:06 took his night patrol out again, then his Sleep back in)
        if hour.is_some() {
            for r in self.regions.values_mut() {
                r.hour = hour;
            }
        }
        let mut log = self.collect(&keep, stages, clock, hour);
        // (r628, SK_EXTERIOR_ALIAS_REGIONS) a region for each exterior space a player is in: it runs the alias actors near the party there
        // (no world index: no cell is known, so no space can be told an exterior; nothing is built, as for the interiors)
        let mut want_ext: BTreeSet<u32> = if exterior_alias_regions_on() && self.world.is_some() { party_spaces.iter().copied().filter(|&s| s != 0 && !self.is_interior(s)).collect() } else { BTreeSet::new() };
        if self.asynchronous && self.region_ahead.unwrap_or_else(region_ahead_on) && exterior_alias_regions_on() && self.world.is_some() {
            want_ext.insert(TAMRIEL); // (r980: it stands from the start; with nobody near no actor is offered to it)
            want_ext.extend(self.expected.iter().copied().filter(|&c| !self.is_interior(c)));
        }
        log.extend(self.sync_exteriors(&want_ext, stages, clock, hour));
        let gone: Vec<u32> = self.regions.keys().copied().filter(|c| !keep.contains(c) && !want_ext.contains(c)).collect();
        for c in gone {
            let r = self.regions.remove(&c).unwrap();
            let places = r.driven_places();
            for (f, s, p) in places {
                self.handed.remove(&f);
                self.released.insert(f, ((s, p), None));
            }
            r.end(); // (r1136, SK_DROP_OFF_TICK)
            self.residents.remove(&c);
            log.push(format!("interiors: i-{c:08X} has no player: its region ends"));
        }
        for c in want {
            if self.regions.contains_key(&c) || self.building.contains_key(&c) {
                continue;
            }
            // (r980: one built ahead never costs a member's own interior its place)
            let counts = |k: &&u32| !ahead.contains(*k);
            if self.regions.keys().filter(|k| self.cells.contains(*k)).filter(counts).count() + self.building.keys().filter(counts).count() >= MAX_REGIONS {
                if self.refused.insert(c) {
                    log.push(format!("interiors: i-{c:08X}: {MAX_REGIONS} regions live already (the cap): its NPCs stay their games'"));
                }
                continue;
            }
            if self.asynchronous {
                self.start(c);
                log.push(format!("interiors: i-{c:08X}: its region is being built (off the tick thread; its NPCs stay as they are until it is in)"));
            } else {
                log.extend(self.build(c, stages, clock, hour));
            }
        }
        for c in ahead {
            let live = self.regions.keys().filter(|&&k| self.cells.contains(&k)).count() + self.building.len();
            if live >= MAX_REGIONS || self.regions.contains_key(&c) || self.building.contains_key(&c) {
                continue;
            }
            log.push(format!("interiors: i-{c:08X}: a player nears a load door into it: its region is built ahead (SK_REGION_AHEAD)"));
            if self.asynchronous {
                self.start(c);
            } else {
                log.extend(self.build(c, stages, clock, hour));
            }
        }
        self.fresh_region = party_spaces.iter().filter(|c| self.regions.contains_key(c)).count() > had;
        log
    }

    /// (r757, `SK_ESCORT_LEAF`) The party's players (space, position) for every region's runner: the player a package names is each of
    /// them (an Escort's followers; the escort tree's GetWithinDistance on the player). The regions simulate no player bodies.
    pub fn set_party(&mut self, party: &[(u32, [f32; 3])]) {
        for r in self.regions.values_mut() {
            r.set_party(party);
        }
        self.party_now = party.to_vec();
    }

    /// (r757, `SK_ESCORT_LEAF`) The actors a region drives on an escort (simhost `escort_driven`), where it has them: (form, space,
    /// position). One writer: the story's place for each follows it (the replay's `tick_interiors`, main.rs `tick_interiors_live`), and
    /// the story's own walks of it (the alias walk, the followers' rule) leave it to the region. Empty with the switch off.
    pub fn escorting(&self) -> Vec<(u32, u32, [f32; 3])> {
        if !escort_leaf_on() && !story_leaves_on() {
            return Vec::new();
        }
        self.regions.iter().flat_map(|(&c, r)| r.escort_driven().into_iter().map(move |(f, p)| (f, c, p))).collect()
    }

    /// (bench irileth-walk-end, walkbody.rs `SK_WALK_BY_BODY`) The bodies the regions have of these actors (the story's walkers), for simhost
    /// `alias_walks`. Empty with the switch off.
    pub fn walk_bodies(&self, forms: &[u32]) -> BTreeMap<u32, crate::walkbody::Body> {
        if !crate::walkbody::on() {
            return BTreeMap::new();
        }
        forms.iter().filter_map(|&f| Some((f, self.regions.get(self.handed.get(&f)?)?.walk_body(f)?))).collect()
    }

    /// (bench irileth-walk-end) The region that has `actor` lets it go: the story moved it (nothing of where it stood is kept).
    pub fn let_go_moved(&mut self, actor: u32) -> bool {
        let Some(c) = self.handed.remove(&actor) else { return false };
        if let Some(r) = self.regions.get_mut(&c) {
            r.release(actor);
        }
        self.released.remove(&actor);
        self.released_yaw.remove(&actor);
        self.takebacks += 1;
        true
    }

    /// (round 278) Every actor a region drives (the puppets every game is told).
    pub fn driven_forms(&self) -> Vec<u32> {
        self.handed.keys().copied().collect()
    }

    /// (round 278) Where each driven actor is: (form, cell, position).
    pub fn positions(&self) -> Vec<(u32, u32, [f32; 3])> {
        self.regions.values().flat_map(|r| r.driven_places()).collect()
    }

    /// (round 278) Something else takes `actor` (a fight): the region lets it go, at its place (form's cell, position).
    pub fn take(&mut self, actor: u32) -> Option<(u32, [f32; 3])> {
        let c = self.handed.remove(&actor)?;
        let r = self.regions.get_mut(&c)?;
        r.land_for_a_fight(actor); // (r983, SK_LOAD_POSE: `hung` is empty with it off)
        let (e, _, _) = r.release(actor)?;
        self.takebacks += 1;
        Some((c, [e.pos.x, e.pos.y, e.pos.z]))
    }

    /// (r1004) simhost `Region::package_flags_now` of the region that has `actor`.
    pub fn package_flags_now(&self, actor: u32) -> Option<u16> {
        self.regions.get(self.handed.get(&actor)?)?.package_flags_now(actor)
    }

    /// (r849) What the region that has `actor` has it doing (simhost `Region::doing`).
    pub fn doing(&self, actor: u32) -> Option<(u32, ([f32; 3], String, bool))> {
        let c = *self.handed.get(&actor)?;
        Some((c, self.regions.get(&c)?.doing(actor)?))
    }

    /// The region that drives `actor`, if any.
    pub fn driver(&self, actor: u32) -> Option<u32> {
        self.handed.get(&actor).copied()
    }

    /// (12-14, Codex) A resolved script MoveTo in the current interior. Hand-offs already
    /// handle held actors and changes of space. An ordinary offer must never reset a walk.
    /// (r946) landed from codex/quest-gauntlet-proof (never merged): MQ201's Malborn stayed 950 units from where every game was told he is.
    /// SK_REGION_SCRIPT_MOVE=0: off.
    pub fn script_move(&mut self, actor: u32, space: u32, pos: [f32; 3]) -> bool {
        if self.driver(actor) != Some(space) || !self.is_interior(space) || !pos.iter().all(|x| x.is_finite())
            || std::env::var("SK_REGION_SCRIPT_MOVE").is_ok_and(|v| v == "0") {
            return false;
        }
        let Some(r) = self.regions.get_mut(&space) else { return false };
        let unsupported = r.ground_within(Vec3::new(pos[0], pos[1], pos[2]), ADOPT_GROUND) == Some(false);
        r.script_move(actor, pos, unsupported)
    }

    /// Where the region has `actor` (its space, position).
    pub fn place_of(&self, actor: u32) -> Option<(u32, [f32; 3])> {
        let c = *self.handed.get(&actor)?;
        self.regions.get(&c)?.driven_places().into_iter().find(|p| p.0 == actor).map(|p| (p.1, p.2))
    }

    /// Decide who drives `actor` (base `base`) now and act on it. `held`: a story hold is active on it. `story_place`: where the story
    /// has it (its space and position: a script's move, a puppet's walk). `procedure`: its package's procedure now (storyactors
    /// `Procedures`). Hold: the region lets go (the story's place wins; the region's last place is kept for the resume). No hold and
    /// the region can run the procedure: the region takes it at the server's current place -- the story's when the story moved it since
    /// the region let go, else where the region let go.
    /// (round 526) The story's own facts for each region's package conditions, as the inn region and storyactors' `Procedures` have them
    /// (simhost `set_vm_vars`: its VM's script variables, GetOpenState, the actors' faction ranks for GetInFaction / GetFactionRank, the
    /// done stages). `actors`: the actors about to be offered (`drive`) with the story's place: each region also asks about those in
    /// its space (`Region::cond_subjects`), so an actor's own conditions are decided on the story's facts before its adoption. Before,
    /// an interior region had none of them: leg 13b's da08 drivers (0001A679, 0001A67A) were refused on GetInFaction.
    pub fn hand_story(&mut self, st: &crate::story::Story, actors: &[(u32, Option<(u32, [f32; 3])>)]) {
        self.follow_story_statics(st.model());
        let mut targets: Vec<(u32, Vec<(u32, [f32; 3])>)> = Vec::new();
        let mut places: Vec<(u32, (u32, [f32; 3]))> = Vec::new();
        // (r807, 12-17, SK_HAND_STORY_ONCE) every actor's alias packages read once a call, all from one read of the running quests and the
        // scenes' cast (`Story::alias_packages_of`); off, `alias_packages` four times an actor, as before. The story is not changed by this
        // call (`st` is read only), so each actor's packages are the same either way.
        let once: Option<BTreeMap<u32, Vec<u32>>> = hand_story_once_on().then(|| {
            let mut all: BTreeSet<u32> = actors.iter().map(|a| a.0).collect();
            for r in self.regions.values() {
                all.extend(r.driven_npcs());
            }
            st.alias_packages_of(&all)
        });
        let alias_packages = |a: u32| match once.as_ref().and_then(|m| m.get(&a)) {
            Some(v) => v.clone(),
            None => st.alias_packages(a),
        };
        for (&c, r) in self.regions.iter_mut() {
            let subjects: BTreeSet<u32> = actors.iter().filter(|(_, p)| p.is_some_and(|p| p.0 == c)).map(|a| a.0).collect();
            let force = r.cond_subjects != subjects;
            // (r628, SK_REGION_ALIAS_PACKAGES) the alias packages of the actors offered here and of those it drives: its selection
            // takes them first (simhost `adopt`, `decide_packages`)
            if region_alias_packages_on() {
                let ak: BTreeMap<u32, Vec<u32>> = subjects.iter().copied().chain(r.driven_npcs()).map(|f| (f, alias_packages(f))).filter(|(_, v)| !v.is_empty()).collect();
                if ak != r.alias_packages {
                    let all: Vec<u32> = ak.values().flatten().copied().collect();
                    r.ensure_alias_packages(&all);
                    r.alias_packages = ak;
                }
            }
            // (r850, SK_STORY_LEAVES) every reference an offered actor's packages go by (a seat, a marker, a patrol's route, a pile outside
            // its house) at the story's place, in whatever space; an interior keeps its cell export's places for its own. One that the
            // story places nowhere is said by name, never guessed: the package that needs it fails there.
            if story_leaves_on() {
                let own = self.cells.contains(&c);
                for &(a, _) in actors.iter().filter(|(_, p)| p.is_some_and(|p| p.0 == c)) {
                    for f in r.package_places(a, &alias_packages(a), st.base_of(a)) {
                        match st.ref_place(f) {
                            Some((sp, p)) if sp != c || !own => {
                                // (an interior's own meshes with the store's worlds first: the place's worldspace by the navmesh's name)
                                if own && region_door_crossing_on() && !self.ext_cells.contains_key(&c) {
                                    if let Some(store) = self.nav.as_ref() {
                                        let w = (BTreeSet::new(), BTreeSet::from([c]));
                                        r.set_nav_window(store, &w.0, &w.1);
                                        self.ext_cells.insert(c, w);
                                    }
                                }
                                r.place_ref(f, sp, p);
                                if sp == c {
                                    r.place_seat(a, f);
                                }
                                if !own {
                                    places.push((a, (sp, p))); // (the exterior's navmesh window reaches them)
                                }
                            }
                            Some(_) => {}
                            None => {
                                if self.unplaced.insert((a, f)) {
                                    println!("interiors: {a:08X}: its package's reference {f:08X} has no place in the story: not resolved");
                                }
                            }
                        }
                    }
                }
            }
            // (r628) an exterior region (the world index has no positions): the references its actors' packages are placed at, from
            // the story's places in this space
            if !self.cells.contains(&c) {
                for &(a, here) in actors.iter().filter(|(_, p)| p.is_some_and(|p| p.0 == c)) {
                    let mut at = Vec::new();
                    for f in r.package_location_refs(&alias_packages(a), st.base_of(a)) {
                        // (r628b) in any space: one through a load door is reached by the route's doors (`ext_window`)
                        if let Some((sp, p)) = st.ref_place(f).filter(|x| x.0 == c || region_door_crossing_on()) {
                            r.place_ref(f, sp, p);
                            at.push((sp, p));
                        }
                    }
                    // (r852) and the cells its packages' Locations are (`package_location_refs` has its lists parsed)
                    if let Some(p) = here.filter(|_| region_door_crossing_on()) {
                        at.extend(r.package_cells(&alias_packages(a), st.base_of(a), a, p.1));
                    }
                    // (r716) and the quest aliases its packages travel to (PLDT 8, placed below): the navmesh window reaches them too
                    {
                        let (aliases, _) = r.package_alias_inputs(&alias_packages(a));
                        for (pkg, alias) in aliases {
                            let q = st.model().package_quest(pkg);
                            let fill = if q == 0 { 0 } else { st.model().start_fill(q, alias) };
                            if let Some(x) = (fill != 0).then(|| st.ref_place(fill)).flatten().filter(|x| x.0 == c || region_door_crossing_on()) {
                                at.push(x);
                            }
                        }
                    }
                    targets.push((a, at));
                }
            }
            // (r716) the quest aliases its actors' packages name (a Location of PLDT 8, a SingleRef of target type 4: MQ305ToAlduin's alias 3,
            // Alduin) resolved by the story's fills (any region), and, in an exterior region (the world index has no positions: r628's
            // rule above), those fills and the references of their SingleRef inputs (a Flee's threat) placed where the story has them:
            // `package_spec` resolves those inputs and the runner follows them. An interior keeps its cell export's places (its own
            // actors are its bodies).
            {
                let mut stack: Vec<u32> = subjects.iter().copied().chain(r.driven_npcs()).flat_map(|f| alias_packages(f)).collect();
                stack.sort_unstable();
                stack.dedup();
                let (aliases, refs) = r.package_alias_inputs(&stack);
                let exterior = !self.cells.contains(&c);
                for (pkg, alias) in aliases {
                    let q = st.model().package_quest(pkg);
                    let fill = if q == 0 { 0 } else { st.model().start_fill(q, alias) };
                    if fill == 0 {
                        r.pkg_alias_refs.remove(&(pkg, alias));
                        continue;
                    }
                    r.pkg_alias_refs.insert((pkg, alias), fill);
                    if let Some((sp, p)) = st.ref_place(fill).filter(|x| exterior || (x.0 != c && region_door_crossing_on() && travel_places_on())) {
                        // (r989, SK_TRAVEL_PLACES) an interior's own meshes with the store's worlds, for a way out to the alias's reference
                        // (Farkas and Ria in Jorrvaskr: C00GiantAttack's alias 5, the giant at Pelagia Farm)
                        if !exterior && !self.ext_cells.contains_key(&c) {
                            if let Some(store) = self.nav.as_ref() {
                                let w = (BTreeSet::new(), BTreeSet::from([c]));
                                r.set_nav_window(store, &w.0, &w.1);
                                self.ext_cells.insert(c, w);
                            }
                        }
                        r.place_ref(fill, sp, p);
                        // (r850) an alias's seat (a SingleRef of target type 4), for each actor whose stack has the package
                        if story_leaves_on() && sp == c {
                            for a in subjects.iter().copied().filter(|&a| alias_packages(a).contains(&pkg)) {
                                r.place_seat(a, fill);
                            }
                        }
                    }
                }
                for f in refs.into_iter().filter(|_| exterior) {
                    if let Some((sp, p)) = st.ref_place(f) {
                        r.place_ref(f, sp, p);
                    }
                }
            }
            // (r861) the story's alias fills for the conditions on package inputs that name them (sk-sim `SK_PACKAGE_ALIAS_INPUTS`), and
            // which subjects it created at run time (no linked reference: `SK_CREATED_NO_LINK`)
            r.set_story_refs(st, subjects.iter().copied());
            r.cond_subjects = subjects;
            r.set_completed(|| st.completed_quests()); // (r900, SK_REGION_QUEST_COMPLETED)
            r.set_vm_vars(force, |w| st.vm_vars(w), || st.stages_done());
        }
        self.ext_targets.extend(targets);
        for (a, p) in places {
            let v = self.ext_targets.entry(a).or_default();
            if !v.contains(&p) {
                v.push(p);
            }
        }
        self.open_ways_out();
    }

    /// (r850, SK_STORY_LEAVES) An interior's navmesh window reaches the places outside it its actors' packages go to now (Hod's log pile
    /// from his house), through the load doors on the way, as an exterior's does (`ext_window`): before, the route had only the cell's own
    /// meshes and the actor stood. Built when such a place is first gone to, and again only when the window it needs changes.
    fn open_ways_out(&mut self) {
        if !story_leaves_on() || !region_door_crossing_on() {
            return;
        }
        let Some(store) = self.nav.clone() else { return };
        let spaces: Vec<u32> = self.regions.keys().copied().filter(|c| self.cells.contains(c)).collect();
        for c in spaces {
            let ways = self.regions[&c].active_ways_out();
            if ways.is_empty() {
                continue;
            }
            let actors: Vec<(u32, [f32; 3])> = ways.iter().map(|w| (w.0, w.1)).collect();
            let to: BTreeMap<u32, Vec<(u32, [f32; 3])>> = ways.into_iter().map(|w| (w.0, w.2)).collect();
            let want = ext_window(&store, (self.doors_now.as_ref().map_or(&store.doors, |d| &d.0), &self.locked), c, &actors, &to, &self.cells, Some(&mut self.chain_memo), &mut self.chain_runs);
            if self.ext_cells.get(&c).is_none_or(|h| !want.0.is_subset(&h.0) || !want.1.is_subset(&h.1)) {
                let n = self.regions.get_mut(&c).unwrap().set_nav_window(&store, &want.0, &want.1);
                println!("interiors: i-{c:08X}: its navmesh reaches out for {}: {n} meshes, {} exterior grid cells, {} interiors", to.keys().map(|f| format!("{f:08X}")).collect::<Vec<_>>().join(" "), want.0.len(), want.1.len());
                self.ext_cells.insert(c, want);
            }
        }
    }

    pub fn drive(&mut self, actor: u32, base: u32, story_place: Option<(u32, [f32; 3])>, held: bool, procedure: &Result<String, String>) -> Driver {
        if held {
            if let Some(c) = self.handed.remove(&actor) {
                if let Some(r) = self.regions.get_mut(&c) {
                    if let Some((e, _, _)) = r.release(actor) {
                        self.released.insert(actor, ((c, [e.pos.x, e.pos.y, e.pos.z]), story_place));
                        self.released_yaw.insert(actor, e.yaw); // (r915, SK_TAKEOVER_STATE: its heading there, for the resume)
                    }
                }
                self.takebacks += 1;
            }
            return Driver::Hold;
        }
        let Some((space, pos)) = story_place else { return Driver::Nobody("the server has no place for it".into()) };
        if let Some(c) = self.handed.get(&actor).copied() {
            if c == space {
                return Driver::Region(c);
            }
            // the story put it in another space (a script's MoveTo): the region lets go, the story's place wins
            if let Some(r) = self.regions.get_mut(&c) {
                r.release(actor);
            }
            self.handed.remove(&actor);
            self.takebacks += 1;
        }
        if !region_handover_on() {
            return Driver::Nobody("the hand-over is off (SK_REGION_HANDOVER=0)".into());
        }
        let Some(r) = self.regions.get_mut(&space) else {
            return Driver::Nobody(if self.is_interior(space) { "no region for its interior (the cap)".into() } else { "its space has no interior region (an exterior: streamnpcs' regions skip alias actors)".into() });
        };
        // (r850) an exterior region has the seats its actors' packages name (`place_ref`), no cell export's markers
        let furniture = r.sandbox_refs().2 > 0 || story_leaves_on() && r.has_placed_seat(actor);
        if let Err(why) = region_takes_alias(false, procedure, furniture) {
            return Driver::Nobody(why);
        }
        if r.driven_npcs().len() >= MAX_ACTORS {
            return Driver::Nobody(format!("the region drives {MAX_ACTORS} already (the cap)"));
        }
        // the server's current place: the story's if it moved the actor since the region let go, else the region's last
        let was_yaw = self.released_yaw.remove(&actor);
        let (at, resumed) = match self.released.remove(&actor) {
            Some(((s, p), Some((s0, p0)))) if s == space && s0 == space && dist(&p0, &pos) <= 1.0 => (p, true),
            _ => (pos, false),
        };
        // (r534) the region runs an actor's package only where its collision has a floor under it: with none within ADOPT_GROUND (a
        // hole in the data, a seed under the floor) its sim would walk it out of the world on the server alone (build 404: Arngeir at z
        // -24971 while every game showed him by the players). The server keeps it all the same (never its game's): the region takes it
        // held standing at the hand-over's place (the region's `hold`: its placed pose, no package moves, no gravity), named once and
        // counted (`void_holds`; the census pins it at 0). With the floor there (a current export) it runs its package as before.
        // (r989, SK_GROUND_SEAM) a body is wider than a line: on the seam of two floor tiles (Shroud Hearth Barrow's 0006F88F stands on
        // x = -2176, 17 tiles of 128) the line down his centre passes between them, with the floor 8 units to each side at his feet
        let floor = |dx: f32, dy: f32| r.ground_within(Vec3::new(at[0] + dx, at[1] + dy, at[2]), ADOPT_GROUND);
        // (r1137, SK_HOLD_LOADED_GROUND) a hole is a place the region's collision HAS and has no floor in; round an actor about to be
        // adopted its cells come later (`ext_collision` below, on a thread on the live server), and "not in yet" is no hole: he is adopted
        // on the navmesh's ground until they are in, as the first actor of a region is (Delphine's r968 walk). One whose race flies is
        // judged as before: he is in the air by the story's word (Alduin over Helgen), his flight is flyers.rs's, never a walk
        let races = sk_sim::races::Races::installed();
        let flies = races.npcs.get(&base).and_then(|x| races.get(*x)).is_some_and(|x| x.flags & crate::flyers::RACE_FLIES != 0);
        let known = !hold_loaded_ground_on() || flies || r.ground_covers(Vec3::new(at[0], at[1], at[2]));
        let void = known && floor(0.0, 0.0) == Some(false) && !(ground_seam_on() && [(SEAM, 0.0), (-SEAM, 0.0), (0.0, SEAM), (0.0, -SEAM)].iter().any(|d| floor(d.0, d.1) == Some(true)));
        if void {
            if !self.void_holds.contains(&(space, actor)) {
                self.void_holds.push((space, actor));
                println!("interiors: {actor:08X}: held standing at ({:.0}, {:.0}, {:.0}), the server's: no ground within {ADOPT_GROUND:.0} units under it in the region's collision (a hole in the data: regenerate the cell's collision export) (the void hold)", at[0], at[1], at[2]);
            }
            r.hold.insert(actor);
        } else {
            r.hold.remove(&actor);
        }
        // (r628) an exterior region walks on its space's navmesh round the actors it drives and this one (5 x 5 grid cells each)
        if !self.cells.contains(&space) {
            if let Some(store) = self.nav.as_ref() {
                // each actor's window: the grid cells of the box round it and its packages' Location references, 2 cells wider (a
                // Travel's whole way across exterior cells: Irileth's MQ104 walk from Whiterun's gate to the western watchtower)
                let mine: Vec<(u32, [f32; 3])> = r.driven_places().iter().map(|x| (x.0, x.2)).chain(std::iter::once((actor, at))).collect();
                let memo = ext_window_memo_on().then_some(&mut self.chain_memo); // (r809, SK_EXT_WINDOW_MEMO)
                let want = ext_window(store, (self.doors_now.as_ref().map_or(&store.doors, |d| &d.0), &self.locked), space, &mine, &self.ext_targets, &self.cells, memo, &mut self.chain_runs);
                if self.ext_cells.get(&space) != Some(&want) {
                    if region_door_crossing_on() {
                        r.set_nav_window(store, &want.0, &want.1);
                    } else {
                        let own: BTreeSet<(i32, i32)> = want.0.iter().filter(|g| g.0 == space).map(|g| (g.1, g.2)).collect();
                        r.set_exterior_nav(store, &own);
                    }
                    if crate::simhost::sandbox_anywhere_on() {
                        r.load_exterior_objects(want.0.iter().filter(|g| g.0 == space).map(|g| (g.1 as i16, g.2 as i16)).collect::<Vec<_>>().into_iter());
                    }
                    self.ext_cells.insert(space, want);
                }
            }
        }
        self.ext_collision(space, Some(at));
        let Some(r) = self.regions.get_mut(&space) else { return Driver::Nobody("its region is gone".into()) };
        let at = if self.cells.contains(&space) { at } else { ext_on_ground(r, space, at) };
        // (r915, SK_TAKEOVER_STATE) from what the server holds of it: its heading, and the furniture it is in (simhost `adopt`)
        // (a resume where the region let it go for a hold: the heading it had there)
        let held = self.held.get(&actor).copied().filter(|_| r.takeover_state).unwrap_or_default();
        let yaw = held.yaw.or(was_yaw.filter(|_| resumed && r.takeover_state)).unwrap_or(0.0);
        let e = Entity::new(actor as sk_sim::state::EntityId, Kind::Npc, actor, Vec3::new(at[0], at[1], at[2]), yaw);
        if held.seat != 0 {
            r.takeover_seats.insert(actor, held.seat);
        }
        let got = r.adopt(vec![(e, base, space)], &|_, _| None);
        r.takeover_seats.remove(&actor);
        if got.contains(&actor) {
            self.handed.insert(actor, space);
            self.handovers += 1;
            Driver::Region(space)
        } else {
            Driver::Nobody(r.legacy.get(&actor).cloned().unwrap_or_else(|| "the region's package selection refused it".into()))
        }
    }

    /// (r1061, streamnpcs.rs `SK_ALIAS_PACKAGE_FIRST`) An exterior alias region takes `e` from the streamed region that just let it go: where
    /// it stands, its heading, the furniture it sits in (`drive` with the hand-over's place, not the story's older one).
    pub fn take_over(&mut self, e: &Entity, base: u32, space: u32, procedure: &Result<String, String>) -> Driver {
        let f = e.form;
        self.released.remove(&f);
        self.released_yaw.remove(&f);
        let seat = if e.has(sk_sim::state::flag::SEATED) { e.ai.target } else { 0 };
        self.held.insert(f, Held { seat, yaw: Some(e.yaw) });
        self.drive(f, base, Some((space, [e.pos.x, e.pos.y, e.pos.z])), false, procedure)
    }

    /// (round 369) The NPCs world.txt places in `cell`: (reference, base, placed position, disabled as placed). Made with the
    /// region's parts (`Region::interior_parts`, off the tick thread: round 369c), kept while the region lives.
    pub fn residents(&self, cell: u32) -> &[(u32, u32, [f32; 3], bool)] {
        self.residents.get(&cell).map_or(&[], |v| v.as_slice())
    }

    /// (round 369, `SK_REGION_RESIDENTS`) Every NPC of `cell`'s interior its region does not drive yet, as offers: the references
    /// placed there and those a game reports there (`reported`: form, base, position), at most `MAX_ACTORS` a call. Its place is the
    /// hand-over's: where a game shows it now (no jump on any screen), else the story's, else where it is placed. Its procedure is
    /// the engine's package selection over its own list (`Region::procedure_of`: the exteriors' rule), refused by
    /// `region_takes_resident`. `story`: (the story's place for it, enabled as the story has it; None: the story never touched it).
    /// `skip`: another driver has it (an alias, a fight, the sim, dead). Empty with the switch off or no region.
    pub fn resident_offers(&mut self, cell: u32, reported: &[(u32, u32, [f32; 3])], story: &dyn Fn(u32) -> (Option<(u32, [f32; 3])>, Option<bool>), skip: &dyn Fn(u32) -> bool) -> Vec<Offer> {
        let mut out = Vec::new();
        let cands = self.resident_cands(cell, reported, story);
        let furniture = self.regions.get(&cell).is_some_and(|reg| reg.sandbox_refs().2 > 0);
        for (r, (b, p, en)) in cands {
            if self.handed.contains_key(&r) || skip(r) || out.len() >= MAX_ACTORS {
                continue;
            }
            let Some(reg) = self.regions.get_mut(&cell) else { break };
            let procedure = match region_takes_resident(r, en, &Ok("Sandbox".into()), true) {
                Err(why) => Err(why), // (a temporary or disabled one: the engine's selection is not asked)
                Ok(()) => reg.procedure_of(r, b, cell, &[]).map(|x| x.1),
            };
            let procedure = match region_takes_resident(r, en, &procedure, furniture) {
                Err(why) if procedure.is_ok() => Err(why),
                _ => procedure,
            };
            out.push(Offer { actor: r, base: b, place: (cell, p), procedure });
        }
        out
    }

    /// (r1090, SK_RESIDENT_FACTS_FIRST) The story's facts for the residents of `cell` about to be offered for the first time (or again, after a
    /// fight had them), before `resident_offers` judges their packages: their own actor values, faction ranks and the rest their conditions
    /// read (`Region::vm_var_wants`), as the streamed exteriors' regions ask since r849. `hand_story` comes after the judgement, so without
    /// this a newcomer's first offer is always judged on facts nobody asked for. Nothing is asked when no candidate is new. -> how many were
    pub fn resident_facts(&mut self, cell: u32, reported: &[(u32, u32, [f32; 3])], story: &dyn Fn(u32) -> (Option<(u32, [f32; 3])>, Option<bool>), skip: &dyn Fn(u32) -> bool, st: &crate::story::Story) -> usize {
        if !self.facts_first.unwrap_or_else(resident_facts_first_on) {
            return 0;
        }
        let cands = self.resident_cands(cell, reported, story);
        let Some(reg) = self.regions.get(&cell) else { return 0 };
        let new: Vec<(u32, u32)> = cands
            .into_iter()
            .filter(|(r, (_, _, en))| !self.handed.contains_key(r) && !reg.cond_subjects.contains(r) && region_takes_resident(*r, *en, &Ok("Sandbox".into()), true).is_ok() && !skip(*r))
            .map(|(r, (b, _, _))| (r, b))
            .take(MAX_ACTORS)
            .collect();
        let Some(reg) = self.regions.get_mut(&cell).filter(|_| !new.is_empty()) else { return 0 };
        for &(r, b) in &new {
            let _ = reg.prepare_procedure(b, &[]); // (no export: `procedure_of` says so)
            reg.cond_subjects.insert(r);
        }
        let subjects = reg.cond_subjects.clone();
        reg.set_story_refs(st, subjects);
        reg.set_completed(|| st.completed_quests());
        reg.set_vm_vars(true, |w| st.vm_vars(w), || st.stages_done());
        new.len()
    }

    /// The NPCs `resident_offers` is about: actor -> (base, the hand-over's place, enabled).
    fn resident_cands(&self, cell: u32, reported: &[(u32, u32, [f32; 3])], story: &dyn Fn(u32) -> (Option<(u32, [f32; 3])>, Option<bool>)) -> BTreeMap<u32, (u32, [f32; 3], bool)> {
        // (r628) an exterior space's region takes alias actors only: its other NPCs are streamnpcs' regions'
        if !region_residents_on() || !self.regions.contains_key(&cell) || !self.is_interior(cell) {
            return BTreeMap::new();
        }
        let placed = self.residents(cell).to_vec();
        let mut cands: BTreeMap<u32, (u32, [f32; 3], bool)> = BTreeMap::new(); // actor -> (base, the hand-over's place, enabled)
        for (r, b, p, off) in placed {
            let (sp, en) = story(r);
            match sp {
                Some((s, _)) if s != cell => continue, // the story has it elsewhere now (a script's move)
                sp => cands.insert(r, (b, sp.map_or(p, |x| x.1), en.unwrap_or(!off))),
            };
        }
        for &(r, b, p) in reported {
            let en = story(r).1.unwrap_or(true);
            cands.insert(r, (b, p, en)); // a game shows it here: its place there is the hand-over's
        }
        cands
    }

    /// (round 436, the foe census) The last reason `actor`'s region refused it (`drive`'s words), while it stands refused.
    pub fn refusal_of(&self, actor: u32) -> Option<&str> {
        self.refusal_said.get(&actor).map(String::as_str)
    }

    /// (round 369) Is this refusal of `actor` news (the first, or another reason than the last said)? A taken actor's is forgotten.
    pub fn refusal_news(&mut self, actor: u32, why: Option<&str>) -> bool {
        match why {
            None => {
                self.refusal_said.remove(&actor);
                false
            }
            Some(w) if self.refusal_said.get(&actor).map(String::as_str) == Some(w) => false,
            Some(w) => {
                if self.refusal_said.len() >= 4 * MAX_ACTORS * MAX_REGIONS {
                    self.refusal_said.clear();
                }
                self.refusal_said.insert(actor, w.to_string());
                true
            }
        }
    }

    /// Where the region had `actor` when a story hold took it.
    pub fn released_place(&self, actor: u32) -> Option<(u32, [f32; 3])> {
        self.released.get(&actor).map(|r| r.0)
    }

    /// (r1161, storyfacts.rs `SK_CREATED_FILED_WHERE_OFF`) Where a region let `actor` go, while the story has not moved it since (`story`: its place
    /// there now): the rule by which `drive` resumes one. None: it was never let go by a story hold, or its script moved it, so the story's place is it.
    pub fn let_go_place(&self, actor: u32, story: Option<(u32, [f32; 3])>) -> Option<(u32, [f32; 3])> {
        let (at, then) = self.released.get(&actor)?;
        let ((s0, p0), (s, p)) = ((*then)?, story?);
        (s0 == s && dist(&p0, &p) <= 1.0).then_some(*at)
    }

    /// One step of every region (`now`: seconds on the server's clock). What the games are told: each region's NPC batch (kNpcBatch,
    /// its cell the space: a stream) and its NPCs' facts (seat, hand, life: the state pipeline), as the streamed exteriors' regions.
    pub fn advance(&mut self, now: f64) -> Vec<crate::fights::Out> {
        let t0 = std::time::Instant::now();
        let mut outs = Vec::new();
        let mut doors: Vec<(u32, u32, u32)> = Vec::new();
        let ext: Vec<u32> = self.regions.keys().copied().filter(|c| !self.cells.contains(c)).collect();
        for c in ext {
            let _w = sk_sim::worklog::span("exterior collision", || format!("{c:08X}")); // (r988: a measure)
            self.ext_collision(c, None);
        }
        let clock_now = region_clock_now_on();
        for (&c, r) in self.regions.iter_mut() {
            let mut out = Vec::new();
            // (r817, 12-17, SK_REGION_CLOCK_NOW) a region's first pass: from the server's present (on), or every tick since the
            // server started (off: the catch-up, said once when it is more than a pass)
            if r.clock_unstarted() {
                let due = (now * sk_sim::TICK_HZ as f64) as u64;
                if clock_now {
                    if let Some(skipped) = r.start_clock_at(now) {
                        if skipped > 0 {
                            println!("interiors: i-{c:08X}: its clock starts at the server's present ({now:.2} s): {skipped} ticks not replayed (SK_REGION_CLOCK_NOW)");
                        }
                    }
                } else if due > 108 {
                    println!("interiors: i-{c:08X}: its clock starts at tick 0: {due} ticks ({now:.1} s) to catch up, 108 a pass (SK_REGION_CLOCK_NOW=1: from the present)");
                }
            }
            {
                let _w = sk_sim::worklog::span("region advance", || format!("{c:08X} (interiors')")); // (r988: a measure)
                r.advance(now, &mut out);
            }
            doors.extend(r.take_door_crossings().into_iter().map(|(f, d)| (c, f, d)));
            self.activations.extend(r.take_activations());
            self.seats_loaded.append(&mut r.seats_loaded); // (r1028)
            self.void_holds.extend(r.void_holds.drain(..).map(|f| (c, f)));
            for o in out {
                if let Some((door, open)) = crate::regiondoors::moved(&o) {
                    outs.push(crate::fights::Out::Fact("door", door, open, c)); // (r964, SK_SERVER_DOORS)
                }
                match o {
                    crate::simhost::Out::Batch(bytes) => outs.push(crate::fights::Out::Batch(c, bytes)),
                    crate::simhost::Out::Fact(cls, form, v) => outs.push(crate::fights::Out::Fact(cls, form, v, c)),
                    crate::simhost::Out::Show(s) => outs.push(crate::fights::Out::Show(c, s)), // (r871)
                    _ => {}
                }
            }
        }
        if region_door_crossing_on() {
            for (c, f, d) in doors {
                self.cross(c, f, d);
            }
        }
        self.tick_us += t0.elapsed().as_micros() as u64;
        self.ticks += 1;
        outs
    }

    /// (r628b) `form`, driven by `from`'s region, reached load `door` on its Travel's route: through it, as the engine's actor uses a load
    /// door on its path (AI.md 7.1-7.2: the route's legs end at the doors; the actor comes out at the door's teleport point). The region
    /// of the space it comes out in (a player is there) takes it at once, with its alias packages and its packages' placed references,
    /// and its Travel goes on from there. No region there (no player in that space): let go at the far side (`released`), the story's
    /// place for it. Either way the caller tells the story (`take_crossed`).
    /// (r854) With the streamed exteriors beside (`beside_streamed`) every way through is theirs to end (`take_at_doors`): they run an
    /// exterior's own NPCs, and they know who is where with no player near.
    /// (r1099) So they are kept at the door here (`at_doors`) and taken through by streamnpcs.rs `through_door`, in the same pass.
    fn cross(&mut self, from: u32, form: u32, door: u32) {
        if self.beside_streamed {
            self.at_doors.push((from, form, door));
            return;
        }
        let Some(store) = self.nav.clone() else { return };
        if self.shut_to(form, door, &store) {
            return;
        }
        let Some(r) = self.regions.get_mut(&from) else { return };
        let Some(t) = leave_through(&store, r, from, form, door) else { return };
        self.handed.remove(&form);
        self.takebacks += 1;
        self.crossed.push((form, t.space, t.pos));
        if let Err(t) = self.enter(t) {
            self.released.insert(form, ((t.space, t.pos), None));
        }
    }

    /// (r854) Is load `door` locked to `form`? The story's locks (a lock only a placement shut is not in its model: open here, as before),
    /// but to its owner (the lock rule of LockDoors, AI.md 17: who owns a door is not stopped by it): he waits at it.
    pub fn shut_to(&mut self, form: u32, door: u32, store: &sk_sim::nav::store::Store) -> bool {
        let other = store.doors.get(&door).map_or(0, |d| d.dest);
        if !self.locked.contains(&door) && !self.locked.contains(&other) {
            return false;
        }
        if self.let_by.contains(&(form, door)) {
            return false;
        }
        if self.waits_at.insert((form, door)) {
            println!("interiors: {form:08X} waits at load door {door:08X} (its other side {other:08X}): it is locked");
        }
        true
    }

    /// (r972) Each exterior alias region's collision has the story's references as they are now: one a script disabled, or a gate it raised,
    /// is no wall (`createdfoes::held_open`, the one answer the fights' worlds take). The bank holds every cell as the plugin placed it.
    fn follow_story_statics(&mut self, m: &crate::papyrus::model::Model) {
        if !exterior_story_statics_on() {
            return;
        }
        for (space, (placed, held)) in &mut self.col_placed {
            let Some(r) = self.regions.get_mut(space) else { continue };
            let now = crate::createdfoes::held_open(m, placed.iter().copied());
            if held.as_ref() != Some(&now) {
                r.set_held_open(&now);
                *held = Some(now);
            }
        }
    }

    /// (r854) The story's locks now, and which of those who wait at a locked load door own it (by base or faction: `shut_to`).
    pub fn hand_locks(&mut self, st: &crate::story::Story) {
        let m = st.model();
        let (Some(w), Some(store)) = (self.world.as_ref(), self.nav.as_ref()) else { return };
        // the locked ones: the engine's extra cost (AI.md 7.2)
        let now: BTreeSet<u32> = store.doors.keys().copied().filter(|f| m.refs.get(f).is_some_and(|r| r.locked)).collect();
        if *self.locked != now {
            self.chain_memo.clear();
            self.locked = std::sync::Arc::new(now);
        }
        // the disabled ones, as the story has them now: no door. The engine's search skips a door whose reference has flag 0x800, which on a
        // loaded reference is its present state, not only the plugin's; the far side with it (Whiterun's Underforge tunnel 0006767E leads to
        // 0006767F, disabled until the Companions' story enables it: by straight distance it was every guard's way out of the city)
        let gone: BTreeSet<u32> = store.doors.iter().filter(|(&f, d)| !st.ref_enabled(f) || d.dest != 0 && !st.ref_enabled(d.dest)).map(|(&f, _)| f).collect();
        if self.doors_now.is_none() || self.doors_gone != gone {
            self.chain_memo.clear();
            let mut doors = store.doors.clone();
            doors.retain(|f, _| !gone.contains(f));
            for d in doors.values_mut() {
                d.flags &= !sk_sim::nav::infos::INITIALLY_DISABLED; // (enabled now)
            }
            let mut worlds = store.worlds.clone();
            worlds.entry(0x3C).or_insert(0xD74);
            self.doors_now = Some(std::sync::Arc::new((doors, worlds)));
            self.doors_gone = gone;
        }
        for r in self.regions.values_mut() {
            r.set_doors_now(self.doors_now.as_ref().unwrap());
        }
        for r in self.regions.values_mut() {
            r.set_locked_doors(&self.locked);
        }
        for &(f, d) in &self.waits_at {
            let other = store.doors.get(&d).map_or(0, |x| x.dest);
            let owns = |o: u32| o == st.base_of(f) || m.faction_rank_known(f, o).is_ok_and(|r| r >= 0);
            if [d, other].iter().any(|x| w.owner.get(x).is_some_and(|&o| owns(o))) {
                self.let_by.insert((f, d));
            }
        }
        let locked = &self.locked;
        self.waits_at.retain(|(_, d)| locked.contains(d) || store.doors.get(d).is_some_and(|x| locked.contains(&x.dest)));
    }

    /// (r854) An actor who came through a load door goes on in the region of the space he came out in (an interior's, an exterior alias
    /// region's). Err: no region there, or it refused him: the caller keeps him at the far side.
    pub fn enter(&mut self, t: Through) -> Result<(), Through> {
        let (form, dest, pos) = (t.form, t.space, t.pos);
        let Some(r2) = self.regions.get_mut(&dest) else { return Err(t) };
        if !t.stack.is_empty() {
            r2.alias_packages.insert(form, t.stack.clone());
            r2.ensure_alias_packages(&t.stack);
        }
        for &(x, (sp, p)) in &t.refs {
            r2.place_ref(x, sp, p);
            if sp == dest {
                r2.place_seat(form, x);
            }
        }
        if let Some(store) = self.nav.clone().filter(|_| !self.cells.contains(&dest) || !self.beside_streamed) {
            let mine: Vec<(u32, [f32; 3])> = r2.driven_places().iter().map(|x| (x.0, x.2)).chain(std::iter::once((form, pos))).collect();
            let memo = ext_window_memo_on().then_some(&mut self.chain_memo); // (r809, SK_EXT_WINDOW_MEMO)
            let want = ext_window(&store, (self.doors_now.as_ref().map_or(&store.doors, |d| &d.0), &self.locked), dest, &mine, &self.ext_targets, &self.cells, memo, &mut self.chain_runs);
            if self.ext_cells.get(&dest) != Some(&want) {
                r2.set_nav_window(&store, &want.0, &want.1);
                self.ext_cells.insert(dest, want);
            }
        }
        self.ext_collision(dest, Some(pos));
        let Some(r2) = self.regions.get_mut(&dest) else { return Err(t) };
        let pos = if self.cells.contains(&dest) { pos } else { ext_on_ground(r2, dest, pos) };
        let e = Entity::new(form as sk_sim::state::EntityId, Kind::Npc, form, Vec3::new(pos[0], pos[1], pos[2]), t.yaw);
        r2.legacy.remove(&form);
        if !r2.adopt(vec![(e, t.base, dest)], &|_, _| None).contains(&form) {
            println!("interiors: {form:08X}: {dest:08X}'s region did not take him at the door: {}", r2.legacy.get(&form).map_or("no reason given", |w| w.as_str()));
            return Err(t);
        }
        self.released.remove(&form);
        self.handed.insert(form, dest);
        self.handovers += 1;
        Ok(())
    }

    /// (r854) The navmesh a streamed exterior's region needs for its actors' ways out of it (`ext_window`, as the alias regions').
    pub fn ways_window(&mut self, space: u32, ways: Vec<(u32, [f32; 3], Vec<(u32, [f32; 3])>)>) -> (BTreeSet<(u32, i32, i32)>, BTreeSet<u32>) {
        let Some(store) = self.nav.clone().filter(|_| !ways.is_empty()) else { return Default::default() };
        let actors: Vec<(u32, [f32; 3])> = ways.iter().map(|w| (w.0, w.1)).collect();
        let to: BTreeMap<u32, Vec<(u32, [f32; 3])>> = ways.into_iter().map(|w| (w.0, w.2)).collect();
        ext_window(&store, (self.doors_now.as_ref().map_or(&store.doors, |d| &d.0), &self.locked), space, &actors, &to, &self.cells, Some(&mut self.chain_memo), &mut self.chain_runs)
    }

    /// (r854) `form` came out of a load door, or was found, at `pos` in `space`: the story's place follows (`take_crossed`).
    pub fn note_crossed(&mut self, form: u32, space: u32, pos: [f32; 3]) {
        self.crossed.push((form, space, pos));
    }

    /// (r854; r1099: before they go through) The actors at a load door since the last call (space, form, door), for the streamed exteriors to
    /// take through (`beside_streamed`).
    pub fn take_at_doors(&mut self) -> Vec<(u32, u32, u32)> {
        std::mem::take(&mut self.at_doors)
    }

    /// (r1099) `form` has left `from`'s region through a load door: it is not handed there (the far side's hand-over stands).
    pub fn note_left(&mut self, from: u32, form: u32) {
        if self.handed.get(&form) == Some(&from) {
            self.handed.remove(&form);
        }
        self.takebacks += 1;
    }

    /// (r1099, SK_DOOR_FACTS_FIRST) The story's facts for `t`, about to come out of a load door in the interior `t.space`, before its region
    /// judges his packages (`Region::newcomer_facts`).
    pub fn newcomer_facts(&mut self, t: &Through, facts: &dyn Fn(&[(u32, String)]) -> Option<sk_sim::worlddata::StoryFacts>) {
        if let Some(r) = self.regions.get_mut(&t.space).filter(|r| !r.cond_subjects.contains(&t.form)) {
            r.newcomer_facts(&[(t.form, t.base)], &t.stack, facts);
        }
    }

    /// (r854) Where one comes out in interior `to` on his way from `at` in `from`: the last load door's far side.
    pub fn way_in(&self, from: u32, at: [f32; 3], to: u32) -> Option<([f32; 3], f32)> {
        let store = self.nav.as_ref()?;
        let nav = |w: u32| store.worlds.get(&w).copied().or((w == 0x3C).then_some(0xD74)).unwrap_or(w);
        let chain = sk_sim::nav::route::door_chain_in(self.doors_now.as_ref().map_or(&store.doors, |d| &d.0), nav(from), at, nav(to), &|d| self.locked.contains(&d))?;
        chain.last().and_then(|d| store.doors.get(d)).map(|d| (d.dest_pos, d.dest_rot_z))
    }

    /// (r628b) Each exterior alias region's collision: the bank's cells round the actors it drives (`exterior_alias_collision_on`);
    /// (r632) and its navmesh window's ground under it where that has nothing (`exterior_alias_ground_on`), rebuilt when either the
    /// cells or the window change. `extra`: an actor about to be adopted there (its place).
    fn ext_collision(&mut self, space: u32, extra: Option<[f32; 3]>) {
        let real = !REAL_GROUND_NOT_YET.contains(&space) || sk_sim::charproxy::step_own_shape_on();
        let (col, ground) = (exterior_alias_collision_on() && real, exterior_alias_ground_on());
        if !(col || ground) || self.cells.contains(&space) {
            return;
        }
        let bank = if col { self.bank.get_or_insert_with(|| sk_sim::cellbank::find_bank().and_then(|d| sk_sim::cellbank::Bank::open(&d, 256).ok()).map(std::sync::Arc::new)).clone() } else { None };
        let window = self.ext_cells.get(&space).cloned().filter(|_| ground);
        let Some(r) = self.regions.get_mut(&space) else { return };
        let g = |v: f32| (v / 4096.0).floor() as i32;
        let want: BTreeSet<(i32, i32)> = if bank.is_some() {
            let at: BTreeSet<(i32, i32)> = r.driven_places().iter().map(|x| x.2).chain(extra).map(|p| (g(p[0]), g(p[1]))).collect();
            at.iter().flat_map(|&(x, y)| (-2..=2).flat_map(move |dx| (-2..=2).map(move |dy| (x + dx, y + dy)))).collect()
        } else {
            BTreeSet::new()
        };
        let had = self.col_cells.get(&space).cloned();
        let old = had.as_ref().map(|h| h.0.clone()).unwrap_or_default();
        // (r968) the live server's builds leave its tick thread: the region keeps the collision it has (its actors are 2 cells inside it)
        // until the new one is done, seen through the journal as every background build
        let mut built: Option<Option<sk_sim::phys::CellWorld>> = None;
        let cells = match &bank {
            Some(b) if self.asynchronous && background_builds_on() => {
                let mut cells = old.clone();
                // (put in between the steps, `extra` None: an adoption moves no other actor)
                if extra.is_none() && self.col_jobs.get(&space).is_some_and(|j| crate::journal::ready(&format!("exterior-collision-{space:08X}"), || j.1.is_finished())) {
                    let (of, job) = self.col_jobs.remove(&space).unwrap();
                    built = Some(sk_sim::phys::join_build(job).unwrap_or(None));
                    cells = of;
                }
                if cells != want && !want.is_empty() && !self.col_jobs.contains_key(&space) {
                    let (b, of) = (b.clone(), want.clone());
                    self.col_jobs.insert(space, (want, std::thread::spawn(move || ext_cells_world(&b, space, &of))));
                }
                cells
            }
            _ => want,
        };
        let key = (cells, window);
        if had.as_ref() == Some(&key) && built.is_none() {
            return;
        }
        // (the same cells over another navmesh window: the world built for them, from its key)
        let inner = built.unwrap_or_else(|| {
            let b = bank.as_deref().filter(|_| !key.0.is_empty())?;
            let kept = self.col_keys.get(&space).filter(|_| key.0 == old).and_then(|k| sk_sim::phys::CellWorld::cached(*k).ok());
            match kept {
                Some(w) => Some(w.with_extent(key.0.iter().copied().filter(|&(x, y)| b.has(&sk_sim::cellbank::CellKey { world: space, x, y })).collect())),
                None => ext_cells_world(b, space, &key.0),
            }
        });
        match &inner {
            Some(w) => self.col_keys.insert(space, w.collision_key()),
            None => self.col_keys.remove(&space),
        };
        // (r964, SK_SERVER_DOORS; merged with r968) the doors of the cells its collision has now: from the bank, which the build has read
        let door_cells: Vec<_> = bank.iter().flat_map(|b| key.0.iter().filter_map(|&(x, y)| b.get(&sk_sim::cellbank::CellKey { world: space, x, y }))).collect();
        let nav = self.nav.clone();
        let mut placed: Vec<u32> = door_cells.iter().flat_map(|c| c.placed.iter().map(|p| p.form)).collect();
        placed.sort_unstable();
        placed.dedup();
        self.col_placed.insert(space, (placed, None));
        r.seat_doors(door_cells.iter().flat_map(|c| &c.doors), |f| nav.as_ref().is_some_and(|n| n.doors.contains_key(&f)));
        r.seat_gates(crate::regiongates::placed_in(door_cells.iter().map(|c| &**c))); // (r970, SK_SERVER_GATES) and their gates, of the same cells
        // (no cell of this space in the bank: the open world under the navmesh's ground)
        let some = inner.is_some();
        let inner: Box<dyn sk_sim::world::World> = match inner {
            Some(w) => Box::new(w),
            None => Box::new(sk_sim::world::Open),
        };
        match r.nav_set().filter(|_| ground) {
            Some(set) => r.set_world(Box::new(sk_sim::nav::ground::NavGround::new(inner, set, space))),
            None if some => r.set_world(inner),
            None => {}
        }
        // (r968) those it is the first collision under stand on it from now on
        let came: BTreeSet<(i32, i32)> = key.0.difference(&old).copied().collect();
        if some && !came.is_empty() {
            r.stand_on_collision(&came, FLOOR_LIFT, ADOPT_GROUND);
        }
        self.col_cells.insert(space, key);
    }

    /// (r968) The exterior region `space`'s collision: the grid cells it has now, and whether more is being built off the tick thread.
    pub fn exterior_collision(&self, space: u32) -> (usize, bool) {
        (self.col_cells.get(&space).map_or(0, |c| c.0.len()), self.col_jobs.contains_key(&space))
    }

    /// (r968, r977) The exterior collisions being built off the tick thread. For tests, which wait for them themselves (r809) so that a run's
    /// steps do not depend on the machine's load; the server asks each one through the journal (`journal::ready`, the lint in one_clock.rs).
    pub fn exterior_builds(&self) -> impl Iterator<Item = &std::thread::JoinHandle<Option<sk_sim::phys::CellWorld>>> {
        self.col_jobs.values().map(|j| &j.1)
    }

    /// (r628b) The space a navmesh space names: a worldspace for a persistent cell (all.sknav's worlds table; 00000D74 is Tamriel), else
    /// the space itself (an interior cell).
    fn space_of_nav(&self, nav: u32) -> u32 {
        self.nav.as_ref().and_then(|s| s.worlds.iter().find(|(_, &c)| c == nav).map(|(&w, _)| w)).or((nav == 0xD74).then_some(0x3C)).unwrap_or(nav)
    }

    /// (r628b) The actors an exterior region took through a load door since the last call: (form, space, position) where each came out.
    pub fn take_crossed(&mut self) -> Vec<(u32, u32, [f32; 3])> {
        std::mem::take(&mut self.crossed)
    }

    /// (r850) The activations the regions' actors made since the last call (their packages' Activate procedures: actor, target, count).
    pub fn take_activations(&mut self) -> Vec<(u32, u32, i32)> {
        std::mem::take(&mut self.activations)
    }

    /// Restart: every region is gone with the process; the story's holds and places survive (the ledger). Built again by `sync`.
    pub fn restart(&mut self) {
        self.regions.clear();
        self.handed.clear();
        self.released.clear();
    }
}

/// (r534) How far under a hand-over's place a region looks for its floor (units): a body stands on it, a stair's riser is under it.
pub const ADOPT_GROUND: f32 = 200.0;

fn dist(a: &[f32; 3], b: &[f32; 3]) -> f32 {
    ((a[0] - b[0]).powi(2) + (a[1] - b[1]).powi(2) + (a[2] - b[2]).powi(2)).sqrt()
}

#[cfg(test)]
mod tests {
    use super::*;

    pub const HIGH_HROTHGAR: u32 = 0x87764;
    pub const DRAGONSREACH: u32 = 0x165A3;

    /// (r968) The worldspaces still on the navmesh's height (`REAL_GROUND_NOT_YET`): the list only goes down. One more is a walker to
    /// fix, never an entry to add; when the step test is ported it is 0.
    #[test]
    fn r968_real_ground_not_yet_only_goes_down() {
        const PINNED: usize = 1;
        assert_eq!(REAL_GROUND_NOT_YET.len(), PINNED, "only goes down: {REAL_GROUND_NOT_YET:08X?}");
        assert_eq!(REAL_GROUND_NOT_YET, &[0x0002_EE41], "Sovngarde alone");
    }

    /// (r731) The regions' offer of a running quest's alias actor: within NEAR of a member in its space (round 273); beyond it, when a
    /// member is anywhere in the same interior (leg 03's boss 14,300 from the Sanctum's entry); never for an exterior beyond NEAR, another
    /// space, or space 0. (r736: the switch's off case, round 273's NEAR alone, is gone with it.)
    #[test]
    fn r731_an_alias_actor_anywhere_in_a_members_interior_is_offered_with_the_switch() {
        const SANCTUM: u32 = 0x371DD;
        const TAMRIEL: u32 = 0x3C;
        let boss = [-7167.8, -432.5, 603.7];
        let entry = [(SANCTUM, [6913.0, 2207.0, -625.0])];
        let by_him = [(SANCTUM, [-7000.0, -300.0, 604.0])];
        assert_eq!(alias_reach(&by_him, SANCTUM, boss, true), AliasReach::Near, "within NEAR");
        assert_eq!(alias_reach(&entry, SANCTUM, boss, true), AliasReach::InCell, "anywhere in the member's interior (14,300 away)");
        assert_eq!(alias_reach(&entry, 0x371DE, boss, true), AliasReach::Away, "another interior: no member there");
        assert_eq!(alias_reach(&[(TAMRIEL, [0.0, 0.0, 0.0])], TAMRIEL, [20000.0, 0.0, 0.0], false), AliasReach::Away, "an exterior beyond NEAR: a game loads only its grid there");
        assert_eq!(alias_reach(&[(0, [0.0; 3])], 0, [20000.0, 0.0, 0.0], true), AliasReach::Away, "space 0: unknown");
        assert_eq!(alias_reach(&[], SANCTUM, boss, true), AliasReach::Away, "no party");
    }

    /// (r869, SK_EXT_LOADED_CELLS) The regions' offer outside: an alias actor in a cell a member's game may hold (the 7 x 7 square round the
    /// member's cell, AI.md 25.5) is offered (`InCell`), as the engine runs every loaded cell's actors (AI.md 19); beyond it, or another
    /// worldspace, it is not. Leg 00's Elenwen 000198BC at (18856, -77808) in Helgen with the party at the keep's exit (r868's
    /// section-00-mq101-560-30: the cells (0, -21) and (4, -21) loading).
    #[test]
    fn r869_an_exterior_alias_in_a_loaded_cell_is_offered() {
        const TAMRIEL: u32 = 0x3C;
        let elenwen = [18856.0, -77808.0, 8470.0];
        let exit = [(TAMRIEL, [9000.0, -83000.0, 8000.0])];
        assert_eq!(alias_reach(&exit, TAMRIEL, elenwen, false), AliasReach::Away, "beyond NEAR: the old rule's");
        assert_eq!(offer_reach(&exit, TAMRIEL, elenwen, false), AliasReach::InCell, "her cell (4, -19) within 3 of the member's (2, -21)");
        assert_eq!(offer_reach(&[(TAMRIEL, [-9000.0, -83000.0, 8000.0])], TAMRIEL, elenwen, false), AliasReach::Away, "cell -3: 7 cells off");
        assert_eq!(offer_reach(&[(0x1A26F, [9000.0, -83000.0, 8000.0])], TAMRIEL, elenwen, false), AliasReach::Away, "another worldspace");
        assert_eq!(offer_reach(&[(TAMRIEL, [18000.0, -78000.0, 8000.0])], TAMRIEL, elenwen, false), AliasReach::Near, "NEAR stays NEAR");
        assert!(in_loaded_cell(&exit, TAMRIEL, [-4096.0 + 9000.0 - 4096.0 * 2.0, -83000.0, 0.0]), "three cells west: held by a lagging centre");
    }

    /// (r731) A game's first claim of an interior alias actor waits for the region's decision: held while the region is there or coming
    /// and has not refused it, granted once it refuses (its census reason said) or after REGION_HOLD_S; never held for a second claim, a
    /// non-alias actor, an exterior, a reporter elsewhere, or with no region coming. (r736: the switch's off case is gone with it.)
    #[test]
    fn r731_a_first_claim_of_an_interior_alias_actor_waits_for_its_region() {
        use crate::streamnpcs::{RegionHold, REGION_HOLD_S};
        let hold = |first, alias, interior, here, coming, refused, since: Option<f64>, now| hold_alias_claim(first, alias, interior, here, coming, refused, since, now);
        assert_eq!(hold(true, true, true, true, true, false, None, 10.0), RegionHold::Hold, "the boss's first report: held");
        assert_eq!(hold(true, true, true, true, true, false, Some(10.0), 10.0 + REGION_HOLD_S - 0.1), RegionHold::Hold);
        assert_eq!(hold(true, true, true, true, true, false, Some(10.0), 10.0 + REGION_HOLD_S), RegionHold::Expired, "no decision in time: granted");
        assert_eq!(hold(true, true, true, true, true, true, Some(10.0), 11.0), RegionHold::No, "refused (an Escort): granted at once");
        assert_eq!(hold(false, true, true, true, true, false, None, 10.0), RegionHold::No, "a game owns it already: the usual rules");
        assert_eq!(hold(true, false, true, true, true, false, None, 10.0), RegionHold::No, "a resident: round 369's offer, no hold");
        assert_eq!(hold(true, true, false, true, true, false, None, 10.0), RegionHold::No, "an exterior: r637's own hold");
        assert_eq!(hold(true, true, true, false, true, false, None, 10.0), RegionHold::No, "the reporter's player elsewhere");
        assert_eq!(hold(true, true, true, true, false, false, None, 10.0), RegionHold::No, "no region coming (the cap): granted");
    }

    #[test]
    fn round273_what_a_region_runs_is_what_its_runner_has() {
        assert_eq!(region_runs(&Ok("Sandbox".into()), false), Ok(()));
        assert_eq!(region_runs(&Ok("Find".into()), false), Ok(()));
        assert_eq!(region_runs(&Ok("Travel".into()), false), Ok(()));
        assert_eq!(region_runs(&Ok("Sit".into()), true), Ok(()));
        assert!(region_runs(&Ok("Sit".into()), false).unwrap_err().contains("no furniture markers"));
        if std::env::var("SK_WAIT_LEAF").is_err() {
            assert!(wait_leaf_on());
            assert_eq!(region_runs(&Ok("Wait".into()), false), Ok(()), "round 278: runner.rs' Wait leaf");
        } else if !wait_leaf_on() {
            assert!(region_runs(&Ok("Wait".into()), false).unwrap_err().contains("SK_WAIT_LEAF=0"));
        }
        // (r852, r850) a procedure whose leaf the runner now has runs while its switch is on (the default); off, the region has no leaf
        for (p, on) in [("Guard", guard_leaf_on()), ("UseIdleMarker", story_leaves_on()), ("Orbit", false), ("ForceGreet", false), ("Follow", story_leaves_on()), ("Escort", escort_leaf_on())] {
            match on {
                true => assert_eq!(region_runs(&Ok(p.into()), true), Ok(()), "{p}: its leaf is on"),
                false => assert!(region_runs(&Ok(p.into()), true).unwrap_err().contains("no leaf"), "{p}"),
            }
        }
        assert_eq!(region_runs(&Ok("Flee".into()), false), Ok(()), "r716: runner.rs' Flee leaf (AI.md 25.3)");
        assert!(region_runs(&Err("GetInFaction".into()), true).unwrap_err().contains("cannot be decided"));
        // the switches' defaults: no interior regions unless asked; the hand-over on wherever there are regions
        if std::env::var("SK_INTERIOR_REGIONS").is_err() {
            assert!(interior_regions_on(), "round 278: on by default");
        }
        if std::env::var("SK_REGION_HANDOVER").is_err() {
            assert!(region_handover_on());
        }
    }

    /// (round 278) One rule for both kinds of region: a hold always wins; else what the region runs; the exterior switch's default.
    #[test]
    fn round278_one_rule_for_interiors_and_exteriors() {
        assert!(region_takes_alias(true, &Ok("Sandbox".into()), true).unwrap_err().contains("story hold"));
        assert_eq!(region_takes_alias(false, &Ok("Sandbox".into()), false), Ok(()));
        assert!(region_takes_alias(false, &Ok("Sleep".into()), false).is_err(), "no furniture claimed outside");
        assert_eq!(region_takes_alias(false, &Ok("Guard".into()), true).is_err(), !guard_leaf_on(), "(r852) Guard: by SK_GUARD_LEAF");
        assert!(region_takes_alias(false, &Ok("Orbit".into()), true).is_err());
        assert!(region_takes_alias(false, &Err("its procedure not asked yet".into()), true).is_err());
        // (r607) the story takes back from an exterior's region, never from an interior's (its `drive` decides: one owner)
        if std::env::var("SK_INTERIOR_KEEPS_ALIAS").is_err() {
            assert!(story_takes_back(false, true, false));
            assert!(!story_takes_back(false, false, true), "an interior region keeps what its own drive gave it");
            assert!(!story_takes_back(true, true, false));
            assert!(story_leaves_to_interior(true, false));
            assert!(!story_leaves_to_interior(true, true), "a scene's actor is the story's at once");
            assert!(!story_leaves_to_interior(false, false));
        }
        if std::env::var("SK_EXTERIOR_HANDOVER").is_err() {
            assert!(!exterior_handover_on());
        }
    }

    /// (r915, simhost `takeover_state_on`: SK_TAKEOVER_STATE) THE TAKEOVER STARTS FROM THE SERVER'S STATE. Bleak Falls' draugr 000380B3 is
    /// placed 191 units from its sarcophagus 0003809A; the server's first look (r912) seats it there from its data. Its region then
    /// takes it. Off (the fault, build 457 / out/reports/r912/case-logs/commit1): a blank entity at the placed spot, `furn 0` told,
    /// a walk, the seat again: out of its sarcophagus on every screen. On: in the sarcophagus from its first tick, no `furn` fact
    /// told at all, not one unit walked, the same furniture; and the ambush still wakes it: its wake variable (GetActorValue 68, the
    /// ambush trigger's script sets it) ends ambushSleepPackage and it gets up, `furn 0` told then and only then.
    #[test]
    fn r915_a_region_takes_a_seated_draugr_in_its_sarcophagus_and_the_ambush_still_wakes_it() {
        const BARROW: u32 = 0x371DE;
        const DRAUGR: u32 = 0x380B3;
        const ALCOVE: u32 = 0x3809A;
        if crate::simhost::find_catalog("world.txt").is_none() || crate::simhost::find_catalog("packages.txt").is_none() {
            crate::proofinputs::not_checked("no catalogue (SK_CATALOG, else ~/.cache/sk-allq/catalog)");
            return;
        }
        let av = sk_sim::worlddata::actor_value_var(68);
        // (the run: the switch, the server's seat for it) -> (every `furn` fact told of it by second, the units it moved before the
        // wake, the seconds it was out of the sarcophagus before the wake, in the sarcophagus at the wake, the `furn` facts after it)
        let run = |on: bool, seat: u32| -> Option<(Vec<(u32, i32)>, f32, u32, bool, Vec<i32>)> {
            let mut i = Interiors::installed();
            // (the sarcophagus base's MNAM, as r722's test: a no-op where the proof inputs' furn_mnam.txt already gave it)
            i.world.as_mut().map(std::sync::Arc::make_mut)?.add_furn_mnam("FM 00046B81 2147483649\n");
            i.sync(&[BARROW], &BTreeMap::new(), true, Some(10.0));
            let r = i.regions.get_mut(&BARROW)?;
            if r.sandbox_refs().2 == 0 {
                return None;
            }
            r.takeover_state = on;
            r.set_vm_vars(true, |_| [((DRAUGR, av.clone()), 0.0)].into(), BTreeMap::new);
            let o = i.resident_offers(BARROW, &[], &|_| (None, None), &|_| false).into_iter().find(|o| o.actor == DRAUGR).expect("the draugr is a resident");
            assert_eq!(o.procedure, Ok("Sleep".into()), "its own tree's Sleep");
            i.held = [(DRAUGR, Held { seat, yaw: Some(1.25) })].into();
            assert_eq!(i.drive(DRAUGR, o.base, Some(o.place), false, &o.procedure), Driver::Region(BARROW));
            let id = DRAUGR as sk_sim::state::EntityId;
            let facts = |out: &[crate::fights::Out]| -> Vec<i32> { out.iter().filter_map(|x| if let crate::fights::Out::Fact("furn", f, v, _) = x { (*f == DRAUGR).then_some(*v) } else { None }).collect() };
            let (mut told, mut moved, mut out_of, mut last) = (Vec::new(), 0.0f32, 0u32, None::<Vec3>);
            for s in 1..=40u32 {
                let out = i.advance(s as f64);
                told.extend(facts(&out).into_iter().map(|v| (s, v)));
                let e = i.regions[&BARROW].state.entities.get(&id).expect("driven");
                if let Some(l) = last {
                    moved += ((e.pos.x - l.x).powi(2) + (e.pos.y - l.y).powi(2)).sqrt();
                }
                last = Some(e.pos);
                if !(e.has(sk_sim::state::flag::SEATED) && e.ai.target == ALCOVE) {
                    out_of += 1;
                }
            }
            let e = &i.regions[&BARROW].state.entities[&id];
            let in_it = e.has(sk_sim::state::flag::SEATED) && e.ai.target == ALCOVE;
            // the ambush's trigger: its script sets the wake variable; the story's facts reach the region, its package is chosen again
            i.regions.get_mut(&BARROW)?.set_vm_vars(true, |_| [((DRAUGR, av.clone()), 1.0)].into(), BTreeMap::new);
            let mut after = Vec::new();
            for s in 41..=60u32 {
                after.extend(facts(&i.advance(s as f64)));
            }
            Some((told, moved, out_of, in_it, after))
        };
        let Some(off) = run(false, ALCOVE) else {
            crate::proofinputs::not_checked("no region or no furniture model for Bleak Falls Barrow 000371DE on this machine (its cell export, SK_MESH_DIR)");
            return;
        };
        println!("r915 off: told {:?}, moved {:.0}, out of it {} s, in it at the wake {}, after {:?}", off.0, off.1, off.2, off.3, off.4);
        // the fault, with the switch off: told out of its furniture, walked, seated again
        assert_eq!(off.0.first().map(|x| x.1), Some(0), "off: its region's first fact is `furn 0` over the server's seat: {:?}", off.0);
        assert!(off.1 > 100.0 && off.2 > 0, "off: it stands at its placed spot and walks back in: moved {:.0}, out for {} s", off.1, off.2);
        assert!(off.3 && off.0.last().map(|x| x.1) == Some(ALCOVE as i32), "off: and ends in the sarcophagus again: {:?}", off.0);
        let on = run(true, ALCOVE).expect("as above");
        println!("r915 on: told {:?}, moved {:.0}, out of it {} s, in it at the wake {}, after {:?}", on.0, on.1, on.2, on.3, on.4);
        assert!(on.0.is_empty(), "on: nothing is told of its seat: the server's fact stands, never `furn 0`: {:?}", on.0);
        assert!(on.1 < 1.0, "on: it does not walk: moved {:.1}", on.1);
        assert_eq!(on.2, 0, "on: never out of its sarcophagus before its trigger");
        assert!(on.3, "on: in the same furniture when the trigger comes");
        assert_eq!(on.4, vec![0], "on: the ambush wakes it on its trigger: out of the sarcophagus once, then: {:?}", on.4);
        assert_eq!(off.4, vec![0], "off: the wake itself is the same");
        // with no seat held by the server the region starts it as before (standing where offered): nothing invented
        let none = run(true, 0).expect("as above");
        assert_eq!(none.0.first().map(|x| x.1), Some(0), "no server seat: it starts standing, as the server has it: {:?}", none.0);
    }

    /// (r722, SK_PACKAGE_OWN_TREE) A template-less package runs its OWN procedure tree (docs/re/AI.md 4.3.1), on the real catalogue:
    /// Bleak Falls Barrow 000371DE, where the gym's census of 2026-12-13 (batch-1213-0741, -1017, -1033, -1301: leg 03 and the claw scene)
    /// had 14 actors game-run for "its package's procedure 00000000". Arvel the Swift 00039655 on MS13ArvelWebForcegreetPackage 0002FFD1
    /// (`Sequence[ Sit p=01 ]`, input 01 SingleRef tgt=3,0,0: his linked WebFurnitureMarker 00046E90) and the draugr 000380B3 on
    /// ambushSleepPackage 0009448B (`Sleep p=16`, tgt=3,0,0: its linked CreatureAlcoveBgMarker 0003809A).
    /// - (r760: the off half, no tree found and the procedure "00000000", went with SK_PACKAGE_OWN_TREE's off path)
    /// - the shared catalogue as it is (its world.txt has no FM lines: the web and the alcove have no enabled marker on the server): the
    ///   procedures are Sit and Sleep and the targets their linked furniture, and the region still refuses both, the reason said (the
    ///   leaf would enter nothing: they would stand where the engine has them seated and lying);
    /// - with the two furniture bases' real MNAM (tools/re/world_export.py --fm-only over the six masters, the furn_mnam.txt that
    ///   SK_FURN_MNAM=1 reads: 00045D99 0x40000001, 00046B81 0x80000001): both taken, and the region's runner walks each into its linked
    ///   furniture and seats it. The barrow's frostbite spider 0003A1E1 (the same 0009448B, its link FrostSpiderAmbush01 00046BEF, base
    ///   00042D31 MNAM 0x80000001: the furniture on the ceiling about 1,174 above the floor, its model's one marker at the furniture's own
    ///   place) cannot walk into it (r722's run: "Travel (0009448B) stalled"; `seat_refusal` through `seat_walk`: r727's test below): its
    ///   region starts it in there, as the engine does at its cell's load (r983, SK_LOAD_POSE; off: nobody runs it).
    #[test]
    fn r722_a_template_less_package_runs_its_own_tree_arvels_web_and_an_alcove() {
        const BARROW: u32 = 0x371DE;
        const ARVEL: u32 = 0x39655;
        const DRAUGR: u32 = 0x380B3;
        const WEB: u32 = 0x46E90;
        const ALCOVE: u32 = 0x3809A;
        const SPIDER: u32 = 0x3A1E1;
        const AMBUSH: u32 = 0x46BEF;
        if crate::simhost::find_catalog("world.txt").is_none() || crate::simhost::find_catalog("packages.txt").is_none() {
            crate::proofinputs::not_checked("no catalogue (SK_CATALOG, else ~/.cache/sk-allq/catalog)");
            return;
        }
        // the region of the barrow, with (`mnam`) or without the two furniture bases' MNAM, and the story's answers the packages'
        // conditions read: GetActorValue 68 (MS13's and the ambush's wake variable) 0 for both, MS13 35 not done
        let build = |mnam: bool| {
            let mut i = Interiors::installed();
            let w = i.world.as_mut().map(std::sync::Arc::make_mut).expect("the world index");
            // (r862) the proof inputs carry furn_mnam.txt now (installed() reads it): the no-MNAM half strips it, so the refusal is
            // proved on every machine; the MNAM half adds the real file's three lines (no-ops where the file already gave them)
            w.furn_mnam.clear();
            if mnam {
                assert_eq!(w.add_furn_mnam("FM 00045D99 1073741825\nFM 00046B81 2147483649\nFM 00042D31 2147483649\n"), 3);
            }
            i.sync(&[BARROW], &BTreeMap::new(), true, Some(10.0));
            let av = sk_sim::worlddata::actor_value_var(68);
            if let Some(r) = i.regions.get_mut(&BARROW) {
                r.set_vm_vars(true, |_| [ARVEL, DRAUGR, SPIDER].iter().map(|&a| ((a, av.clone()), 0.0)).collect(), BTreeMap::new);
            }
            i
        };
        let offers = |i: &mut Interiors| -> BTreeMap<u32, Offer> {
            i.resident_offers(BARROW, &[], &|_| (None, None), &|_| false).into_iter().filter(|o| [ARVEL, DRAUGR, SPIDER].contains(&o.actor)).map(|o| (o.actor, o)).collect()
        };
        let mut i = build(false);
        if !i.regions.contains_key(&BARROW) {
            crate::proofinputs::not_checked("no region for Bleak Falls Barrow 000371DE (its cell export i-000371DE-refs.json)");
            return;
        }
        if i.regions[&BARROW].sandbox_refs().2 == 0 {
            crate::proofinputs::not_checked("no furniture model on this machine for the barrow's furniture (SK_MESH_DIR)");
            return;
        }
        // no MNAM: the procedures, their targets, and the honest refusal
        let on = offers(&mut i);
        println!("r722 on (no MNAM): {:?}", on.iter().map(|(a, o)| (format!("{a:08X}"), o.procedure.clone())).collect::<Vec<_>>());
        assert_eq!(on.get(&ARVEL).map(|o| o.procedure.clone()), Some(Ok("Sit".into())), "Arvel: his own tree's Sit");
        assert_eq!(on.get(&DRAUGR).map(|o| o.procedure.clone()), Some(Ok("Sleep".into())), "the draugr: its own tree's Sleep");
        {
            let r = &i.regions[&BARROW];
            assert_eq!((r.linked_ref(ARVEL, 0), r.linked_ref(DRAUGR, 0)), (Some(WEB), Some(ALCOVE)), "their linked furniture (world.txt R lines)");
        }
        for (a, furn) in [(ARVEL, WEB), (DRAUGR, ALCOVE)] {
            let o = &on[&a];
            match i.drive(a, o.base, Some(o.place), false, &o.procedure) {
                Driver::Nobody(why) => assert!(why.contains(&format!("{furn:08X}")) && why.contains("no enabled marker"), "{a:08X}: {why}"),
                d => panic!("{a:08X}: taken with no enabled marker known on {furn:08X}: {d:?}"),
            }
        }
        // on, with the real MNAM: taken and seated by the runner; the spider, whose walk would never arrive, below
        let mut i = build(true);
        let on = offers(&mut i);
        for a in [ARVEL, DRAUGR] {
            let o = &on[&a];
            assert_eq!(i.drive(a, o.base, Some(o.place), false, &o.procedure), Driver::Region(BARROW), "{a:08X}: {:?}", o.procedure);
        }
        let o = &on[&SPIDER];
        assert_eq!(o.procedure, Ok("Sleep".into()), "the spider: its own tree's Sleep");
        // (r983, SK_LOAD_POSE) its walk would never arrive: with the switch off nobody runs it, as before; on, its region starts it in there
        crate::simhost::set_load_pose_here(Some(false));
        match i.drive(SPIDER, o.base, Some(o.place), false, &o.procedure) {
            Driver::Nobody(why) => assert!(why.contains(&format!("{AMBUSH:08X}")) && why.contains("never arrives"), "the spider: {why}"),
            d => panic!("the spider taken though the runner's walk to its ambush {AMBUSH:08X} never arrives: {d:?}"),
        }
        crate::simhost::set_load_pose_here(Some(true));
        assert_eq!(i.drive(SPIDER, o.base, Some(o.place), false, &o.procedure), Driver::Region(BARROW), "the spider, posed at its cell's load");
        let e = &i.regions[&BARROW].state.entities[&SPIDER];
        assert!(e.has(sk_sim::state::flag::SEATED) && e.ai.target == AMBUSH, "the spider hangs in its ambush from the first tick");
        crate::simhost::set_load_pose_here(None);
        let mut seated = BTreeMap::new();
        for s in 1..=60 {
            i.advance(s as f64);
            let r = &i.regions[&BARROW];
            for (a, furn) in [(ARVEL, WEB), (DRAUGR, ALCOVE)] {
                let e = r.state.entities.get(&(a as sk_sim::state::EntityId)).expect("driven");
                if e.has(sk_sim::state::flag::SEATED) && e.ai.target == furn {
                    seated.entry(a).or_insert(s);
                }
            }
            if seated.len() == 2 {
                break;
            }
        }
        println!("r722 (MNAM): seated after {seated:?} s");
        assert!(seated.contains_key(&ARVEL), "Arvel is walked into his web 00046E90 by his own tree's Sit");
        assert!(seated.contains_key(&DRAUGR), "the draugr is walked into its alcove 0003809A by its own tree's Sleep");
    }

    /// (r727) The arrival rule of the runner's walk into furniture (simhost `seat_walk`, sk-sim nav::furniture `walk_end`), on the real furniture
    /// where, with both r722 switches on, it decides who runs an actor on a template-less Sit / Sleep. The path goes to the walkable entry point
    /// of the marker, and the follower is done only within 50 of it in plan and under 180 in height (FUN_141153240, `Mover::update`; the Activate
    /// exec state 0x14040DB00 enters the furniture only on that, docs/re/AI.md 15.1). Bleak Falls Barrow 000371DE: Arvel's WebFurnitureMarker
    /// 00046E90 and the draugr's CreatureAlcoveBgMarker 0003809A are walked into (the r722 test seats both in about a second). The frostbite
    /// spider's FrostSpiderAmbush01 00046BEF (base 00042D31) hangs about 1,174 above the floor, and its model's one marker is at the furniture's
    /// own place (FrostSpiderAmbush01.nif: offset 0, 0, 0, sleep, entry "up"), so the walk ends on the floor beneath it and is never done. Leg
    /// 00's cave 0005DE24: its two FrostSpiderAmbush01 00091658 / 0009165A the same (its both-switch replay: "Travel (0009448B) stalled at
    /// (-7640, -12797, -2114)", under 0009165A). The r722 patch judged the entry point against a point Location at the furniture's height
    /// instead: it refused Arvel, who arrives, and took the spiders, who never do.
    #[test]
    fn r727_the_walk_into_furniture_is_done_only_where_the_follower_finishes_never_under_a_ceiling_ambush() {
        use sk_sim::nav::furniture::WalkEnd;
        const BARROW: u32 = 0x371DE;
        const CAVE: u32 = 0x5DE24;
        const WEB: u32 = 0x46E90;
        const ALCOVE: u32 = 0x3809A;
        const AMBUSH: u32 = 0x46BEF;
        const CAVE_AMBUSHES: [u32; 2] = [0x91658, 0x9165A];
        if crate::simhost::find_catalog("world.txt").is_none() {
            crate::proofinputs::not_checked("no catalogue (SK_CATALOG, else ~/.cache/sk-allq/catalog)");
            return;
        }
        let mut i = Interiors::installed();
        // the three furniture bases' real MNAM (tools/re/world_export.py --fm-only): the web, the alcove, the ambush (one marker each)
        let world = i.world.as_mut().map(std::sync::Arc::make_mut).expect("the world index");
        assert_eq!(world.add_furn_mnam("FM 00045D99 1073741825\nFM 00046B81 2147483649\nFM 00042D31 2147483649\n"), 3);
        i.sync(&[BARROW, CAVE], &BTreeMap::new(), true, Some(10.0));
        if !i.regions.get(&BARROW).is_some_and(|r| r.has_furniture(AMBUSH)) {
            crate::proofinputs::not_checked("no barrow region (i-000371DE-refs.json) or no FrostSpiderAmbush01.nif on this machine (SK_MESH_DIR)");
            return;
        }
        let walk = |cell: u32, f: u32| i.regions.get(&cell).and_then(|r| r.seat_walk(f));
        let Some((fpos, ms)) = walk(BARROW, AMBUSH) else {
            crate::proofinputs::not_checked("no navmesh for Bleak Falls Barrow 000371DE (SK_NAVMESH)");
            return;
        };
        println!("r727 the spider's ambush {AMBUSH:08X} at {fpos:?}: {ms:?}");
        // the model's one marker is at the furniture's own place, on the ceiling
        assert_eq!(ms.len(), 1, "one enabled marker (MNAM 0x80000001)");
        assert!(ms[0].0.sub(fpos).len() < 0.5, "FrostSpiderAmbush01.nif's marker is at offset (0, 0, 0): {:?} vs {fpos:?}", ms[0].0);
        match ms[0].1 {
            Err(WalkEnd::OffTheMesh(dz)) => assert!((1100.0..1250.0).contains(&dz), "the ambush hangs about 1,174 above the floor: {dz}"),
            e => panic!("the walk into the spider's ceiling ambush {AMBUSH:08X} is never done (it ends on the floor beneath): {e:?}"),
        }
        for f in [WEB, ALCOVE] {
            let w = walk(BARROW, f).unwrap_or_else(|| panic!("{f:08X} in the barrow"));
            println!("r727 {f:08X}: {w:?}");
            assert!(w.1.iter().any(|m| m.1.is_ok()), "the walk into {f:08X} is done (the r722 test seats its actor in it): {w:?}");
        }
        for f in CAVE_AMBUSHES {
            let Some((at, ms)) = walk(CAVE, f) else {
                crate::proofinputs::not_checked("no region or navmesh for leg 00's cave 0005DE24 (i-0005DE24-refs.json)");
                return;
            };
            println!("r727 the cave's ambush {f:08X} at {at:?}: {ms:?}");
            assert!(!ms.is_empty() && ms.iter().all(|m| matches!(m.1, Err(WalkEnd::OffTheMesh(dz)) if dz > 1000.0)), "the walk into the cave's ambush {f:08X} is never done: {ms:?}");
        }
    }

    /// (round 278) The live build: off the tick thread. The first sync starts it (no region yet: "being built"), a later one makes the
    /// region; a cell left before its build is done is thrown away; the cap counts builds in flight. On the real catalogue.
    #[test]
    fn round278_built_off_the_tick_thread() {
        let mut i = Interiors::installed();
        let Some(&cell) = [0x0008_7764u32, 0x0001_65A3].iter().find(|&&c| i.is_interior(c)) else {
            crate::proofinputs::not_checked("no world index on this machine (SK_CATALOG, else ~/.cache/sk-allq/catalog)");
            return;
        };
        i.asynchronous = true;
        let st = BTreeMap::new();
        let log = i.sync(&[cell], &st, true, Some(10.0));
        assert!(log.iter().any(|l| l.contains("being built")), "{log:?}");
        assert!(i.is_building(cell) && !i.regions.contains_key(&cell));
        let t0 = std::time::Instant::now();
        while !i.regions.contains_key(&cell) {
            assert!(t0.elapsed().as_secs() < 120, "the build never finished");
            std::thread::sleep(std::time::Duration::from_millis(20));
            i.sync(&[cell], &st, true, Some(10.0));
        }
        assert!(!i.is_building(cell));
        // (12-25: the cell's own entry. Since r980 Tamriel's region is built beside it and may be the last one in.)
        assert!(i.built.iter().rev().find(|b| b.0 == cell).is_some_and(|b| b.2.contains("on the tick thread")), "{:?}", i.built);
        // left before its build is done: thrown away, nothing driven
        let mut j = Interiors::installed();
        j.asynchronous = true;
        j.sync(&[cell], &st, true, None);
        // (12-25) Every build j started is waited for, the exterior's too. Since r980 (SK_REGION_AHEAD) Tamriel's region stands from the
        // start and is built on its own thread: this test waited for the cell's thread only and then asserted `regions.is_empty()`, true
        // only while Tamriel's build had not landed yet. On a loaded machine it had (build 464's proof on the game PC and r1019's Mac run
        // at load 300: both red here, green alone). Now both are in before the party leaves, and what stands is named.
        let t0 = std::time::Instant::now();
        while !(j.building.values().all(|(h, _)| h.is_finished()) && j.building_ext.values().all(|h| h.is_finished())) {
            assert!(t0.elapsed().as_secs() < 120, "j's builds never finished");
            std::thread::sleep(std::time::Duration::from_millis(20));
        }
        assert!(j.is_building(cell), "not collected yet: the party leaves first");
        let ahead = j.asynchronous && j.region_ahead.unwrap_or_else(region_ahead_on) && exterior_alias_regions_on() && j.world.is_some();
        assert_eq!(!j.building_ext.is_empty(), ahead, "Tamriel's region is being built exactly when it stands from the start");
        j.sync(&[], &st, true, None);
        assert!(!j.regions.contains_key(&cell) && !j.is_building(cell), "the cell's build is thrown away");
        assert_eq!(j.regions.keys().copied().collect::<Vec<_>>(), if ahead { vec![TAMRIEL] } else { vec![] }, "no interior's region is left behind");
        assert!(j.advance(1.0).is_empty());
    }

    /// (mq-run round 369) The rule for an interior's NPC no alias holds: a summon / spawn and a disabled one stay out, a follower's
    /// Follow stays its game's, a Sandbox or a seat goes to the region.
    #[test]
    fn round369_the_rule_for_an_interiors_own_npcs() {
        let ok = |p: &str| Ok::<String, String>(p.into());
        assert!(region_takes_resident(0x886B3, true, &ok("Sandbox"), false).is_ok());
        assert!(region_takes_resident(0x886B3, true, &ok("Sit"), true).is_ok());
        assert!(region_takes_resident(0xFF00_0A12, true, &ok("Sandbox"), true).unwrap_err().contains("temporary"), "a summon is its maker's game's");
        assert!(region_takes_resident(0x886B3, false, &ok("Sandbox"), true).unwrap_err().contains("disabled"));
        // (r850, r849) the server runs a follower's Follow too (no character on a game): with the leaves off it is refused, never a game's
        for p in ["Follow", "Escort", "FollowTo"] {
            let leaf = story_leaves_on() && (p != "Escort" || escort_leaf_on());
            assert_eq!(region_takes_resident(0x1A696, true, &ok(p), true).is_ok(), leaf, "a follower's {p}: the server's when its leaf runs");
        }
        assert!(region_takes_resident(0x886B3, true, &Err("a condition the server cannot read".into()), true).is_err());
    }

    /// (mq-run round 369, gym greybeard-in-region on main 23c61a1d: "game-run NPCs ... 3 x its interior's region has not taken it
    /// [000886B3 000886B5 000886B6]", `npc own: 000886B3 #0 -> #3`.) With no running quest's alias on them (MQ105 over), High
    /// Hrothgar's region is offered the Greybeards placed in it and takes them by their own package lists, where a game shows them;
    /// an alias actor's hold is still the story's; a summon and a follower a game reports there are refused, with the reason.
    #[test]
    fn round369_a_region_takes_every_npc_of_its_interior() {
        if crate::simhost::find_catalog("world.txt").is_none() || crate::simhost::find_catalog("packages.txt").is_none() {
            crate::proofinputs::not_checked("no catalogue (SK_CATALOG, else ~/.cache/sk-allq/catalog)");
            return;
        }
        const GREYBEARDS: [u32; 3] = [0x886B3, 0x886B5, 0x886B6];
        let fresh = || {
            let mut i = Interiors::installed();
            i.sync(&[HIGH_HROTHGAR], &BTreeMap::new(), true, Some(10.0));
            i
        };
        let mut i = fresh();
        let placed = i.residents(HIGH_HROTHGAR).to_vec();
        println!("High Hrothgar: {} NPCs placed: {:08X?}", placed.len(), placed.iter().map(|p| p.0).collect::<Vec<_>>());
        assert!(GREYBEARDS.iter().all(|g| placed.iter().any(|p| p.0 == *g)), "the Greybeards are placed in 00087764");
        assert!(placed.len() <= MAX_ACTORS, "an interior's residents fit the cap");
        // a game shows Arngeir 300 units from where he is placed; a summon and (as a stand-in for any follower: an NPC placed in
        // another cell, Lydia 000A2C94's base 000A2C8E) are reported there too
        let arngeir = placed.iter().find(|p| p.0 == GREYBEARDS[0]).unwrap();
        let shown = [arngeir.2[0] + 300.0, arngeir.2[1], arngeir.2[2]];
        let reported = [(GREYBEARDS[0], arngeir.1, shown), (0xFF00_0A12, arngeir.1, shown)];
        let story = |_: u32| (None, None);
        // (the FIRST offer of a freshly built region, timed three times on three fresh regions, the best taken: a wall clock on a
        // shared machine measures the scheduler too. Build 422's early validation, the whole lib suite at load 210: 5797 us once;
        // the same test alone five times at the same load: 59 to 71 us. A parse left to the first offer costs tens of ms in all three)
        let mut best = u128::MAX;
        let mut offers = Vec::new();
        for _ in 0..3 {
            i = fresh();
            let t0 = std::time::Instant::now();
            offers = i.resident_offers(HIGH_HROTHGAR, &reported, &story, &|_| false);
            best = best.min(t0.elapsed().as_micros());
        }
        let us = best;
        println!("{} offers in {us} us (the first of a fresh region, best of 3: every resident's package selection)", offers.len());
        assert!(us < 5_000, "the first offer is on the tick thread: {us} us (the packages are parsed with the region's parts)");
        assert!(offers.len() <= MAX_ACTORS);
        let mut why = BTreeMap::new();
        for o in &offers {
            let t0 = std::time::Instant::now();
            let d = i.drive(o.actor, o.base, Some(o.place), false, &o.procedure);
            println!("{:08X}: {:?} -> {:?} ({} us)", o.actor, o.procedure, d, t0.elapsed().as_micros());
            if let Driver::Nobody(w) = d {
                assert!(i.refusal_news(o.actor, Some(&w)), "a first refusal is said");
                assert!(!i.refusal_news(o.actor, Some(&w)), "and only once a reason");
                why.insert(o.actor, w);
            }
        }
        for g in GREYBEARDS {
            assert_eq!(i.driver(g), Some(HIGH_HROTHGAR), "{g:08X} is the region's: {:?}", why.get(&g));
        }
        let at = i.place_of(GREYBEARDS[0]).unwrap().1;
        assert!(dist(&at, &shown) <= 1.0, "taken where a game shows him (no jump on any screen): {at:?} vs {shown:?}");
        assert!(why.get(&0xFF00_0A12).is_some_and(|w| w.contains("temporary")), "a summon stays its maker's game's: {why:?}");
        assert_eq!(i.driver(0xFF00_0A12), None);
        // offered again: nothing the region drives is offered twice (the per-second work is the refused ones' selection only)
        // (asked three times, the best taken: the same wall-clock reason as the first offer above; each ask is "a second's offer")
        let mut best = u128::MAX;
        let mut again = Vec::new();
        for _ in 0..3 {
            let t0 = std::time::Instant::now();
            again = i.resident_offers(HIGH_HROTHGAR, &reported, &story, &|_| false);
            best = best.min(t0.elapsed().as_micros());
        }
        let us = best;
        println!("{} offers again in {us} us (each second's, best of 3)", again.len());
        assert!(us < 5_000, "each second's offer: {us} us");
        assert!(again.iter().all(|o| !GREYBEARDS.contains(&o.actor)) && again.len() + 3 <= offers.len());
        // an alias actor is the alias rule's still: another driver's (`skip`) is never offered; a story hold takes it back from the region
        let mut j = Interiors::installed();
        j.sync(&[HIGH_HROTHGAR], &BTreeMap::new(), true, Some(10.0));
        let offers = j.resident_offers(HIGH_HROTHGAR, &[], &story, &|f| f == GREYBEARDS[0]);
        assert!(offers.iter().all(|o| o.actor != GREYBEARDS[0]) && offers.iter().any(|o| o.actor == GREYBEARDS[1]));
        assert_eq!(i.drive(GREYBEARDS[0], arngeir.1, Some((HIGH_HROTHGAR, at)), true, &Ok("Sandbox".into())), Driver::Hold);
        assert_eq!(i.driver(GREYBEARDS[0]), None, "a story hold wins over the region");
        // the story has one elsewhere, or disabled: not the region's
        let offers = j.resident_offers(HIGH_HROTHGAR, &[], &|f| if f == GREYBEARDS[1] { (Some((0x3C, [0.0; 3])), None) } else { (None, Some(f != GREYBEARDS[2])) }, &|_| false);
        assert!(offers.iter().all(|o| o.actor != GREYBEARDS[1]), "moved out by the story: not offered");
        assert!(offers.iter().find(|o| o.actor == GREYBEARDS[2]).is_some_and(|o| o.procedure.as_ref().is_err_and(|w| w.contains("disabled"))));
        // the off switch (its own process state: set and restored here; the other tests of this file do not read it)
        std::env::set_var("SK_REGION_RESIDENTS", "0");
        let off = j.resident_offers(HIGH_HROTHGAR, &[], &story, &|_| false);
        std::env::remove_var("SK_REGION_RESIDENTS");
        assert!(off.is_empty(), "SK_REGION_RESIDENTS=0: only the alias actors are offered, as before");
    }

    /// (r534, build 404 leg 10: `Travel (00109501) stalled at (-175, -1685, -24971)`) High Hrothgar's region takes Arngeir and Wulfgar
    /// at the places the server had for them (Arngeir's seed 95 units under the floor) and runs them 20 s: each stays on the ground
    /// (within 200 units of the floor's height) and inside the cell's collision bounds. Skipped without the catalogue.
    #[test]
    fn r534_greybeards_stay_on_high_hrothgars_floor() {
        if crate::simhost::find_catalog("world.txt").is_none() || crate::simhost::find_catalog("packages.txt").is_none() {
            crate::proofinputs::not_checked("no catalogue (SK_CATALOG, else ~/.cache/sk-allq/catalog)");
            return;
        }
        const ARNGEIR: u32 = 0x886B3;
        const WULFGAR: u32 = 0x886B6;
        const FLOOR: f32 = -895.0;
        let mut i = Interiors::installed();
        let stages: BTreeMap<u32, u16> = BTreeMap::new();
        for l in i.sync(&[HIGH_HROTHGAR], &stages, true, Some(10.0)) {
            println!("{l}");
        }
        let placed = i.residents(HIGH_HROTHGAR).to_vec();
        let base = |g: u32| placed.iter().find(|p| p.0 == g).map(|p| p.1).unwrap();
        let seeds = [(ARNGEIR, [-172.0f32, -1117.0, -990.0]), (WULFGAR, [-1887.0, -622.0, -896.0])];
        // the cell's collision is current (geometry.py since 32dfd7b6: a model's root transform not applied) when its floor is under
        // Arngeir's seed; the export of 10-27 has the hall's mirrored halves upside down under it (r534 notes)
        let current = i.regions[&HIGH_HROTHGAR].ground_within(Vec3::new(-172.0, -1117.0, -990.0), ADOPT_GROUND) == Some(true);
        println!("i-00087764's collision: {}", if current { "current" } else { "STALE (the hall's mirrored halves upside down): regenerate it on the PC" });
        let mut taken = Vec::new();
        for (g, p) in seeds {
            let d = i.drive(g, base(g), Some((HIGH_HROTHGAR, p)), false, &Ok("Patrol".into()));
            println!("{g:08X}: {d:?}");
            // with no floor under it the region still takes it (the server's, never its game's), held standing: counted
            assert_eq!(d, Driver::Region(HIGH_HROTHGAR), "{g:08X}: the server keeps it");
            let held = i.regions[&HIGH_HROTHGAR].hold.contains(&g);
            assert_eq!(held, i.void_holds.contains(&(HIGH_HROTHGAR, g)), "{g:08X}: held exactly when counted");
            assert!(!(current && held), "{g:08X}: current collision: not held");
            taken.push(g);
        }
        let mut worst: BTreeMap<u32, f32> = BTreeMap::new();
        for k in 1..=600 {
            i.advance(k as f64 / 30.0);
            for &g in &taken {
                let at = i.place_of(g).unwrap().1;
                let off = (at[2] - FLOOR).abs();
                let w = worst.entry(g).or_insert(0.0);
                *w = w.max(off);
                if k % 60 == 0 {
                    println!("t={:.0}s {g:08X} at ({:.0}, {:.0}, {:.0})", k as f64 / 30.0, at[0], at[1], at[2]);
                }
            }
        }
        for (g, w) in &worst {
            assert!(*w <= 200.0, "{g:08X} left the floor by {w:.0} units (void holds {:08X?})", i.void_holds);
        }
        if current {
            assert!(i.void_holds.is_empty(), "current collision: no void hold {:08X?}", i.void_holds);
        }
    }

    /// (r630, build 416 gym stall-mq105-220-horn, batch-1211-1348) The gym's order for Arngeir: High Hrothgar's region is built and
    /// runs (its once-a-second package decision falls mid-second), then the hand-over takes him at (-172, -1117, -990) (void hold:
    /// "no ground within 200"), and his package line comes up to a second later. The region's body is a fresh entity (not grounded:
    /// the games' seat 001094EE is not the region's), so its controller moves it every tick until the package's hold
    /// (PACKAGE_HOLD) freezes it: in the gym it was at (-235, -1117, -1175) by then. The game's navmesh has the floor at -986 there;
    /// the server never puts him under it. Skipped without the catalogue.
    #[test]
    fn r630_arngeir_is_not_lost_under_high_hrothgars_floor_before_his_package() {
        if crate::simhost::find_catalog("world.txt").is_none() || crate::simhost::find_catalog("packages.txt").is_none() {
            crate::proofinputs::not_checked("no catalogue (SK_CATALOG, else ~/.cache/sk-allq/catalog)");
            return;
        }
        const ARNGEIR: u32 = 0x886B3;
        for at in [[-172.0f32, -1117.0, -990.0], [-449.0, -155.0, -832.0]] {
            let mut i = Interiors::installed();
            i.sync(&[HIGH_HROTHGAR], &BTreeMap::new(), true, Some(10.0));
            let base = i.residents(HIGH_HROTHGAR).iter().find(|p| p.0 == ARNGEIR).map(|p| p.1).unwrap();
            // the navmesh's floor under any point (every triangle of the cell: the game's floor)
            let nav = i.regions[&HIGH_HROTHGAR].nav().expect("High Hrothgar's navmesh");
            let floor = sk_sim::phys::NavFloor::build(&crate::simhost::nav_tris_of_cell(nav, HIGH_HROTHGAR), |_, _, _| false);
            // the region runs (no actor of the story's yet) until mid-second
            let mut now = 0.0;
            while now < 0.5 {
                now += 1.0 / 54.0;
                i.advance(now);
            }
            let d = i.drive(ARNGEIR, base, Some((HIGH_HROTHGAR, at)), false, &Ok("Travel".into()));
            assert_eq!(d, Driver::Region(HIGH_HROTHGAR), "the server keeps him");
            let mut worst = (0.0f32, [0.0f32; 3]);
            let mut trace = Vec::new();
            for k in 1..=(54 * 4) {
                i.advance(now + k as f64 / 54.0);
                let p = i.place_of(ARNGEIR).unwrap().1;
                // how far under the navmesh's floor he stands (its highest triangle over his feet by at most 200: no second storey that low)
                let under = floor.height(p[0], p[1], p[2] + 200.0).map_or(0.0, |h| h - p[2]);
                if under > worst.0 {
                    worst = (under, p);
                }
                if k % 9 == 0 {
                    trace.push(format!("({:.0}, {:.0}, {:.0})", p[0], p[1], p[2]));
                }
            }
            println!("Arngeir from ({:.0}, {:.0}, {:.0}): deepest under the navmesh {:.0} at {:?}; every 1/6 s: {}", at[0], at[1], at[2], worst.0, worst.1, trace.join(" "));
            assert!(worst.0 <= 40.0, "Arngeir from ({:.0}, {:.0}, {:.0}) went {:.0} under the navmesh's floor at {:?}", at[0], at[1], at[2], worst.0, worst.1);
        }
    }

    /// (r630) A cell's world as an interior region builds it (simhost `from_interior_parts`), with or without the navmesh's floor,
    /// and the cell's navmesh. None without the catalogue's export or navmesh.
    fn r630_world(cell: u32, nav_floor: bool) -> Option<(sk_sim::phys::CellWorld, sk_sim::nav::sknav::NavData)> {
        let dir = crate::simhost::find_catalog("world.txt")?.parent()?.to_path_buf();
        let col = sk_sim::npz::CellCollision::load(&crate::catalog_extra::file(&dir, &format!("i-{cell:08X}-col.npz"))).ok()?;
        let nav = Interiors::new(None, None, sk_sim::nav::sknav::find("all.sknav").and_then(|p| sk_sim::nav::store::Store::open(&p, 512).ok()).map(std::sync::Arc::new)).nav_of(cell)?;
        let w = sk_sim::phys::CellWorld::new(&col);
        let w = if nav_floor { w.with_nav_floor(&crate::simhost::nav_tris_of_cell(&nav, cell)) } else { w };
        Some((w, nav))
    }

    /// (r630) How far under the navmesh's floor `p` is (its highest triangle within 200 over `p`; 0 when none is over it).
    fn r630_under(floor: &sk_sim::phys::NavFloor, p: Vec3) -> f32 {
        floor.height(p.x, p.y, p.z + 200.0).map_or(0.0, |h| (h - p.z).max(0.0))
    }

    /// (r630) Arngeir's walk between his two spots in High Hrothgar's hall (the horn scene's (-172, -1117, -990) and MQ105 220's
    /// marker (-449, -155, -832)) on the navmesh's path, across the west hall where the stale export (10-27) has no floor: with the
    /// navmesh's floor he never goes more than 40 under the navmesh and arrives; without it (the old rule) he drops through on the
    /// stale export. And a seat's stand-up there: a body on the bench 001094EE's spot, not grounded (an unseat's Place leaves it so,
    /// sim.rs), stays on the floor. Skipped without the catalogue.
    #[test]
    fn r630_walk_and_stand_up_over_high_hrothgars_hole_stay_on_the_navmesh() {
        use sk_sim::world::World as _;
        let Some((w0, nav)) = r630_world(HIGH_HROTHGAR, false) else {
            crate::proofinputs::not_checked("no catalogue export or navmesh for High Hrothgar");
            return;
        };
        let stale = w0.ground_within(Vec3::new(-172.0, -1117.0, -990.0), ADOPT_GROUND) == Some(false);
        let floor = sk_sim::phys::NavFloor::build(&crate::simhost::nav_tris_of_cell(&nav, HIGH_HROTHGAR), |_, _, _| false);
        let (a, b) = ([-172.0f32, -1117.0, -986.0], [-449.0f32, -155.0, -832.0]);
        let path = sk_sim::nav::path::find_path(&nav.set, &sk_sim::nav::cost::Req::default(), &nav.set.of_cell(HIGH_HROTHGAR), a, b);
        let nodes: Vec<Vec3> = path.nodes.iter().map(|n| Vec3::new(n.pos[0], n.pos[1], n.pos[2])).collect();
        assert!(nodes.len() >= 2, "a navmesh path between his spots: {:?}", path.outcome);
        for nav_floor in [true, false] {
            let (mut w, _) = r630_world(HIGH_HROTHGAR, nav_floor).unwrap();
            if nav_floor {
                println!("High Hrothgar: {} navmesh triangles stand in for missing collision", w.nav_floor_tris());
                assert!(!stale || w.nav_floor_tris() > 0, "the stale export: navmesh floor kept");
            }
            // the walk: 80 units a second at the next node, the controller's own grounded state
            let (mut pos, mut vel, mut ground) = (Vec3::new(a[0], a[1], a[2]), Vec3::ZERO, false);
            let (mut next, mut worst, mut ticks) = (1usize, 0.0f32, 0u32);
            while next < nodes.len() && ticks < 54 * 60 {
                let goal = nodes[next];
                let (dx, dy) = (goal.x - pos.x, goal.y - pos.y);
                let d = (dx * dx + dy * dy).sqrt();
                if d < 20.0 {
                    next += 1;
                    continue;
                }
                let want = Vec3::new(dx / d * 80.0, dy / d * 80.0, vel.z);
                (pos, vel, ground) = w.move_character(1, pos, want, ground, 1.0 / 54.0);
                worst = worst.max(r630_under(&floor, pos));
                ticks += 1;
            }
            let left = ((pos.x - b[0]).powi(2) + (pos.y - b[1]).powi(2)).sqrt();
            println!("walk (navmesh floor {nav_floor}): {} nodes, {ticks} ticks, deepest under the navmesh {worst:.0}, ends ({:.0}, {:.0}, {:.0}), {left:.0} from the marker", nodes.len(), pos.x, pos.y, pos.z);
            if nav_floor {
                assert!(worst <= 40.0, "the walk went {worst:.0} under the navmesh's floor");
                assert!(left <= 60.0, "the walk arrives at the marker ({left:.0} short)");
            } else if stale {
                assert!(worst > 40.0 || left > 60.0, "the old rule on the stale export: the walk drops through or never crosses ({worst:.0} under, {left:.0} short)");
            }
            // the stand-up: from the bench 001094EE's spot (the east hall: the export has its floor) and from the gym's spot in the
            // west hall's hole, not grounded, 3 s at rest
            for (what, seat) in [("the bench", Vec3::new(-150.8, -1089.1, -990.3)), ("the hole", Vec3::new(-235.0, -1117.0, -986.0))] {
                let (mut pos, mut vel, mut ground) = (seat, Vec3::ZERO, false);
                let mut worst = 0.0f32;
                for _ in 0..(54 * 3) {
                    (pos, vel, ground) = w.move_character(2, pos, Vec3::new(0.0, 0.0, vel.z), ground, 1.0 / 54.0);
                    worst = worst.max(r630_under(&floor, pos));
                }
                println!("stand-up at {what} (navmesh floor {nav_floor}): ends ({:.0}, {:.0}, {:.0}), grounded {ground}, deepest under the navmesh {worst:.0}", pos.x, pos.y, pos.z);
                if nav_floor {
                    assert!(worst <= 40.0 && ground, "the stand-up at {what} went {worst:.0} under the navmesh's floor (grounded {ground})");
                } else if stale && what == "the hole" {
                    assert!(worst > 40.0, "the old rule on the stale export: a body standing up over the hole falls ({worst:.0})");
                }
            }
        }
    }

    /// (r630) A cell whose collision agrees with its navmesh (the Sleeping Giant, col_check 1.00) keeps no navmesh floor: its world,
    /// its identity (what a game's sim is compared by) and every move are the collision's alone, as before.
    #[test]
    fn r630_a_current_export_is_unchanged_by_the_navmesh_floor() {
        use sk_sim::world::World as _;
        const SLEEPING_GIANT: u32 = 0x133C6;
        let (Some((mut on, _)), Some((mut off, _))) = (r630_world(SLEEPING_GIANT, true), r630_world(SLEEPING_GIANT, false)) else {
            crate::proofinputs::not_checked("no catalogue export or navmesh for the Sleeping Giant");
            return;
        };
        assert_eq!(on.nav_floor_tris(), 0, "the Sleeping Giant's collision floors every navmesh triangle");
        assert_eq!(on.identity(), off.identity(), "its identity is unchanged");
        let (mut p1, mut v1, mut g1, mut p2, mut v2, mut g2) = (Vec3::new(-100.0, 0.0, 80.0), Vec3::ZERO, false, Vec3::new(-100.0, 0.0, 80.0), Vec3::ZERO, false);
        for k in 0..(54 * 3) {
            let want = |v: Vec3| Vec3::new(if k < 80 { 80.0 } else { -60.0 }, 30.0, v.z);
            (p1, v1, g1) = on.move_character(1, p1, want(v1), g1, 1.0 / 54.0);
            (p2, v2, g2) = off.move_character(1, p2, want(v2), g2, 1.0 / 54.0);
            assert_eq!((p1.x.to_bits(), p1.y.to_bits(), p1.z.to_bits(), g1), (p2.x.to_bits(), p2.y.to_bits(), p2.z.to_bits(), g2), "tick {k}: the same move");
        }
    }

    /// No world data (the switch's off state in effect): nothing is built and every actor is game-run, named why.
    #[test]
    fn round273_no_data_no_regions() {
        let mut i = Interiors::default();
        assert!(i.sync(&[HIGH_HROTHGAR], &BTreeMap::new(), false, None).is_empty());
        assert!(i.regions.is_empty());
        let d = i.drive(0x1, 0x2, Some((HIGH_HROTHGAR, [0.0; 3])), false, &Ok("Sandbox".into()));
        assert!(matches!(d, Driver::Nobody(_)), "{d:?}");
    }

    /// (r1161) One let go stands where the region had it until the story moves it; one let go with no story place is the story's.
    #[test]
    fn r1161_where_one_was_let_go_holds_until_the_story_moves_it() {
        let (made, walked) = ((0x3C, [125149.0, 19914.0, -12832.0]), (0x3C, [125812.0, 24194.0, -13316.0]));
        let mut i = Interiors::default();
        assert_eq!(i.let_go_place(1, Some(made)), None, "never let go");
        i.released.insert(1, (walked, Some(made)));
        assert_eq!(i.let_go_place(1, Some(made)), Some(walked));
        assert_eq!(i.let_go_place(1, Some((0x3C, [0.0; 3]))), None, "a script moved him");
        assert_eq!(i.let_go_place(1, Some((0x3D, made.1))), None, "to another space");
        i.released.insert(1, (walked, None));
        assert_eq!(i.let_go_place(1, Some(made)), None);
    }

    /// High Hrothgar and Dragonsreach from the real data: what each region holds, its build time, the per-tick cost with its placed
    /// NPCs driven; then the hand-over rules on a Greybeard: a scene phase then released, a script's move, a restart mid-hold, a
    /// procedure the region lacks, the last player leaving. Skipped without the catalogue (world.txt, packages.txt, all.sknav).
    #[test]
    fn round273_interior_regions_and_the_hand_over_from_the_data() {
        if crate::simhost::find_catalog("world.txt").is_none() || crate::simhost::find_catalog("packages.txt").is_none() {
            crate::proofinputs::not_checked("no catalogue (SK_CATALOG, else ~/.cache/sk-allq/catalog)");
            return;
        }
        let t0 = std::time::Instant::now();
        let mut i = Interiors::installed();
        println!("index + all.sknav: {:.1} s", t0.elapsed().as_secs_f64());
        assert!(i.is_interior(HIGH_HROTHGAR) && i.is_interior(DRAGONSREACH) && !i.is_interior(0x3C));
        let stages = BTreeMap::new();
        for l in i.sync(&[HIGH_HROTHGAR, DRAGONSREACH, 0x3C], &stages, true, Some(10.0)) {
            println!("{l}");
        }
        // (r628) the exterior gets its alias actors' region (SK_EXTERIOR_ALIAS_REGIONS), none of the interiors' NPCs
        assert_eq!(i.regions.keys().filter(|&&c| i.is_interior(c)).count(), 2, "one region per interior");
        assert_eq!(i.is_exterior_region(0x3C), exterior_alias_regions_on(), "the exterior's alias region follows its switch");
        for c in [HIGH_HROTHGAR, DRAGONSREACH] {
            let (objs, furn, markers) = i.regions[&c].sandbox_refs();
            assert!(objs > 50 && furn > 0, "i-{c:08X}: {objs} refs, {furn} furniture");
            // (markers need the furniture's models on this machine: High Hrothgar's are absent on the Mac, so its Sit / Sleep is not claimed)
            println!("i-{c:08X}: {objs} refs, {furn} furniture, {markers} furniture markers");
        }
        assert!(i.regions[&DRAGONSREACH].sandbox_refs().2 > 0, "Dragonsreach: furniture markers from the cell export");
        // every NPC placed in each, driven where its package lets the region (the cost with a full house)
        // (the index keeps cells and bases, not positions: the NPCs' placed positions from their R lines)
        let w = i.world().unwrap();
        let npcs: BTreeMap<u32, (u32, u32)> = w
            .ref_cell
            .iter()
            .filter(|(_, c)| [HIGH_HROTHGAR, DRAGONSREACH].contains(c))
            .filter_map(|(&r, &c)| w.ref_base.get(&r).filter(|b| w.base_kind.get(b) == Some(&sk_sim::worlddata::BaseKind::Npc)).map(|&b| (r, (c, b))))
            .collect();
        let text = std::fs::read_to_string(crate::simhost::find_catalog("world.txt").unwrap()).unwrap();
        let placed: Vec<(u32, u32, u32, [f32; 3])> = text
            .lines()
            .filter(|l| l.starts_with("R "))
            .filter_map(|l| {
                let v: Vec<&str> = l.split_whitespace().collect();
                let r = u32::from_str_radix(v.get(1)?, 16).ok()?;
                let &(c, b) = npcs.get(&r)?;
                Some((c, r, b, [v.get(4)?.parse().ok()?, v.get(5)?.parse().ok()?, v.get(6)?.parse().ok()?]))
            })
            .collect();
        let mut by: BTreeMap<String, usize> = BTreeMap::new();
        for &(c, r, b, p) in &placed {
            let d = i.drive(r, b, Some((c, p)), false, &Ok("Sandbox".into()));
            *by.entry(match &d { Driver::Nobody(w) => format!("no driver: {}", w.chars().take(80).collect::<String>()), d => d.class().into() }).or_default() += 1;
        }
        println!("placed NPCs {}: {by:?}", placed.len());
        let t1 = std::time::Instant::now();
        for k in 1..=90 {
            i.advance(k as f64 / 30.0);
        }
        println!("advance: {} ticks, {:.2} ms a tick (both regions, {} driven)", i.ticks, t1.elapsed().as_secs_f64() * 1000.0 / 90.0, i.regions.values().map(|r| r.driven_npcs().len()).sum::<usize>());
        let Some(&(c, g, base, p0)) = placed.iter().find(|x| i.driver(x.1) == Some(x.0)) else {
            println!("not checked: no placed NPC taken by a region");
            return;
        };
        let at = |i: &Interiors| i.place_of(g).map(|x| x.1);
        let p1 = at(&i).unwrap();
        // (1) a scene phase holds him: the region lets go (one authority, the story's); released, the region resumes where it had him
        assert_eq!(i.drive(g, base, Some((c, p0)), true, &Ok("Sandbox".into())), Driver::Hold);
        assert_eq!(i.driver(g), None);
        assert!(!i.regions[&c].driven(g), "never two drivers");
        assert_eq!(i.released_place(g).map(|x| x.1), Some(p1));
        assert_eq!(i.drive(g, base, Some((c, p0)), false, &Ok("Sandbox".into())), Driver::Region(c));
        assert_eq!(at(&i), Some(p1), "the story never moved him: the region's place, not the stale placed one");
        // (2) the story moves him by script during a hold (a MoveTo in the same cell): when it ends, the story's place
        let p2 = [p1[0] + 300.0, p1[1], p1[2]];
        assert_eq!(i.drive(g, base, Some((c, p1)), true, &Ok("Sandbox".into())), Driver::Hold);
        assert_eq!(i.drive(g, base, Some((c, p2)), false, &Ok("Sandbox".into())), Driver::Region(c));
        assert_eq!(at(&i), Some(p2));
        // A late script MoveTo with no hold (MQ201). The region already drives him.
        assert!(!i.script_move(g, 0x3C, p1));
        assert!(!i.script_move(g, c, [f32::NAN, 0.0, 0.0]));
        assert!(!i.script_move(g, c, p2));
        let enabled = std::env::var("SK_REGION_SCRIPT_MOVE").map_or(true, |v| v != "0");
        assert_eq!(i.script_move(g, c, p1), enabled);
        let expected = if enabled { p1 } else { p2 };
        assert_eq!(at(&i), Some(expected));
        assert_eq!(i.drive(g, base, Some((c, p2)), false, &Ok("Sandbox".into())), Driver::Region(c));
        assert_eq!(at(&i), Some(expected), "ordinary offers do not undo a move or interrupt the package");
        assert_eq!(i.drive(g, base, Some((c, expected)), true, &Ok("Sandbox".into())), Driver::Hold);
        assert!(!i.script_move(g, c, p2), "the story already owns a held actor");
        assert_eq!(i.drive(g, base, Some((c, p2)), false, &Ok("Sandbox".into())), Driver::Region(c));
        assert_eq!(at(&i), Some(p2));
        // ... and to the exterior: the interior's region lets go; (r628) the exterior's alias region takes him (SK_EXTERIOR_ALIAS_REGIONS,
        // the server's either way), off: a game runs him, said why
        let d = i.drive(g, base, Some((0x3C, p2)), false, &Ok("Sandbox".into()));
        if exterior_alias_regions_on() {
            assert_eq!(d, Driver::Region(0x3C), "the exterior's alias region");
            assert!(i.release_unoffered_exterior(&BTreeSet::new()).iter().any(|x| x.0 == g));
        } else {
            assert!(matches!(&d, Driver::Nobody(w) if w.contains("no interior region")), "{d:?}");
        }
        assert!(!i.regions[&c].driven(g));
        // (3) a restart mid-hold: the regions come back empty; held, he stays the story's; released, the region takes him at the story's place
        assert_eq!(i.drive(g, base, Some((c, p2)), false, &Ok("Sandbox".into())), Driver::Region(c));
        assert_eq!(i.drive(g, base, Some((c, p2)), true, &Ok("Sandbox".into())), Driver::Hold);
        i.restart();
        i.sync(&[c], &stages, true, Some(10.0));
        assert_eq!(i.drive(g, base, Some((c, p2)), true, &Ok("Sandbox".into())), Driver::Hold);
        assert!(!i.regions[&c].driven(g));
        assert_eq!(i.drive(g, base, Some((c, p2)), false, &Ok("Sandbox".into())), Driver::Region(c));
        assert_eq!(at(&i), Some(p2));
        // (4) a procedure the region has no leaf for: game-run, named
        if let Some(&(c2, o, ob, op)) = placed.iter().find(|x| x.0 == c && x.1 != g) {
            i.drive(o, ob, Some((c2, op)), true, &Ok("Sandbox".into()));
            let d = i.drive(o, ob, Some((c2, op)), false, &Ok("Orbit".into())); // (r852: Guard has its leaf now; Orbit is a flyer's)
            assert!(matches!(&d, Driver::Nobody(w) if w.contains("Orbit")), "{d:?}");
        }
        // (5) the last player leaves: the region ends and its actors go back to the story
        i.sync(&[0x3C], &stages, true, Some(10.0));
        // (r628: the exterior the party went to keeps its alias region; no interior one is left)
        assert!(i.regions.keys().all(|&k| !i.is_interior(k)) && i.driver(g).is_none());
    }
}
#[allow(dead_code)]
fn _send_probe() {
    fn s<T: Send>() {}
    s::<crate::simhost::InteriorParts>();
    fn y<T: Sync + Send>() {}
    y::<sk_sim::worlddata::WorldData>();
}
