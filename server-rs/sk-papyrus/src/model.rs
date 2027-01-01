//! The server's world model as Papyrus sees it (port of papyrus/src/Model.cpp): quest state, alias
//! fills, references, items, factions and globals, plus the natives that act on them. Natives that need
//! an engine (combat, scenes, animation, movement) become *commands* for the game simulating that actor.
//! Everything that happens is appended to `events` (the cold-run timeline and the test oracle).
//!
//! Maps mirror the C++ `std::map`s as `BTreeMap`s (same iteration order) and, where the C++ uses
//! `operator[]`, entries are created the same way, so every run takes the same path as the reference.

use super::vm::{Handle, NativeCall, NativeResult, Value, Vm, World, T};
use super::{from_bytes, hex, lower};
use std::cell::Cell;
use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::rc::Rc;

pub const PLAYER_REF: u32 = 0x0000_0014;

/// (r1121, 12-29) `SK_OPEN_BY_DEFAULT` (default on; 0: off): a door the plugin places open (REFR ONAM) is open in the server's data too.
/// Off: every placed door counts as shut, so a game's load was told to shut Helgen's tower entrance 0010757B (batch-1229-0724/cab882ae:
/// `kinds digest ... told the server's (open 0010757B 0)`), Ralof's walk opened it before him and shut it behind him, and the party stood
/// outside for ten minutes: MQ101DragonAttack 25, the stair box behind that door, ends the scene's phase.
pub fn open_by_default_on() -> bool {
    std::env::var("SK_OPEN_BY_DEFAULT").map_or(true, |v| v.trim() != "0") // (r1121, 12-29)
}

/// The swinging door references with ONAM (data/open-by-default.txt, tools/re/open_by_default.py).
pub fn open_by_default(r: u32) -> bool {
    static D: std::sync::OnceLock<std::collections::BTreeSet<u32>> = std::sync::OnceLock::new();
    D.get_or_init(|| include_str!("../../data/open-by-default.txt").lines().filter(|l| !l.starts_with('#')).filter_map(|l| u32::from_str_radix(l.trim(), 16).ok()).collect()).contains(&r)
}

/// (r1126, 12-29) `SK_FILL_OWN_LOCREFS` (default off; 1: on): an alias that is "<Location>'s <Ref Type>" takes a reference of the location's OWN
/// list (LCTN LCSR), as the engine's fill does (0x1403860A0 case 2 -> 0x14038C600 walks BGSLocation +0x70 and nothing else; docs/re/AI.md). Off:
/// the first by form id in the location or any location inside it, so DLC2CultistAmbush's centre of Whiterun was a house's (0001F889, cell
/// 0001DB4E) where the games took the city's own 00029AAF, and its cultists stood on no screen (leg 05c, batch-1229-1019).
/// Off by default because it changes fills beyond that quest's (MS13 alias 2 among them: none before, the engine's 0002CEAA with it).
pub fn fill_own_locrefs_on() -> bool {
    std::env::var("SK_FILL_OWN_LOCREFS").is_ok_and(|v| matches!(v.trim(), "1" | "on" | "true" | "yes")) // (r1126, 12-29) default off
}

/// A location's own references of a type (data/location-refs.txt, tools/re/location_refs.py); None: a location the plugins do not have (a
/// mod's, a test's), whose list nobody knows.
pub fn own_location_refs(loc: u32, ref_type: u32) -> Option<&'static [u32]> {
    type Lists = std::collections::BTreeMap<u32, std::collections::BTreeMap<u32, Vec<u32>>>;
    static D: std::sync::OnceLock<Lists> = std::sync::OnceLock::new();
    let d = D.get_or_init(|| {
        let hex = |s: &str| u32::from_str_radix(s, 16).ok();
        let mut out = Lists::new();
        for l in include_str!("../../data/location-refs.txt").lines().filter(|l| !l.starts_with('#')) {
            let mut w = l.split_whitespace();
            let Some(loc) = w.next().and_then(hex) else { continue };
            let of = out.entry(loc).or_default();
            if let (Some(t), Some(refs)) = (w.next().and_then(hex), w.next()) {
                of.insert(t, refs.split(',').filter_map(hex).collect());
            }
        }
        out
    });
    d.get(&loc).map(|of| of.get(&ref_type).map_or(&[][..], |v| v.as_slice()))
}

/// (r669) The story's conditions on where the player is read every party member (GetInWorldspace, IsInInterior, GetInCurrentLoc
/// on the player: any member, as GetInCell), and a scene phase whose end waits on where the player is holds for the whole party
/// (scenes.rs `party_wait`). SK_COND_PARTY_PLACE=0: both off (the last mover's place, no wait), as before.
pub fn party_place_on() -> bool {
    std::env::var("SK_COND_PARTY_PLACE").map_or(true, |v| v != "0")
}

/// (r768, 12-16, `SK_TRIG_LOADED_ONLY`, default on; 0: off, every body the server moves is tested wherever it is, as before) The story's
/// trigger volumes test a body the server moves (a story actor's puppet, a region's NPC, a fight's foe, a flown dragon, the ride, a
/// game-run NPC at its owner's last report) only in a cell some player's game has loaded (`Model::trig_tests_body`). The engine runs a
/// trigger only while its reference has 3D, and counts a living actor only through its character controller, which it has only with its
/// 3D (docs/re/AI.md 18): a volume in a cell no game has attached never fires. Leg 12's replay (r768): with the whole party in
/// Dragonsreach, DialogueMorthalInitialScene's walkers entered CWThreatTriggerScript volumes round Morthal's houses (00063F42, 00063F3D at
/// 3 s with SK_ALIAS_WALK_HOLDS's door route; 00063F43 at 17 s without it, at a walk's end); the script's `CWs` read made the server's
/// first CWScript instance, whose OnInit set the vanilla hold owners (CWOwner: Hjaalmarch 1, Winterhold 2), and the Jarl's menu after
/// 000D23C9 offered TrapDragonA1 on a server with no hold owners.
pub fn trig_loaded_only_on() -> bool {
    std::env::var("SK_TRIG_LOADED_ONLY").map_or(true, |v| v != "0")
}

/// (r669) A scene phase held for the party (scenes.rs `party_wait`): its end conditions hold for the members `there` and not for the
/// `awaited`; `place` is where the first member there stands (space, position: the notice's goal). `told`: the last notice's time.
#[derive(Clone, Debug, PartialEq)]
pub struct PartyWait {
    pub since: f64,
    pub there: Vec<u32>,
    pub awaited: Vec<u32>,
    pub place: (u32, [f32; 3]),
    pub expired: bool,
    pub told: f64,
    pub changed: bool,
}

/// (r669) How long a scene phase waits for the party (`SK_SCENE_PARTY_WAIT_S`, default 45, the party gate's `PARTY_GATE_S`):
/// after it the phase ends with whoever is there.
pub fn scene_party_wait_s() -> f64 {
    std::env::var("SK_SCENE_PARTY_WAIT_S").ok().and_then(|v| v.parse().ok()).unwrap_or(45.0)
}

/// (r761, SK_SCENE_WAIT_REACH=1, default off) A scene's party wait does not await a member past a one-way drop (scenes.rs `party_wait`).
/// nav-helgen-party-gate, batch-1216-0129/0ca408aa: MQ101DragonAttackScene1 (000D0594) phase 20 ends on Ralof's line done and the player
/// within 512 of him on Helgen's tower top; Bjorn had already taken the route's jump down into the inn (bot-bjorn.log 01:32:52-55), so the
/// wait (server.log 5659: "its end conditions hold for 2,3 and not for 1") awaited him 45 s back up a drop no body climbs, told his game
/// "The party is waiting for you: go 8 m behind you" (ShieldKin-Bjorn.log 01:33:00.8) and, once Freya jumped too, awaited both (5748)
/// until its bound. The rule, from the server's own data: an awaited member in the wait's own space, standing more than SCENE_WAIT_DROP
/// below its place, from whom the server's navmesh has no walking way to that place (`nav_reach` Some(false): no navmesh within a route's
/// reach under them, or their island never reaches the place's) cannot come: not awaited (logged). Every member who can come there: the
/// phase ends. Not judged (awaited as before): another space (a load door may lead there), a member level with or above the place, a
/// walking way found, or no answer (no navmesh under the place, an island too large to walk through).
pub fn scene_wait_reach_on() -> bool {
    std::env::var("SK_SCENE_WAIT_REACH").is_ok_and(|v| v == "1")
}

/// (bench act1-sims, 12-26) `SK_SCENE_WAIT_AT_PLACE`, default on; 0: off, as before: a member is awaited until the phase's end conditions
/// hold for him alone, wherever he stands. STAND-IN (the party wait is this project's rule, r669; the engine has one player and no wait):
/// a member who stands within `SCENE_WAIT_PLACE_REACH` of the wait's place, in its space, is there: he came where his game was told to
/// come ("The party is waiting for you", the gate line's centre and reach: story.rs `party_wait_notices`). Origin: section-03-mq103-90-180's
/// sim on 5cc038b3d (build 468), sim-1225-223708: MS13LeverScene 0003AC45 phase 1 ends on the bandit's walk done and the player within 3,000
/// of him. Bjorn and Freya stopped 2,986 from him, the wait told the host their place (1641, 1115, -265) with reach 512, the host walked
/// to 162 units from it (3,069 from the bandit) and his pilot said "arrived"; the server awaited him there for the whole 45 s ("phase 1
/// party wait over: 45 s passed, the phase ends without 1"). The place told is where a member stands for whom the conditions hold, so it
/// can lie on the conditions' edge, and then nobody who comes to it from outside ever satisfies them.
pub fn scene_wait_at_place_on() -> bool {
    std::env::var("SK_SCENE_WAIT_AT_PLACE").map_or(true, |v| v != "0")
}

/// (r669) The reach a scene's party wait is told with (the gate line's fourth number), and (bench act1-sims, `scene_wait_at_place_on`)
/// how near its place a member is there.
pub const SCENE_WAIT_PLACE_REACH: f32 = 512.0;

/// (r811, 12-17, `SK_SCENE_WAIT_STOP_END`, on by default since batch 449, `0` off) A scene that stops ends its party waits: a script's Scene.Stop
/// (scenes.rs `Scenes::stop`) or the scene's own end in its step (the left phase's `retain`) takes each wait out of `party_waits` and,
/// unless it already ended (`expired`), queues its end in `party_waits_ended` (why "stopped"; story.rs `party_wait_notices` tells it as
/// an end that moves nobody). nav-helgen-party-gate, batch-1217-1124/ae13a63e: MQ101DragonAttackScene1 000D0594 phase 20 waited on
/// Helgen's tower top for Freya and Bjorn, who had jumped down to the inn (server.log 5756 `there 3, awaited 1,2`); the inn's box 000CD6AC
/// fired at its bound, MQ101DragonAttack 120's fragment stopped the scene (5877), and the wait stayed in `party_waits` (a stopped scene
/// never steps, so nothing asked `party_wait` again): told to every game `still ... 0.0 3 1,2` every 5 s to the end of the run (5918 on).
/// The host held "in the box, holding for the party" and Freya and Bjorn walked back to the tower top above them (bot-*.log 11:33-11:42):
/// no MQ101 180 in any game. Off: as before (a stopped scene's waits stay; a left phase's are dropped with no end told).
/// On by default since 12-17 (batch 449; =0 off): its in-game proof, nav-helgen-party-gate on dev/r811 (batch-1217-1603/33ebf29f): PASS in
/// 245.9 s, "phase 20 party wait over: the scene stopped (SK_SCENE_WAIT_STOP_END)" right after the tower scene's stop.
pub fn scene_wait_stop_end_on() -> bool {
    std::env::var("SK_SCENE_WAIT_STOP_END").map_or(true, |v| v != "0")
}

/// (r1122, 12-29) `SK_SCENE_STOP_ENDS_PACKAGES` (default on; =0 off): a scene a script stops ends the packages it has its actors on in the
/// sim that runs them, as a phase's end does. Off: the sim keeps the actor "held by a scene" that no longer plays. Leg 06
/// (batch-1229-1213): 0003528F stopped with Delphine on 00021404 in the inn; MQ106 65 moved her to Kynesgrove and the inn's sim kept her.
pub fn scene_stop_ends_packages_on() -> bool {
    std::env::var("SK_SCENE_STOP_ENDS_PACKAGES").map_or(true, |v| v != "0")
}

/// (r1123, 12-29) `SK_TRAVEL_ENDS_IN_RADIUS` (default on; 0: off, the walk ends on its target's own place): a walk the server runs away from
/// a region's sim on a package Location with a radius (a scene's or an alias's Travel, Escort, a Sandbox's walk in) ends where the engine's
/// does: along its path, the Location's arrival radius short of the goal (docs/re/AI.md 7.4, 22.1; `catchup::follow_virtual`). The radius is
/// `max(written, the base's floor)`. One place, planned as the walk starts (`Model::plan_walk_end`), read by the puppet's walk, the arrival
/// and the MoveTo's offsets. A written radius of 0, a SitTarget, a Patrol and a walk to an editor place stay exact.
/// STAND-IN, not decompiled: a spot a body's room (`WALK_END_ROOM`) of another character is passed over, for the next one nearer the goal
/// on the same path, else the next one back, else one beside it (`clear_spot`); the engine leaves that to its avoiders and character controllers (the notes have no rule).
/// Origin: whole leg 06 on g11 (batch-1229-1635/8e25e859): Delphine 00013485's Travel 000CA6DC (scene 000C65BA, "near alias 50", radius
/// 500) ended ON Iddra 0001B085, `placed 48 units on at (1252, -111, 1)`; every bot's pick on Iddra was Delphine's and MQ106 72 never came.
pub fn travel_ends_in_radius_on() -> bool {
    std::env::var("SK_TRAVEL_ENDS_IN_RADIUS").map_or(true, |v| v != "0")
}

/// (r1136, 12-29) `SK_CHARACTERS_BY_SPACE` (default on; 0: off, every reference with a state gone through at each question, as before): who
/// stands near a place is asked of the characters of that space (`Model::characters_in`), not of all the story's references. The same answer.
/// Origin: a fast travel moves the world clock some 8.6 hours, every walk the server runs is over at once and the new hour ends the quests'
/// schedules: 27 to 38 walks cut in one pass, each picking the characters out of 30,998 references again (batch-1229-0947, -1046, -1837:
/// passes of 704, 497 and 602 ms, `sim_prep` 520, 435, 514 of them, all CPU); found by r1132.
pub fn characters_by_space_on() -> bool {
    static ENV: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    CHARACTERS_BY_SPACE.get().unwrap_or_else(|| *ENV.get_or_init(|| std::env::var("SK_CHARACTERS_BY_SPACE").map_or(true, |v| v.trim() != "0"))) // (r1136, 12-29) default on; 0: off
}
thread_local! {
    static CHARACTERS_BY_SPACE: std::cell::Cell<Option<bool>> = const { std::cell::Cell::new(None) };
    /// (r1136) references gone through on this thread to find who stands near a place: counted work, for the tests
    static BODIES_LOOKED: std::cell::Cell<u64> = const { std::cell::Cell::new(0) };
}
/// (r1136) Tests: `SK_CHARACTERS_BY_SPACE` for this thread alone (None: the environment's).
pub fn set_characters_by_space(v: Option<bool>) {
    CHARACTERS_BY_SPACE.set(v);
}
/// (r1136) storyactors.rs `cut_place` went through this many (its switch off).
pub fn count_bodies_looked(n: usize) {
    BODIES_LOOKED.set(BODIES_LOOKED.get() + n as u64);
}
/// (r1136) Tests: the references gone through so far on this thread to find who stands near a place.
pub fn bodies_looked_here() -> u64 {
    BODIES_LOOKED.get()
}

/// (r1136, 12-29) `SK_ROOM_SEES_ALL` (default on; 0: off, only those with a script state or a place the server set, 3,163 of the export's 12,840;
/// a cut walk's end: only those with a state): a walk's end, and where a walk is cut, keeps a body's room (`WALK_END_ROOM`) from EVERY enabled
/// character. A cut walk goes back along its way, 96 units at a time, to the first free spot; none up to its start: one beside it
/// (`clear_spot`), as r1123's walk ends do. Origin: the first fast travel of batch-1229-1019 (leg 05c) cut Brenuin 0002C90F's walk exactly on
/// Carlotta 0001A675 (both to 000DDDC9 in the Bannered Mare), batch-1229-0959's put Sigurd 000CDD73 on the two of them: none of the three has
/// a state, so the guard saw nobody. STAND-IN as `travel_ends_in_radius_on` says: the engine leaves it to its avoiders.
pub fn room_sees_all_on() -> bool {
    static ENV: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    ROOM_SEES_ALL.get().unwrap_or_else(|| *ENV.get_or_init(|| std::env::var("SK_ROOM_SEES_ALL").map_or(true, |v| v.trim() != "0"))) // (r1136, 12-29) default on; 0: off
}
thread_local! {
    static ROOM_SEES_ALL: std::cell::Cell<Option<bool>> = const { std::cell::Cell::new(None) };
}
/// (r1136) Tests: `SK_ROOM_SEES_ALL` for this thread alone (None: the environment's).
pub fn set_room_sees_all(v: Option<bool>) {
    ROOM_SEES_ALL.set(v);
}

/// (r1136) The characters the plugins place, by the space they are placed in. Exact whatever changes after it was built, as
/// `host::ScriptedIndex` is: it holds clones of the maps it was built from, so a change to one makes another map and the next question builds
/// it again; one the server moved or made is asked for where it is now.
#[derive(Clone)]
pub(crate) struct CharacterIndex {
    built_from: (Rc<BTreeMap<u32, Ref>>, Rc<BTreeMap<u32, String>>, Rc<BTreeMap<u32, CellData>>),
    by_space: BTreeMap<u32, Vec<u32>>,
}

/// (r1123) How near another character a walk may end (units, in the plane): storyactors.rs `cut_place`'s body's room.
pub const WALK_END_ROOM: f32 = 64.0;
/// (r1123) An arrival's height reach (`FUN_141153240`, docs/re/AI.md 15's furniture arrival: |dz| < 180).
const ARRIVE_DZ: f32 = 180.0;
/// (r1123) The longest last leg planned whole; a longer one from a point of its line this near the goal (then 2048, 1024): one short search.
const WALK_END_TAIL: f32 = 4096.0;

/// (r1123) Where a walk under way will end (`Model::plan_walk_end`).
#[derive(Clone, Debug, PartialEq)]
pub struct WalkEnd {
    /// the destination's place as it was planned (moved off it: planned again on arrival)
    pub dest_at: (u32, [f32; 3]),
    pub from: (u32, [f32; 3]),
    /// the package's written radius
    pub radius: f32,
    /// where the walk ends, and how much of its path is left from there to the destination
    pub end: (u32, [f32; 3]),
    pub back: f32,
}

/// (r761) A drop no body climbs back: more than a jump rises (fJumpHeightMin 76) with a step (the character controller's ~50) on top, under
/// the tower's (Bjorn and Freya stood 210-350 below the wait's place on the inn's roof and upper floor).
pub const SCENE_WAIT_DROP: f32 = 150.0;

/// (r761) The server's walking reach over the navmesh: (world, interior cell (0 in a worldspace), from, to) -> Some(true) a walking way;
/// Some(false) none (no navmesh within a route's reach under `from`, or its island never reaches `to`'s); None: not known (no navmesh
/// under `to`, an island larger than the walk looks through). Story::load sets it from gamedata::navmesh `walkable_to` (`Model::nav_reach`).
pub type NavReach = Rc<dyn Fn(u32, u32, [f32; 3], [f32; 3]) -> Option<bool>>;
/// (round 366) Whether a two-state activator's script reads the ledger's `act2` value as its isOpen (`Model::ledger_vars`).
pub fn act2_script_var_on() -> bool {
    std::env::var("SK_ACT2_SCRIPT_VAR").map_or(true, |v| v != "0")
}

/// (mq-run round 383) Whether a dialogue line's GetVMScriptVariable reads a reference's script variable as the VM has it now
/// (`Model::dialogue_ref_vars`, story.rs `talk_parts`). `SK_DLG_REF_VARS=0`: the model's copy as it was (a quest's own only).
pub fn dlg_ref_vars_on() -> bool {
    std::env::var("SK_DLG_REF_VARS").map_or(true, |v| v != "0")
}

/// The scripts whose OnActivate flips a two-state activator (Quests.cpp `TwoStateOpen` binds the same three; storyact.rs `TWO_STATE`).
pub const TWO_STATE: [&str; 3] = ["default2stateactivator", "duncgdefault2stateactivator", "dlc1_2stateactivatorwithglobal"];
/// RACE DATA flag Allow PC Dialogue (TESRace flags bit 21).
pub const RACE_ALLOW_PC_DIALOGUE: u32 = 0x0020_0000;
/// RACE DATA flag Can't Open Doors (bit 20).
pub const RACE_CANT_OPEN_DOORS: u32 = 0x0010_0000;
/// The calendar's globals (Skyrim.esm GLOB): read from the world clock (`Model::global_value`).
pub const GAME_HOUR: u32 = 0x0000_0038;
pub const GAME_DAYS_PASSED: u32 = 0x0000_0039;
pub const PLAYER_BASE: u32 = 0x0000_0007;

/// Round 84's HasLoaded3D on an NPC by the party's places (`Model::npc_loaded_3d`); SK_STORY_NPC_3D=0 refuses it as before.
fn npc_3d_on() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var("SK_STORY_NPC_3D").map_or(true, |v| v != "0"))
}

/// mq-run round 114: the story's Game.TeachWord / Game.UnlockWord are also engine calls for every game (each teaches its own player: in
/// co-op the whole party learns it), as an AddItem on the player is. Before, they were the server's record alone, so no player in the gym
/// ever learned a word a fragment teaches (MQ206 70's Fragment_12: Dragonrend's Joor, Zah, Frul), and MQ206 140 waited for good for a
/// Dragonrend no one could shout. SK_STORY_WORD_CALLS=0: the record alone, as before.
pub(crate) fn word_calls_on() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var("SK_STORY_WORD_CALLS").map_or(true, |v| v != "0"))
}

/// mq-run round 328: a word of power the story TEACHES is known, not unlocked: Game.IsWordUnlocked says no until Game.UnlockWord (the
/// engine's rule). Before, the server's Game.TeachWord marked the word unlocked, so MQ105 120's Fragment_115 (`if !IsWordUnlocked(Wuld)
/// UnlockWord(Wuld) elseif !IsWordUnlocked(Nah) UnlockWord(Nah) else UnlockWord(Kest)`), run after 110 taught Wuld, unlocked Nah
/// 0002F7BC: the guests' games were told to unlock a word they were never taught and Whirlwind Sprint never cast (batch-1204-2209 leg
/// 05b; the host's own engine unlocked Wuld). SK_STORY_WORDS_PARTY=0: as before (`Model::teach_unlocks`).
pub fn words_party_on() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var("SK_STORY_WORDS_PARTY").map_or(true, |v| v != "0"))
}

/// Round 99's IsBleedingOut on a story actor the server's fight struck down and kept (`Model::bleeding`); SK_STORY_BLEEDOUT=0 refuses it as
/// before.
fn bleedout_on() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var("SK_STORY_BLEEDOUT").map_or(true, |v| v != "0"))
}

/// mq-run round 324: the server's VM owns a two-state activator a script activates. A script's `ObjectReference.Activate` on one
/// (the pillar puzzle's lever and pillars on Bleak Falls Barrow's gate, docs/re/INTERACTION.md section 14) flips it in the model
/// (`Model::script_activates_two_state`), the flip is queued in `act2_flips` for the server's `act2` fact, the command goes to no
/// game, and a script's `GetOpenState` reads the model (`Model::open_state`). SK_ACT2_VM_OWNS=0: off (Activate is a command for the
/// games and nothing else; GetOpenState is an unbound native answering 0, as before).
pub fn act2_vm_owns_on() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var("SK_ACT2_VM_OWNS").map_or(true, |v| v != "0"))
}

/// mq-run round 159: an SF_ scene fragment script's property, absent from the export, is its scene's quest's same-named property
/// (`property_value`). SK_SCENE_FRAG_PROPS=0: off (None, as before).
pub fn scene_frag_props_on() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var("SK_SCENE_FRAG_PROPS").map_or(true, |v| v != "0"))
}

/// A door's open or close animation, where the server has no length of the door's own (`Model::door_secs`). A stand-in: the hinged
/// doors' `Open` / `Close` controller sequences the server reads (nif.rs `DoorAnim`, docs/re/AI.md "Swing") are each one second long;
/// a gate's model (MQ105's sprint trial gate 0003FAFB, base 000BEC6F) is not in the cell cache, and in game it shuts in about a second.
pub const DOOR_MOVE_S: f64 = 1.0;

/// From a script's `SetAllowFlying(false)` to the actor on the ground (`GetIsFlying` 0): a stand-in for the engine's forced landing
/// (the flight procedures are not decompiled, docs/re/AI.md GetIsFlying 594), the length of a dragon's landing approach.
pub const LANDING_S: f64 = 8.0;

/// Round 92's exterior cell in its worldspace's location for an editor location (`Model::cell_location`); SK_STORY_NO_CELL_WORLD_LOC=1
/// reads the cell's own only, as before.
/// Round 100's enable parents (world.txt / --activate-parents XE lines, `Model::follow_enable_parent`): a reference's Enable or Disable
/// on the server carries its enable children with it, and a child whose parent starts off starts off. SK_STORY_NO_ENABLE_PARENTS=1: off
/// (each reference only as its own scripts and D line leave it, as before).
pub fn enable_parents_on() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var("SK_STORY_NO_ENABLE_PARENTS").is_err())
}

/// (r1051, 12-26, `SK_ENABLE_PARENT_REFUSES`, default on; 0: accepted, as before) A script's Enable or Disable on a reference with an
/// enable-state parent is refused, as the engine's natives refuse it (docs/re/ENABLE.md 2: Enable +0x9E4100, Disable +0x9E3F00).
pub fn enable_parent_refuses_on() -> bool {
    std::env::var("SK_ENABLE_PARENT_REFUSES").map_or(true, |v| v.trim() != "0") // (r1051, 12-26)
}

/// (r1051, 12-26, `SK_ENABLE_CHILD_STARTS`, default on; 0: its own flag and its parent must both allow it, as before) At load a child's
/// state is its parent's alone, or the opposite (docs/re/ENABLE.md 4: +0x296810, +0x298AB0): its own "initially disabled" flag is written over.
pub fn enable_child_starts_on() -> bool {
    std::env::var("SK_ENABLE_CHILD_STARTS").map_or(true, |v| v.trim() != "0") // (r1051, 12-26)
}

/// (r1057, 12-26, `SK_RECORD_CHILD_FOLLOWS`, default on; 0: such a child is put at its start state, as before) A runtime record names the
/// references that differ from their start state, by the start rule of the server that wrote it. A child it is silent on, under a parent
/// that is not at its start state, is where the engine's rule has it: as that parent, or the opposite (docs/re/ENABLE.md 3 and 4). The
/// writer names a child that is not (`Model::unlike_their_parents`), so a record needs no word of which rule wrote it.
pub fn record_child_follows_on() -> bool {
    std::env::var("SK_RECORD_CHILD_FOLLOWS").map_or(true, |v| v.trim() != "0") // (r1057, 12-26)
}

fn cell_world_location_on() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var("SK_STORY_NO_CELL_WORLD_LOC").is_err())
}

/// (bench world-encounters, 12-23) default on; 0: off, as before (a created actor alias is made only when a script first asks
/// for it). `SK_SM_CREATED_ACTORS`: a quest the server's own Story Manager starts (`start_with_event`) gets its created actor aliases
/// (ALCO, base NPC_, made At another alias) at its start, each at its create-at alias's reference when that alias fills with a real
/// reference (`Model::create_start_actors`). Before, 19 of the 25 world encounters the server starts in Act 1's cells with no actor
/// (r973) had a marker alias that fills when asked (IsLinkedTo the trigger, HasRefType), and nothing ever asked: their scripts only
/// hear events of the actors (WEAliasScript), so no actor was made and no game showed the encounter.
pub fn sm_created_actors_on() -> bool {
    std::env::var("SK_SM_CREATED_ACTORS").map_or(true, |v| v != "0")
}

/// (r1025, 12-25; r1014's draft) default on; 0: off, as before (such an actor is made when a script or a scene first asks for its alias, and
/// enabled whatever its record says). `SK_CREATED_AT_START`: a quest gets its created actors (ALCO, base NPC_, made At another alias) at its
/// start HOWEVER it starts (a script's Start, a stage, a seed, a restore), as the engine does: every start save taken while MQ101 runs holds
/// all 17 of its actors and every one while MQ104 runs all 8 (out/reports/r1012/census.txt). The server had no Headsman at Helgen's execution
/// (0003372B alias 47: nothing asks for it) and none of MQ104's guards through the dragon fight, so it named none and each game held its own.
/// One whose alias is Initially Disabled (FNAM 0x8000) is made disabled, until the story enables it. A restore remakes them the same way and
/// keeps what the done stages' fragments did to them (`restore_fragment_state`, the MoveTo and Kill calls).
pub fn created_at_start_on() -> bool {
    std::env::var("SK_CREATED_AT_START").map_or(true, |v| v.trim() != "0") // (r1025, 12-25) default on; 0: off
}

/// (r989, 12-23) default on; 0: off, as before (such an alias is filled when a script first asks). `SK_SM_MATCH_FILLS`: a quest the
/// Story Manager starts with created actors gets its find-matching aliases filled at its start too (`Model::fill_start_matches`), as the
/// engine fills every alias before the quest runs. No script of an encounter asks for its destination, so WERoad02's, WERoad11's,
/// WERoad10's and WEDL02's travellers had packages to "alias 45 / 39 / 44" that the story held empty, and stood.
pub fn sm_match_fills_on() -> bool {
    std::env::var("SK_SM_MATCH_FILLS").map_or(true, |v| v != "0")
}

/// (mq-run round 173) A created alias made In its create-at alias's inventory (bindings.txt `N .. in`): its container is that alias's
/// reference (`Model::container_of`), and a running quest's scripted created item aliases are made when the engine makes them, at
/// the quest's start (`Model::fill_created_items`), not only when a script first asks. SK_ALIAS_CREATE_IN=0: the old ways (At only,
/// made on first ask).
fn create_in_on() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var("SK_ALIAS_CREATE_IN").map_or(true, |v| v != "0"))
}

/// (mq-run round 98) A story dragon's flight on the server (`Model::flying`). `state` is Papyrus GetFlyingState's value: 0 on the
/// ground, 1 taking off, 2 cruising, 3 hovering, 4 landing (the engine's writers of the flyState bits were not found, docs/re/AI.md
/// 2250: these are the server's own states for the flight it runs, a stand-in). `allow` is SetAllowFlying's last word (true until
/// a script says false: the engine's default for a flying race), `fight` whether its ground fight runs (false after StopCombat).
/// `path` / `space` / `t0` / `speed`: a scene's flight along its package's route (`scene` while the scene's action runs it; scene clock).
#[derive(Clone, Debug, PartialEq)]
pub struct Flight {
    pub state: i32,
    pub allow: bool,
    pub fight: bool,
    pub scene: bool,
    pub space: u32,
    pub path: Vec<[f32; 3]>,
    pub t0: f32,
    pub speed: f32,
}

impl Default for Flight {
    fn default() -> Self {
        Flight { state: 0, allow: true, fight: true, scene: false, space: 0, path: Vec::new(), t0: 0.0, speed: 0.0 }
    }
}

/// The point `d` units along `path` (its last point past the end): (point, past the end).
pub fn along_path(path: &[[f32; 3]], d: f32) -> Option<([f32; 3], bool)> {
    let mut left = d.max(0.0);
    for w in path.windows(2) {
        let seg = ((w[1][0] - w[0][0]).powi(2) + (w[1][1] - w[0][1]).powi(2) + (w[1][2] - w[0][2]).powi(2)).sqrt();
        if left <= seg {
            let f = if seg > 0.0 { left / seg } else { 0.0 };
            return Some(([w[0][0] + (w[1][0] - w[0][0]) * f, w[0][1] + (w[1][1] - w[0][1]) * f, w[0][2] + (w[1][2] - w[0][2]) * f], false));
        }
        left -= seg;
    }
    path.last().map(|&p| (p, true))
}

/// (r1129) The point `d` units along a way (`Model::way_points`), in the later space where `d` is a load door's.
pub fn along_way(way: &[(u32, [f32; 3], f32)], d: f32) -> Option<(u32, [f32; 3])> {
    let i = way.iter().rposition(|p| p.2 <= d).unwrap_or(0);
    let (s, a, at) = *way.get(i)?;
    let Some(&(s2, b, to)) = way.get(i + 1).filter(|n| n.0 == s && n.2 > at) else { return Some((s, a)) };
    let f = ((d - at) / (to - at)).clamp(0.0, 1.0);
    Some((s2, [a[0] + (b[0] - a[0]) * f, a[1] + (b[1] - a[1]) * f, a[2] + (b[2] - a[2]) * f]))
}

/// A path's length.
pub fn path_len(path: &[[f32; 3]]) -> f32 {
    path.windows(2).map(|w| ((w[1][0] - w[0][0]).powi(2) + (w[1][1] - w[0][1]).powi(2) + (w[1][2] - w[0][2]).powi(2)).sqrt()).sum()
}

#[derive(Clone, Default)]
pub struct QuestState {
    pub running: bool,
    pub completed: bool,
    pub initialized: bool, // its scripts have had OnInit
    pub stage: i32,
    pub done: BTreeSet<i32>,
    pub objectives: BTreeMap<i32, String>, // index -> "displayed" | "completed" | "failed"
    pub fills: BTreeMap<i32, u32>,         // alias id -> reference
    pub unfillable: BTreeSet<i32>,         // aliases a fill without stand-ins found nothing for
    pub stopped: bool,                     // it ran and stopped here (a Run Once quest never starts again)
}

#[derive(Clone, Debug)]
pub struct RefState {
    pub enabled: bool,
    pub dead: bool,
    pub locked: bool,
    pub items: BTreeMap<u32, i32>,    // base form -> count
    pub factions: BTreeMap<u32, i32>, // faction -> rank
    pub av: BTreeMap<String, f32>,    // actor values (lower-case name) as changed by scripts
    pub relationships: BTreeMap<u32, i32>,
    pub essential: Option<bool>, // as set by scripts; unset: the plugin's flags
    pub protected_flag: Option<bool>,
    pub invulnerable: Option<bool>,
    pub cleared: bool, // locations
    pub spells_added: BTreeSet<u32>,
    pub spells_removed: BTreeSet<u32>,
    pub on_map: bool,
    pub fast_travel: bool,
    /// SetDestroyed
    pub destroyed: bool,
    /// Actor.SetGhost
    pub ghost: bool,
    pub owner: Option<u32>, // SetFactionOwner/SetActorOwner (0: nobody)
    /// Actor.AllowPCDialogue as a script set it (unset: the race's Allow PC Dialogue flag, or defaultAllowPCDialogueScript)
    pub pc_dialogue: Option<bool>,
    /// (r1017) a script (a restored fragment, the gym's fixture) has enabled or disabled it: its `enabled` is the story's word, not a start value
    pub switched: bool,
}

impl Default for RefState {
    fn default() -> Self {
        RefState {
            destroyed: false,
            ghost: false,
            enabled: true,
            dead: false,
            locked: false,
            items: BTreeMap::new(),
            factions: BTreeMap::new(),
            av: BTreeMap::new(),
            relationships: BTreeMap::new(),
            essential: None,
            protected_flag: None,
            invulnerable: None,
            cleared: false,
            spells_added: BTreeSet::new(),
            spells_removed: BTreeSet::new(),
            on_map: false,
            fast_travel: false,
            owner: None,
            pc_dialogue: None,
            switched: false,
        }
    }
}

/// Which script-settable actor flag an ActorFlag query reads.
#[derive(Clone, Copy)]
pub enum Flag {
    Essential,
    Protected,
    Invulnerable,
}

impl RefState {
    pub fn flag(&mut self, f: Flag) -> &mut Option<bool> {
        match f {
            Flag::Essential => &mut self.essential,
            Flag::Protected => &mut self.protected_flag,
            Flag::Invulnerable => &mut self.invulnerable,
        }
    }
}

/// RegisterForLOS & co: the game simulating the viewer reports line-of-sight changes.
#[derive(Clone)]
pub struct LosWatch {
    pub h: Handle,
    pub script: String,
    pub viewer: u32,
    pub target: u32,
    pub gain: bool,
    pub lost: bool,
    pub single: bool,
    pub seen: bool, // (the server's LOS test, host.rs `los_tick`: the viewer had the target in sight at the last test)
}

/// RegisterForAnimationEvent on a reference (`source`): the script (`h`, a form's or an alias's) hears `event` from that reference's
/// behaviour graph. The server's own idle ends (host.rs `anim_tick`) deliver the ones an idle it played ends with.
#[derive(Clone)]
pub struct AnimWatch {
    pub h: Handle,
    pub source: u32,
    pub event: String,
}

/// An idle a script played on an actor (Actor.PlayIdle) and when its clip ends (idles.txt `clip=`, the behaviour graph's clip length).
#[derive(Clone)]
pub struct IdleEnd {
    pub due: f64,
    pub actor: u32,
    pub idle: u32,
}

/// RegisterForUpdate & co: OnUpdate / OnUpdateGameTime delivered to every script on the registered object (one registration per object;
/// `script` is the one that registered).
#[derive(Clone, Debug)]
pub struct Timer {
    pub h: Handle,
    pub script: String,
    pub event: String,
    pub due: f64,
    pub interval: f64, // 0 = single
    pub game: bool,    // due and interval are in game days (the world clock, which can jump), not seconds
}

/// (mq-run round 298) What a restore's re-read of the done stages' fragments did beyond the state it keeps itself
/// (`Model::restore_fragment_state`): its log lines; the scenes its calls started (true) or stopped (false), as (scene, quest,
/// stage, start), in the order they ran; the update registrations it made that the model did not have.
/// (r613) The calls that change an actor's standing toward others (the on-sight rule's inputs): a fragment making one is re-read by
/// a restore for them (`Model::reread_relations`).
pub const RELATION_CALLS: [&str; 13] = [
    "setenemy", "setally", "setreaction", "addtofaction", "removefromfaction", "removefromallfactions", "setfactionrank", "modfactionrank",
    "setrelationshiprank", "setav", "setactorvalue", "forceav", "forceactorvalue",
];
const REL_ONLY: &str = "\u{2}";
/// (r1025) The calls a restore's re-read keeps of a quest's created actors (no save tells the server where a script put one, or that it
/// killed it): a fragment making one is re-read for them. Their Enable and Disable are `Story::restore_enables`'.
const CAST_CALLS: [&str; 4] = ["moveto", "trytomoveto", "kill", "killessential"];
const CAST_ONLY: &str = "\u{3}";

#[derive(Clone, Debug, Default)]
pub struct FragmentReread {
    pub lines: Vec<String>,
    pub scenes: Vec<(u32, u32, i32, bool)>,
    pub timers: Vec<Timer>,
    /// (r471) the fights its calls started on the player (`Actor.StartCombat(player)`), as (actor, quest, stage), in the order they
    /// ran: only when `Model::reread_combats` (then a fragment that calls StartCombat is re-read too). Nothing else of them is kept:
    /// the caller decides which still stand (`Story::restore`, the server's story foes).
    pub combats: Vec<(u32, u32, i32)>,
    /// (r1021) the same for `StartCombat` on another actor: (actor, target, quest, stage)
    pub pairs: Vec<(u32, u32, u32, i32)>,
    /// (r625) the restraints its calls made (`Actor.SetRestrained`), as (actor, on), in the order they ran; (0, false) where a done
    /// stage's fragment that is not re-read calls SetRestrained (its target unknown here: every restraint before it is void). The
    /// caller folds them into the ones that still stand (`Story::restore`, the story actors' holds).
    pub restraints: Vec<(u32, bool)>,
}

#[derive(Clone)]
pub struct Fragment {
    pub stage: i32,
    pub script: String,
    pub function: String,
}

/// (r958) The search of a "find matching reference" fill.
#[path = "fillscan.rs"]
mod fillscan;

/// One plugin condition (CTDA): `func(params) <op> value`, OR-chained to the next one if `or_next`.
#[derive(Clone, Default)]
pub struct Condition {
    pub func: u16,
    pub op: u8, // 0 ==, 1 !=, 2 >, 3 >=, 4 <, 5 <=
    pub or_next: bool,
    pub use_aliases: bool,
    pub value: f32,
    pub global: u32, // compare against this global's value instead
    pub p1: u32,
    pub p2: u32,
    pub run_on: u32, // 0 subject, 2 a reference, 7 story event data, ...
    pub reference: u32,
    pub p3: i32, // run on event data: the member ("R1" as a 2-char code)
    pub var: String, // GetVMQuestVariable / GetVMScriptVariable: the variable's name (lower-case)
}

/// A Story Manager event: its type ("SCPT", "CLOC", "KILL"...) and its data by member (L1/L2
/// locations, R1/R2 references, K1 the keyword, V1/V2 values).
#[derive(Clone, Default)]
pub struct StoryEvent {
    pub ty: String,
    pub forms: BTreeMap<String, u32>,
    pub values: BTreeMap<String, f32>,
}

/// The Story Manager tree (SMEN/SMBN/SMQN).
#[derive(Clone)]
pub struct StoryNode {
    pub kind: char, // 'E' event, 'B' branch, 'Q' quest node
    pub parent: u32,
    pub previous: u32,
    pub flags: u32, // quest nodes: quest flags << 16
    pub max_concurrent: u32,
    pub num_quests: u32,
    pub event: String,
    pub conditions: Vec<Condition>,
    pub quests: Vec<(u32, u32)>, // quest nodes: (quest, flags), tried in order
}

impl Default for StoryNode {
    fn default() -> Self {
        StoryNode { kind: 'B', parent: 0, previous: 0, flags: 0, max_concurrent: 0, num_quests: 0, event: String::new(), conditions: Vec::new(), quests: Vec::new() }
    }
}

#[derive(Clone, Default)]
pub struct QuestBinding {
    pub editor_id: String,
    pub scripts: Vec<String>,
    pub props: BTreeMap<String, BTreeMap<String, Value>>, // script (lower) -> prop (lower) -> value
    pub fragments: Vec<Fragment>,
    pub alias_scripts: BTreeMap<i32, Vec<String>>,
    pub alias_props: BTreeMap<i32, BTreeMap<String, BTreeMap<String, Value>>>,
    pub forced_refs: BTreeMap<i32, u32>,        // alias -> reference (plugin ALFR)
    pub unique_actors: BTreeMap<i32, u32>,      // alias -> NPC base whose one placed actor fills it (ALUA)
    pub externals: BTreeMap<i32, (u32, i32)>,   // alias -> (quest, alias) (ALEQ/ALEA)
    pub creates: BTreeMap<i32, u32>,            // alias -> base object to create (ALCO)
    pub create_at: BTreeMap<i32, i32>,          // created alias -> the alias it's placed at (ALCA)
    /// created aliases made In their create-at alias's inventory (ALCA flag 0x8000, bindings.txt `N .. in`), not At it (mq-run round
    /// 173: MQ103's Dragonstone, alias 18, in the barrow's boss, alias 52)
    pub create_in: BTreeSet<i32>,
    pub conditions: BTreeMap<i32, Vec<Condition>>, // alias -> fill conditions (find matching reference)
    pub forced_locations: BTreeMap<i32, u32>,   // location alias -> location (ALFL)
    pub from_alias: BTreeMap<i32, (i32, u32)>,  // location alias -> (ref alias, keyword) (ALFA/KNAM)
    pub location_refs: BTreeMap<i32, (i32, u32)>, // ref alias -> (location alias, ref type) (ALRT)
    pub location_aliases: BTreeSet<i32>,
    pub start_event: String,                    // the story event that starts it (ENAM)
    pub start_conditions: Vec<Condition>,       // its Story Manager conditions
    pub event_fills: BTreeMap<i32, String>,     // alias -> story event member (ALFE/ALFD)
    pub alias_packages: BTreeMap<i32, Vec<u32>>, // alias -> its package stack (ALPC), in order (`AK`)
    /// (mq-run round 186) alias -> (its FNAM flags, its fill type as the record gives it), from bindings.txt `AL <alias> <hex> <type>`
    /// (quest_catalog.py). Empty for an older catalogue: then every unfilled alias gets a stand-in, as before.
    pub alias_info: BTreeMap<i32, (u32, String)>,
}

/// QUST alias FNAM: Optional (CommonLibSSE BGSBaseAlias::FLAGS kOptional, 1 << 1).
pub const ALIAS_OPTIONAL: u32 = 0x2;
/// QUST alias FNAM: No Fill Type (0x800; xEdit/UESP): filled by script only, and the quest starts without it (mq-run round 186: every
/// one of the 34 non-optional aliases with no fill data has it).
pub const ALIAS_NO_FILL_TYPE: u32 = 0x800;
/// QUST alias FNAM: Initially Disabled (0x8000; xEdit/UESP).
pub const ALIAS_INITIALLY_DISABLED: u32 = 0x8000;
/// QUST alias FNAM: Matching Ref - In Loaded Area (0x20).
pub const ALIAS_IN_LOADED_AREA: u32 = 0x20;

impl QuestBinding {
    /// (mq-run round 186) Whether the engine leaves this alias empty (None) when its fill finds nothing, instead of the quest not
    /// starting: an Optional or No Fill Type alias whose fill is one the server runs as the engine does (no fill data at all: a
    /// script fills it; a forced / unique actor / external / created / location / location-ref-type / find-matching fill that found
    /// nothing). An event or near-alias fill the server does not run yet, a non-optional alias, or an alias an older catalogue has
    /// no `AL` line for keeps the stand-in.
    pub fn empty_when_unfilled(&self, alias: i32) -> bool {
        self.alias_info.get(&alias).is_some_and(|(flags, fill)| {
            flags & (ALIAS_OPTIONAL | ALIAS_NO_FILL_TYPE) != 0
                && !matches!(fill.as_str(), "event" | "near_alias")
                // a find-matching fill "in loaded area" (0x20) depends on what the games have loaded, which the server's
                // candidates do not know (WIDragonKilled's spectators): its stand-in stays
                && !(fill == "conditions" && flags & ALIAS_IN_LOADED_AREA != 0)
        })
    }
}

#[derive(Clone, Debug, Default)]
pub struct Ref {
    pub base: u32,
    pub cell: u32,
    pub pos: [f32; 3],
    pub rot: [f32; 3],
    pub links: Vec<(u32, u32)>, // (keyword or 0, linked ref)
}

#[derive(Clone, Debug, Default)]
pub struct CellData {
    pub location: u32,
    pub world: u32,
    pub interior: bool,
    pub grid: Option<(i32, i32)>, // exterior grid (XCLC; newer exports)
    pub persistent: bool,         // a worldspace's persistent cell (newer exports)
}

#[derive(Clone, Copy, Debug)]
pub struct Npc {
    pub level: i32,
    pub race: u32,
    pub crime_faction: u32,
    pub flags: u32, // ACBS flags: 0x1 female, 0x2 essential, 0x20 unique, 0x800 protected
    pub voice: u32,
    pub tmpl: u32,
    pub tmpl_flags: u32, // 0x1 traits (race, sex, voice) from the template
    /// ACBS calc min and max level (0 none), for the PC-level-mult NPCs
    pub calc_min: u16,
    pub calc_max: u16,
    /// AIDT bytes 0..3: aggression, confidence (0 cowardly .. 4 foolhardy), energy level, morality (NX lines; older exports have none)
    pub ai: Option<[u8; 4]>,
    /// The NPC record's 18 base skills in DNAM order (one-handed .. enchanting; NS lines). The 18 offsets that follow are not read:
    /// how the engine turns them into the actor value at a level is not decompiled.
    pub skills: Option<[u8; 18]>,
}

impl Default for Npc {
    fn default() -> Self {
        Npc { level: 1, race: 0, crime_faction: 0, flags: 0, voice: 0, tmpl: 0, tmpl_flags: 0, calc_min: 0, calc_max: 0, ai: None, skills: None }
    }
}

#[derive(Clone, Copy, Debug, Default)]
pub struct Relationship {
    pub a: u32,
    pub b: u32,
    pub association: u32, // NPC bases; for parent/child associations `a` is the parent
    pub rank: i32,        // 4 lover .. 0 acquaintance .. -4 archnemesis
}

/// Static world data exported from the plugins (world_export.py / shieldkin-gamedata world).
/// (`types` and `refs` are shared, copy-on-write: a model cloned from a loaded one - the model gym starts every run
/// from the same loaded world - does not copy a million entries.)
#[derive(Default, Clone, Debug)]
pub struct WorldData {
    pub types: Rc<BTreeMap<u32, String>>, // record type ("NPC_", "ACHR", ...)
    pub refs: Rc<BTreeMap<u32, Ref>>,
    /// (mq-run round 168: shared and copy-on-write as `refs` is: `host::ScriptedIndex` holds a clone, so any change makes a new map
    /// and the index sees it)
    pub cells: Rc<BTreeMap<u32, CellData>>,
    /// (worldspace, grid x, grid y) -> the exterior cell's location (XLCN; 0 none): where a player in a worldspace is
    pub exterior_cells: BTreeMap<(u32, i32, i32), u32>,
    /// worldspace -> its own location (WRLD XLCN; the per-build scenes.txt `WL` lines, scene_export.py): an exterior cell with none
    /// is in its worldspace's (`exterior_location`)
    pub world_location: BTreeMap<u32, u32>,
    pub keywords: BTreeMap<u32, Vec<u32>>,
    pub lists: BTreeMap<u32, Vec<u32>>,
    pub npcs: BTreeMap<u32, Npc>,
    pub globals: BTreeMap<u32, f32>,
    pub parent_location: BTreeMap<u32, u32>,
    pub ref_types: BTreeMap<u32, Vec<u32>>, // ref -> location ref types (XLRT)
    pub npc_factions: BTreeMap<u32, Vec<(u32, i32)>>,
    pub race_flags: BTreeMap<u32, u32>, // RACE DATA flags: 0x4 child
    /// faction vendor data (FV / FVC lines) and the races' spells (RS)
    pub vendors: BTreeMap<u32, sk_sim::ai::conditions::Vendor>,
    pub race_spells: BTreeMap<u32, Vec<u32>>,
    pub relationships: Vec<Relationship>,
    pub associations: BTreeMap<u32, (u32, String)>, // ASTP -> (flags: 0x1 family, editor id)
    pub faction_relations: BTreeMap<u32, Vec<(u32, i32)>>,
    pub values: BTreeMap<u32, i32>,
    pub spells: BTreeMap<u32, Vec<u32>>,
    pub scene_quests: BTreeMap<u32, u32>,
    pub owners: BTreeMap<u32, u32>,
    pub load_order: Vec<String>, // plugin names; a form id's high byte indexes this
    /// a reference -> its activate parents (XAPR, world.txt XA lines): activating a parent activates it (a lever's gates)
    pub activate_parents: BTreeMap<u32, Vec<u32>>,
    pub scripts: BTreeMap<u32, Vec<String>>,
    /// a placed reference's primitive (XPRM, world.txt XP lines): half extents (game units, the reference's scale applied), and
    /// whether it is a sphere (type 2: radius `half[0]`). Boxes (type 1) and spheres only: the trigger volumes (server-rs storytrig.rs)
    pub primitives: BTreeMap<u32, ([f32; 3], bool)>,
    /// placed references that start disabled (REFR record flag 0x800, world.txt D lines): until a script enables one, it is off
    /// (MQ106's room trigger 0003FB03, enabled by MQ106 10's fragment; server-rs story.rs `ref_enabled`)
    pub initially_disabled: BTreeSet<u32>,
    /// (r664) a light's record flags (LIGH DATA flags, world.txt LG lines: 0x2 "can be carried"): a light no player can carry is placed
    /// world furniture a script switches (server-rs storytrig.rs `switched_kind`); a carried one (a torch) is an item
    pub light_flags: BTreeMap<u32, u32>,
    /// enable parents (XESP, world.txt XE lines): parent -> its children, each with the "opposite of the parent" flag (XESP flags 0x1).
    /// A world-wide table (Skyrim's plugins: about 36 000 pairs, up to 1 142 children under one marker): a parent's change walks only
    /// its own children (`Model::follow_enable_parent`). `enable_parent` is the other way, one parent per reference (the last plugin's).
    pub enable_children: BTreeMap<u32, Vec<(u32, bool)>>,
    pub enable_parent: BTreeMap<u32, (u32, bool)>,
    /// cell -> its placed references that have scripts (on the reference or its base), ascending: who hears OnCellAttach / OnLoad / OnCellDetach
    pub cell_scripted: Rc<BTreeMap<u32, Vec<u32>>>,
    pub props: BTreeMap<u32, BTreeMap<String, BTreeMap<String, Value>>>, // form -> script -> prop
    /// dialogue.txt (tools/re/dialogue_export.py): the quest an info's topic belongs to (TopicInfo.GetOwningQuest)
    pub info_quests: BTreeMap<u32, u32>,
    /// an info's fragments: (script, Begin function, End function)
    pub info_fragments: BTreeMap<u32, (String, Option<String>, Option<String>)>,
    /// an AI package's fragments (scenes.txt `PF`, scene_export.py): package -> (script, [begin, end, change] function)
    pub package_fragments: BTreeMap<u32, (String, [Option<String>; 3])>,
    /// a package's owner quest (PACK QNAM, the `PF` line's quest=): Package.GetOwningQuest
    pub package_quests: BTreeMap<u32, u32>,
    /// how many scene/package fragment script properties the export carried (scenes.txt `FP`, mq-run round 161)
    pub fragment_props: usize,
}

impl WorldData {
    /// `child`'s enable parent (an XE line): one per reference, a later line replacing an earlier (a later plugin's override). A
    /// reference that is its own parent is ignored. Returns whether it was new or changed.
    pub fn add_enable_parent(&mut self, child: u32, parent: u32, opposite: bool) -> bool {
        if child == parent || child == 0 || parent == 0 {
            return false;
        }
        if let Some(&(was, was_opp)) = self.enable_parent.get(&child) {
            if (was, was_opp) == (parent, opposite) {
                return false;
            }
            if let Some(v) = self.enable_children.get_mut(&was) {
                v.retain(|&(k, _)| k != child);
            }
        }
        self.enable_parent.insert(child, (parent, opposite));
        self.enable_children.entry(parent).or_default().push((child, opposite));
        true
    }
}

/// When an AI package's fragment runs (PACK VMAD fragment flags 1, 2, 4).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PackageWhen {
    /// the actor started running the package
    Begin,
    /// the package completed (a Travel arrived, a tree's completing leaf succeeded)
    End,
    /// the actor left the package for another before it completed
    Change,
}

impl PackageWhen {
    pub fn index(self) -> usize {
        match self {
            PackageWhen::Begin => 0,
            PackageWhen::End => 1,
            PackageWhen::Change => 2,
        }
    }
    pub fn name(self) -> &'static str {
        ["begin", "end", "change"][self.index()]
    }
}

/// A reference made at runtime (created aliases, PlaceAtMe): its base object and where it was placed:
/// a reference, or (for created aliases) the alias of its quest it's created at, filled when asked.
#[derive(Clone, Copy)]
pub(crate) struct Created {
    pub base: u32,
    pub at: u32,
    pub quest: u32,
    pub at_alias: i32,
}

/// (r1158, SK_WALK_ARRIVES) how far a walk's body may be behind its clock on the way, and how near its end it has arrived (units)
pub const WALK_LAG: f32 = 512.0;
pub const WALK_THERE: f32 = 64.0;
/// (r1158) a walk that has waited for its body as long as it should last and this many seconds more ends by its clock, and says so
pub const WALK_ALARM_SECS: f32 = 10.0;

/// (r1190) A walker's body and the story's place for him, (space, position) each (`Model::walk_bodies`).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct WalkBody {
    pub body: (u32, [f32; 3]),
    pub story: Option<(u32, [f32; 3])>,
}

pub type Native = Rc<dyn Fn(&mut Model, &mut Vm, &mut NativeCall) -> NativeResult>;
/// (mq-run round 250) A walking route over the navmesh: (world, interior cell (0 in a worldspace), from, to) -> its points, start
/// to end; None when either end has no navmesh under it or they are not connected (`Model::nav_path`).
pub type NavPath = Rc<dyn Fn(u32, u32, [f32; 3], [f32; 3]) -> Option<Vec<[f32; 3]>>>;

/// An engine-side effect a script asked for, as the native call it was (PLAN M1): the server sends it to
/// the game that should carry it out, which calls the same native itself. `events` keeps the text form.
#[derive(Clone, Debug)]
pub struct Command {
    pub native: String, // "Class.Method" as the script resolved it
    pub target: u32,    // the object it's called on (0: a global native)
    pub alias: i32,     // on a quest alias: its id (the target is the quest); -1 otherwise
    pub args: Vec<Value>,
    /// (r494) the VM thread it came from (`Root`); empty for the server's own command
    pub root: Root,
}

/// (r494) The VM thread a command came from: the attached script (lower case) and object of the function its thread was started with
/// (vm.rs `native_root`). A fragment that waits (Utility.Wait) and resumes keeps its thread, so its root. Empty: the server's own
/// command, made outside any script thread.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Root {
    pub script: String,
    pub form: u32,
}

/// What kind of script a thread's root is: a quest stage fragment (QF_), a scene fragment (SF_), a package fragment (PF_), any
/// other script's function or event, or none (the server's own command).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RootKind {
    Stage,
    Scene,
    Package,
    Script,
    Server,
}

impl Root {
    pub fn kind(&self) -> RootKind {
        if self.script.is_empty() {
            return RootKind::Server;
        }
        let s = self.script.to_ascii_lowercase();
        // (the DLCs' fragments carry their plugin's prefix: DLC1_SF_..., DLC2_QF_...)
        let s = match s.split_once('_') {
            Some((p, rest)) if p.starts_with("dlc") && p.len() <= 5 => rest.to_string(),
            _ => s,
        };
        if s.starts_with("qf_") {
            RootKind::Stage
        } else if s.starts_with("sf_") {
            RootKind::Scene
        } else if s.starts_with("pf_") {
            RootKind::Package
        } else {
            RootKind::Script
        }
    }
}

/// The player's state the condition functions read that only its game knows (pstate's optional keys: simhost.rs
/// `player_state`). None: not reported, so a function reading it is refused.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct PlayerFacts {
    /// `ar=`: ActorProcess::IsArrested
    pub arrested: Option<bool>,
    /// `ws=`: the weapon state (+0xC4 bits 5-7)
    pub weapon_state: Option<u8>,
    /// `ek=`: the keywords of the player's active magic effects' base effects (MagicTarget::HasMagicEffectWithKeyword)
    pub effect_keywords: Option<Vec<u32>>,
    /// `wk=`: the keywords of the player's worn items' base objects (ExtraContainerChanges::WornHasKeyword)
    pub worn_keywords: Option<Vec<u32>>,
    /// `di=`: an active effect of a disease spell, not dispelled (GetDisease)
    pub disease: Option<bool>,
    /// `sk=`: per casting source (left, right, voice, instant) the keywords `MagicItem::HasKeyword` finds on the player's selected
    /// spell there (its own and its effects' base effects'; none selected: none) (SpellHasKeyword)
    pub spell_keywords: Option<[Vec<u32>; 4]>,
    /// `gd=`: Actor::GetGoldAmount (GetGold, CanPayCrimeGold)
    pub gold: Option<i32>,
    /// `cg=`: the bounties, faction -> (total, violent, non-violent) (PlayerCharacter GetCrimeGoldValue / GetViolentCrimeGoldValue /
    /// GetNonViolentCrimeGoldValue); a faction not listed has none
    pub crime_gold: Option<BTreeMap<u32, [u32; 3]>>,
    /// `me=`: the base effects of every active effect (MagicTarget::HasMagicEffect)
    pub effects: Option<Vec<u32>>,
    /// `hw=<w><s>`: a weapon in either hand's equipped entry, a spell selected in the left or right source (IsWeaponOut)
    pub hands: Option<(bool, bool)>,
    /// `dj=`: PlayerCharacter +0xD18, the days in jail (GetDaysInJail)
    pub days_in_jail: Option<u32>,
    /// `lc=`: the player's current location (TESObjectREFR::GetCurrentLocation), 0 none
    pub location: Option<u32>,
    /// the perks the player has (Actor::HasPerk over every perk: the game's `pfighter` perks=)
    pub perks: Option<Vec<u32>>,
    /// pstate's race and sex (the base's TESNPC +0x158 race, GetGender): GetPCIsRace, GetPCIsSex, GetIsRace / GetIsSex on the player
    pub body: Option<(u32, bool)>,
    /// `mk=`: the map markers the player's game shows, reference -> MapMarkerData flags (+0x10: bit 0 visible, bit 1 can travel to);
    /// a marker not listed has neither (GetMapMarkerVisible)
    pub map_markers: Option<BTreeMap<u32, u8>>,
    /// `wx=`: the player's sky: current weather and its DATA flags, last weather and its flags, the current weather's share
    /// (GetIsCurrentWeather, IsPleasant)
    pub sky: Option<sk_sim::ai::conditions::SkyState>,
    /// (mq-run round 217) pstate's level (`Actor::GetLevel`, the 5th word): the asker's own level, which GetIntimidateSuccess,
    /// GetBribeSuccess and GetBribeAmount read as the player's (`player_level`); None: not reported (the env's `player_level`)
    pub level: Option<u16>,
    /// (round 217) pstate's `s=`: the 18 skills' current values (`ActorValueOwner::GetActorValue` 6..=23, OneHanded .. Enchanting) the
    /// asker's game reported: GetActorValue on the player (a persuade's Speechcraft >= SpeechEasy) and the bribe/intimidate speech gap
    pub skills: Option<[f32; 18]>,
    /// (mq-run round 415) what the player wears and holds: the game's `pfighter` armor= (every worn ARMO), right=, left= and ammo=
    /// (simhost.rs `player_facts`): GetEquipped on the player (`is_worn`). None: no loadout reported (nothing is known worn)
    pub worn: Option<Vec<u32>>,
}

/// (mq-run round 217) SK_ASKER_STATS=0: the dialogue's player level and skills are the env's shared ones (level 1, the model's
/// `player_skills`), as before; default on: the asking game's own pstate level and skills.
pub fn asker_stats_on() -> bool {
    std::env::var("SK_ASKER_STATS").map_or(true, |v| v != "0")
}

/// (mq-run round 248) An object in an actor's hand, as `TESForm::GetEquippedItemTypeId` 0x140196C20 reads it: its form type (0 nothing),
/// a weapon's animation type (WEAP DNAM, TESObjectWEAP +0x19D), whether it is a magic item (a spell, scroll ...).
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct HandItem {
    pub form_type: u8,
    pub weapon_anim: u8,
    pub magic: bool,
}

#[derive(Clone)]
pub struct Model {
    /// (r621) the actors a player has talked to (GetTalkedToPC): the campaign's dialogue state's set (sk-sim `dialogue::State::talked`,
    /// set when the server grants a conversation), copied in by the server around each conversation flush; the leg replays mark a
    /// line's speaker (`Story::mark_talked`)
    pub talked: BTreeSet<u32>,
    /// the fragment-property stand-ins already logged (round 161: one line per scene/package, script and property)
    pub frag_stand_ins: BTreeSet<(u32, String, String)>,
    /// NPC reference -> the interrupt flags (PKDT) of the package it runs now (None: it runs none), as far as the server
    /// knows (the NPCs it drives, and those a game reported with a talk): GetAllowWorldInteractions reads it
    pub running_packages: BTreeMap<u32, Option<sk_sim::ai::conditions::RunningPackage>>,
    /// actors a script has bribed or intimidated (Actor.SetBribed / SetIntimidated(true)): their state's expiry is not decompiled
    pub persuaded: BTreeSet<u32>,
    /// faction reactions a script changed (Faction.SetEnemy / SetAlly): (faction, other faction) -> 0 neutral, 1 enemy, 2 ally, 3 friend.
    /// Read before the plugin's FACT XNAM (fights.rs: MQ104's SetEnemy(MQ104DragonFaction, PlayerFaction) turns Mirmulnir on the players)
    pub faction_reactions: BTreeMap<(u32, u32), i32>,
    /// reference -> the cell it is in now, where the server knows it moved from where it was placed (GetInCell, GetInWorldspace,
    /// IsInInterior and GetInCurrentLoc read it before the placed cell); the dialogue lab sets it from a line's place conditions
    pub ref_cell: BTreeMap<u32, u32>,
    /// the server's scenes (scenes.rs): those playing now (IsScenePlaying), and each scene's actions' done bits by INAM as the
    /// scene player left them (IsSceneActionComplete); a scene never played here has none (false)
    pub scenes_playing: BTreeSet<u32>,
    /// (r1121, 12-29) scenes the server holds still, each in one phase (scene, phase): the player does not step it there (scenes.rs
    /// `update_with`). Not part of any record: the server says it anew each story step (newgame.rs `RideWait`). Empty: nothing held.
    pub scenes_held: BTreeSet<(u32, i32)>,
    /// reference -> where the server moved it (a scene's Travel completed away from the sim: `arrive`); GetDistance reads it
    /// before the placed position, as GetInCell reads `ref_cell`
    pub ref_pos: BTreeMap<u32, [f32; 3]>,
    /// actors the server has in combat (host.rs `combat_state_changed`: a party blow on a foe); IsInCombat reads it
    pub combat: BTreeSet<u32>,
    /// (r851) the party's sky (the server's weather: current and last weather, the share) and whether rain and snow fall; None: not handed
    pub sky: Option<(sk_sim::ai::conditions::SkyState, bool, bool)>,
    /// (r851) each player's reported state, for the conditions asked outside a conversation (`story_condition`)
    pub cond_players: BTreeMap<u16, PlayerFacts>,
    /// (r851) the base the server rolled for each placed leveled actor (leveledpick.rs, once per campaign): its AI data and factions
    pub picked: BTreeMap<u32, u32>,
    /// (r862) each leveled character list's members (loadout.txt `char_lists`, set by the server at the story's load): GetInFaction on
    /// an actor no pick decided (a story-created one) whose factions come from such a list is every member's answer when they all agree
    pub leveled_members: BTreeMap<u32, Vec<u32>>,
    /// (r851) the NPCs in a conversation with a player now (the server's conversations)
    pub talking_now: BTreeSet<u32>,
    /// (r851) an NPC's Health and its maximum where the server's combat holds its pool
    pub healths: BTreeMap<u32, (f32, f32)>,
    /// (mq-run round 247) destructible references' stages as the server's ledger took them (host.rs `destruction_changed`);
    /// GetCurrentDestructionStage reads it (0: whole)
    pub destruction: BTreeMap<u32, i32>,
    /// (mq-run round 98) the story's dragons the server flies (a scene's FlightGrab, flyers.rs `Aloft`): each one's flight as the
    /// server has it. `Actor.GetFlyingState` reads it (an actor not here: 0, as the unbound native answered before); `SetAllowFlying`
    /// and `StopCombat` / `StopCombatAlarm` write it.
    pub flying: BTreeMap<u32, Flight>,
    /// (r936, SK_STORY_FIGHT_FLIGHT) the flight state of each dragon the server's fight has (fights.rs `dragon_flights`), told each pass: the
    /// story's GetFlyingState and GetIsFlying read it before `flying`. MQ104 70 is MQ104DragonCrashScript's OnTriggerEnter, only for
    /// Mirmulnir with GetFlyingState 0: without this he read 0 in the air, and a hover through the box set it (leg 04, r936).
    pub fight_flights: BTreeMap<u32, i32>,
    /// the players (their space -- an interior cell, or a worldspace -- and position), told by the server each tick: the story's
    /// player is the party, so a scene's condition on where the player is (GetInCell, GetDistance) holds for whichever of them is
    /// there (the nearest one for a distance)
    pub party: Vec<(u32, [f32; 3])>,
    /// (r669) conditions on where the player is read every member, and the scenes' party wait (`party_place_on`, SK_COND_PARTY_PLACE)
    pub party_place: bool,
    /// (r669) a scene phase's patience for the party, seconds (`scene_party_wait_s`, SK_SCENE_PARTY_WAIT_S; 0: no wait)
    pub party_wait_s: f64,
    /// (r669) the party members' ids in `party`'s order (main.rs: the players' ids); shorter than `party`: 1, 2, 3 ... for the rest
    pub party_ids: Vec<u32>,
    /// (r669, scenes.rs `party_wait`) the scene phases held for the party: (scene, phase) -> the wait. A phase whose end conditions
    /// hold for some member but not for every one waits `scene_party_wait_s` for the others
    pub party_waits: BTreeMap<(u32, i32), PartyWait>,
    /// (r669) the waits that ended since the server last took them (`Story::take_party_wait_notices`): (scene, phase, the wait, why)
    pub party_waits_ended: Vec<(u32, i32, PartyWait, &'static str)>,
    /// (r761) a scene's party wait does not await a member past a one-way drop (`scene_wait_reach_on`, SK_SCENE_WAIT_REACH)
    pub party_wait_reach: bool,
    /// (bench act1-sims) a member within the told reach of a scene wait's place is there (`scene_wait_at_place_on`, SK_SCENE_WAIT_AT_PLACE)
    pub party_wait_at_place: bool,
    /// (r811) a scene that stops ends its party waits, each end queued in `party_waits_ended` (`scene_wait_stop_end_on`,
    /// SK_SCENE_WAIT_STOP_END)
    pub scene_wait_stop_end: bool,
    /// (r1122) a scene a script stops ends its running packages (`scene_stop_ends_packages_on`, SK_SCENE_STOP_ENDS_PACKAGES)
    pub scene_stop_ends_packages: bool,
    /// (r1123) `travel_ends_in_radius_on`, SK_TRAVEL_ENDS_IN_RADIUS
    pub travel_ends_in_radius: bool,
    /// (r1123) (actor, destination) -> where that walk ends, when it is not the destination's own place
    pub walk_ends: BTreeMap<(u32, u32), WalkEnd>,
    /// (r761) the server's walking reach over the navmesh (`NavReach`; None: no navmesh loaded, nobody is judged past a drop)
    pub nav_reach: Option<NavReach>,
    /// actors `set_server_bodies` has placed (the first time may set the space: see there)
    pub bodies_seen: BTreeSet<u32>,
    /// (mq-run round 93) a script's MoveTo of a reference also places it here (natives.rs); SK_STORY_MOVETO_PLACE=0 starts it off
    pub moveto_places: bool,
    /// (r1122, 12-29, `SK_MOVE_IF_UNLOADED`, default on; 0: never moves, as before) ObjectReference.MoveToIfUnloaded asks Is3DLoaded, which
    /// the server answers true for every reference. Asked by that function alone, it is the party's answer (`npc_loaded_3d`): loaded when
    /// ANY player's game has the reference's cell attached, so nobody sees it go. Not known (no party, no place for it): true, no move.
    /// Whole leg 06 on g9 (batch-1229-1213/5da5209e): MQ106 65's fragment never brought Delphine from the empty inn to Kynesgrove. The only
    /// other script in the game that calls it is MQ104 50's (Irileth and four soldiers to the watchtower).
    pub move_if_unloaded: bool,
    /// (r1190, 12-31) `SK_UNLOADED_BY_BODY`, default on; 0: off, as before: that question, asked of one the server walks, is about where its body is
    /// (`walk_bodies`): until a walk ends the story has a walker where it began. Origin: leg 04 on candidate 4 (batch-1231-0359): MQ104 50 moved
    /// four guards beside the party, near the end of their road from Whiterun, 5,500 units back to 000A1928.
    pub unloaded_by_body: bool,
    /// (r1190) where the body of each one on a server walk was at the last pass of the bodies (storyactors), and where the story had him then:
    /// placed anywhere since (his walk's end, a MoveTo), the story's place is the later word
    pub walk_bodies: BTreeMap<u32, WalkBody>,
    /// (r768, per instance) the story's trigger volumes test a body the server moves only in a cell a player's game has loaded
    /// (`trig_tests_body`). Default from SK_TRIG_LOADED_ONLY (`trig_loaded_only_on`, `0` off), read once at construction.
    pub trig_loaded_only: bool,
    /// (mq-run round 98) the server flies a story dragon's scene flight grab and answers GetFlyingState from its flight (`flying`).
    /// SK_STORY_FLIGHT=0: off (the scene's `hold` stand-in, GetFlyingState 0, as before).
    pub flight_on: bool,
    /// (mq-run round 302, per instance since round 308) `Actor.StartCombat` resumes the ground fight of a story dragon the server flies
    /// (natives.rs). Default from SK_STORY_FIGHT_RESUME (`0` off), read once at construction.
    pub fight_resume_on: bool,
    /// (mq-run round 298, per instance since round 308) `Story::restore` keeps the re-read fragments' scene starts and update
    /// registrations. Default from SK_RESTORE_FRAGMENT_RUNTIME (`0` off), read once at construction.
    pub fragment_runtime_on: bool,
    /// (r471) `restore_fragment_state` also re-reads a fragment that calls `StartCombat` and returns the fights it started on the player
    /// (`FragmentReread::combats`): a restore rebuilds the server's story fights. SK_RESTORE_STORY_FOES=0: off (as before r471).
    pub reread_combats: bool,
    /// (r613) `restore_fragment_state` keeps what the done stages' fragments set of the actors' standing toward others: faction
    /// reactions (Faction.SetEnemy / SetAlly / SetReaction), an actor's factions (AddToFaction, RemoveFromFaction, SetFactionRank, ...),
    /// its relationship ranks and its Aggression (SetAV / ForceAV): the inputs of the engine's on-sight rule (fights.rs `Live`). A
    /// fragment that does nothing else is re-read for them alone. Before r613 a restore (or a replay seeded) past MQ101 210 lost 210's
    /// SetEnemy (Hadvar's path), so the storeroom Stormcloaks were no foes (out/reports/r609). SK_RESTORE_RELATIONS=0: off.
    pub reread_relations: bool,
    /// (mq-run round 128) a scene's Activate package on an actor away from the sim walks it to its target and activates it there
    /// (scenes.rs `ScenePackages::activate`): MQ303 40 is the gatekeeper's pull of the trap's lever. SK_SCENE_ACTIVATE=0: off (the action
    /// ends at once, as one with no package that applies, and the stage waits for a player's pull).
    pub scene_activate: bool,
    /// (mq-run round 237) a scene's Activate package whose target is one of its quest's aliases (`tgt=4,<alias>`) activates that
    /// alias's fill, as one on a placed reference does (MQ101HadvarOpenGate 000BAC0D: Hadvar pulls alias 56, the keep's gate chain
    /// 00090A06). SK_SCENE_ACTIVATE_ALIAS=0: off (the package is held `hold`'s time and activates nothing, as before).
    pub scene_activate_alias: bool,
    /// (mq-run round 237) the server's activation of a reference (a scene's Activate package) activates its activate children first,
    /// as the engine's `TESObjectREFR::ActivateRef` does (docs/re/INTERACTION.md 3.1, `ActivateRefChildren` 0x1402BA430): each child
    /// is activated by the parent, its own children before it, and a two-state activator child flips (host.rs `activate_ref`).
    /// SK_ACTIVATE_CHILDREN=0: off (the target's own OnActivate only, as before).
    pub activate_children: bool,
    /// (r985, 12-23, `SK_SETUP_SHUT_SILENT`; default on, 0: off) a cell's set-up sends no game the shut animation of an object still in its
    /// placed shut state (`set_up_changes_nothing`).
    pub setup_shut_silent: bool,
    /// (r981, 12-23, `SK_USE_LEVERS`, the switch of ownuse.rs `levers_on`; default on, 0: off) `server_activates` knows a furniture lever.
    pub furniture_levers: bool,
    /// (r1021, 12-25, `SK_CREATED_ACTIVATE`; default on, 0: off) a script's Activate BY a character the quests create (no game has a form of
    /// it, so no game can be told): the server runs it whatever the target is (natives.rs), and `made_presses` keeps who pressed what.
    pub created_activate: bool,
    /// (r1021) (the created character, what it activated), since the last take: main.rs shows its motion
    pub made_presses: Vec<(u32, u32)>,
    /// (r1021, 12-25, `SK_SCRIPT_SETOPEN`; default on, 0: off) a two-state activator another object's script opens or shuts by its own
    /// `SetOpen` is the server's `act2` fact, as one a script activates (`script_sets_two_state`).
    pub script_setopen: bool,
    /// (r975, server-rs ownevents.rs) the references whose handlers no game runs: an explosion or hazard their scripts place (PlaceAtMe) is
    /// told to every game as that command; from any other script it stays the server's note alone (each game's own copy places it)
    pub place_told: std::collections::BTreeSet<u32>,
    /// (round 237) the two-state activators the server's activations flipped since the last `take`: (reference, open, the parent
    /// whose activation did it). The server makes each an `act2` fact (main.rs `story_outcome`).
    pub act2_flips: Vec<(u32, bool, u32)>,
    /// (round 324, `act2_vm_owns_on`) the switch, a field so a test can turn it
    pub act2_vm_owns: bool,
    /// (round 366, `act2_script_var_on`) the switch for `ledger_vars`, a field so a test can turn it
    pub act2_script_var: bool,
    /// (mq-run round 383) the (form, variable) pairs dialogue.txt's GetVMScriptVariable (630) conditions name, lower-case, the
    /// two-state activators' `::isopen_var` left out (the server's act2 fact: `ledger_vars`). The dialogue rules read `quest_vars`,
    /// which followed the VM for a quest's scripts only (story.rs `collect_parts`) and for a scene's conditions (scenes.rs): a
    /// reference's variable only a line reads stayed unset and read 0. story.rs `talk_parts` copies these from the VM before a
    /// conversation is decided. Empty: nothing copied (`dlg_ref_vars_on` off, or no dialogue export).
    pub dialogue_ref_vars: Vec<(u32, String)>,
    /// (round 324) a two-state activator a script's Activate set moving: (to open, when). `open_state` reads 2 / 4 from it for the
    /// reference's animation time (`door_secs`, else DOOR_MOVE_S: the doors' time reused, the activators' own lengths are not in
    /// the model), then 1 / 3 from its isOpen.
    pub act2_moving: BTreeMap<u32, (bool, f64)>,
    /// (round 324) the two-state activators a script's Activate has flipped: VM-driven (the host program takes their state from
    /// the scripts here, never from a game's report with no player's use behind it: world.rs `set_by_vm`, statepipe.rs `set_vm_owned`)
    pub act2_vm_driven: BTreeSet<u32>,
    /// (round 237) two-state activators with `doOnce` the server has activated once (default2StateActivator's state "done")
    pub two_state_once: BTreeSet<u32>,
    /// (r612) `ObjectReference.BlockActivation` as the scripts set it on the server: the references whose activation is blocked.
    /// The engine's `ActivateRef` (docs/re/INTERACTION.md 3 and 3.1; traps.md rule 1, seen in game batch-1119-0044) still sends
    /// `OnActivate` to a blocked reference's scripts but does not perform its default activation: no activate-children walk, no base
    /// `Activate`. host.rs `activate_ref` honours it (DA04ButtonScript's "Closed" buttons move no armillary; NorPullBar01SCRIPT
    /// levers and Ustengrav's sprint levers, blocked by dunUstengravQST 50, trip no gate). Switch `block_activation`.
    pub activation_blocked: BTreeSet<u32>,
    /// (r612) SK_BLOCK_ACTIVATION=0: off (BlockActivation a command for the games only; the server walks a blocked reference's
    /// children, as before)
    pub block_activation: bool,
    /// (r612) a script's `Activate` on an activator (ACTI base) with scripts of its own and no activate children runs on the server:
    /// `activate_ref` (its OnActivate on the server's VM), no game's command; the engine's Activate is ActivateRef on the target and an
    /// activator's base `Activate` does nothing but the script event (INTERACTION.md 3.1). Before, only an activator with children
    /// (round 508b) or a two-state activator (round 324) was the server's, and Alftand's stair 000A9FD4 (BlackreachDoorScript) and
    /// MQ105's outro dust (FXdustDropOnActivateSCRIPT) ran their OnActivate in each game. Traps (a script extending TrapBase or
    /// TrapTriggerBase) stay the games' command: their springing is the trap pipeline's (docs/design/traps.md).
    /// SK_SCRIPT_ACTIVATE_RUNS=0: off.
    pub script_activate_runs: bool,
    /// (mq-run round 146) a scene's SitTarget away from the sim that ends by the server's walk clock with no owner's seat report (the
    /// scene's actor is the server's, round 113, or nobody owns it) puts the seat's anim object down there (host.rs `seated`), as round
    /// 102 does for an owner that never seats it: leg 9's MQ203EsbernToTable on the server's Esbern never sent AnimObjectUnequip, so
    /// MQ203 48 never came. SK_AWAY_SEAT_ANIM=0: off (round 113's behaviour: arrived, nothing put down).
    pub away_seat_anim: bool,
    /// (r1028) actor -> the furniture it is in whose scripts have heard it sit down (host.rs `seat_arrives`): one OnActivate an arrival
    pub seat_heard: BTreeMap<u32, u32>,
    /// (r1028) what the scenes' walks seated, for the server's log (story.rs `take_seat_log`)
    pub seat_log: Vec<String>,
    /// (r1028, 12-25) `SK_FURN_HEARS_SEATS` (default on; 0: off, only a seat the forced-greet pass newly holds is told, at the hold's
    /// start): every seating the server does runs the furniture's OnActivate once, when the actor arrives.
    pub furn_hears_seats: bool,
    /// (r1028, 12-25) `SK_SCENE_WALK_ON` (default on; 0: off): a scene's walk that replaces a walk still under way starts where that one
    /// has the actor now, not where that one began.
    pub scene_walk_on: bool,
    /// (mq-run round 146) a scene's Escort package (template Escort 00023B73: Destination, Distance to Wait for Follower(s)) on an
    /// actor away from the sim walks it to its destination as a Travel does, its clock stopped while no player is within the wait
    /// distance of where the walk has it: MQ101's dunCGRalofToTowerMarker01a 000B2384 takes Ralof up Helgen's tower ahead of the party.
    /// Before, `hold`'s 6 s stand-in left him at the stair's foot and the party stood beside him (leg 0, MQ101 160). SK_SCENE_ESCORT=0: off.
    pub scene_escort: bool,
    /// (r1181, 12-30, `SK_DEAD_STAY`, default on; 0: off, as before) the dead do no work: a character the story has dead gets no walk, package,
    /// Hello or greet, and one that dies on a walk stays where it fell. A resurrection ends it (`RefState::dead` is read each time).
    pub dead_stay: bool,
    /// (r1181) the dead whose place the death itself gave (`fell_at`): a walk they were on moves them no more.
    pub fell: BTreeSet<u32>,
    /// (r1125) `SK_SCENE_REPEAT_RUNS`, default on; 0: a scene's repeating package away from the sim ends after `hold`'s 6 s, as before
    pub scene_repeat_runs: bool,
    /// (mq-run round 248) the scene escort's wait is the engine's (docs/re/AI.md 17.7, `scenes.rs` `escort_near`): a player behind the
    /// escorter and beyond its wait distance (+50 while it walks) holds it; one ahead or near lets it walk. SK_ESCORT_ENGINE_WAIT=0:
    /// round 146's stand-in (it walks while any player is within the wait distance).
    pub escort_engine_wait: bool,
    /// (mq-run round 250) a scene escort walks the navmesh path (`nav_walk`, the story's navmesh: `nav_path`), and its wait test's
    /// "behind on the path" uses path lengths (docs/re/AI.md 17.7: the engine asks Pathing for both actors' paths to the
    /// destination). No path found (no navmesh under a leg): the straight line, said once per walk. SK_ESCORT_NAVMESH=0: off (the
    /// straight line from start to destination, rounds 146/248).
    pub escort_navmesh: bool,
    /// (r627) `ref_place` of a created reference (an alias's Create Reference, a PlaceAtMe) that the export does not place: where it
    /// stands as `created_place` has it (where a script or scene moved it, else where it was made: its create-at reference). Before
    /// r627 `ref_place` knew only placed references, so a scene's walk of a created actor had no start (scenes.rs: `ref_place(actor)`
    /// None -> the Travel action ended at once with the actor left at its create-at marker): MQ201EscapeScene's EnterRoom travels of
    /// the escape guards FD0000E0 / FD0000E1 (aliases 93 / 94, made at alias 77's 0003A1D2 in the barracks 0007DCFC) ended at once
    /// and they never came down to the dungeon 000362D8, so no player shared their space and no server fight could see them
    /// (out/reports/r627). The Story's own `ref_place` read it already (round 132). SK_CREATED_PLACE=0: off (the old gap).
    pub created_place: bool,
    /// (mq-run round 250) The server's path service over the navmesh: (world, interior cell, from, to) -> the walking route's
    /// points, from to to (the story's `Navmeshes::route`, the one its puppets walk). None: no navmesh loaded.
    pub nav_path: Option<NavPath>,
    /// (r1158) the same for a scene's walk: `nav_path`'s route, or the one its actor's body takes where that has none (Story::load)
    pub walk_way: Option<NavPath>,
    /// (r1158, 12-30) `SK_WALK_ARRIVES`, default on; 0: off, as before: a walk ends when its actor's body has arrived, not at a time: a scene's
    /// walk stands still while the body is behind (`walk_waits`). The engine's Travel ends when its actor has arrived
    /// and at no other time (docs/re/AI.md 7.1: `succeed` only with its path done inside the Location). With no body to wait for (nobody near
    /// enough to see it, no route, seated) the clock ends it, a scene's Travel (and each leg of its Patrol) by the length of the way the body
    /// would walk (`travel_way`), not the line: a low-process actor goes on along its path by elapsed time (AI.md 22.1). Origin: leg 04 on g12n and g12p (batch-1230-1131, -1349):
    /// the guards' road to the watchtower is 12,630 units and its line 8,985, so the scene ended the walk with them 5,458 short and every game
    /// had them put there in one step. No way known: the line, as before (the engine would ask for a path again and again).
    pub walk_arrives: bool,
    /// (r1158, 12-30) `SK_ALIAS_WALK_ARRIVES`, default on; 0: off, as before: the same for an alias's walk (simhost `alias_walk_waits`), whose
    /// clock ran ahead of its body too (leg 01, batch-1230-1400: Hadvar 0002BFA2 near Riverwood put on 2,051 to 2,071 units).
    pub alias_walk_arrives: bool,
    /// (r1158) each walker with a body a game may show, on a route: how far it is behind where its walk's clock has it (storyactors, each pass)
    pub walk_lag: std::collections::BTreeMap<u32, f32>,
    /// (r1158) what the walks' clocks did, for the server's log (story.rs `hear_walks`)
    pub walk_log: Vec<String>,
    /// (r1158) the party's trip has moved the walks on since the bodies' last turn: a body put on then is put on by the trip, not by a lag
    pub walk_trip: bool,
    /// (r1158, 12-30) `SK_SCENE_CUT_ON_WAY`, default on; 0: off, as before: a scene's walk cut short leaves its actor on the way its body walked
    /// (`cut_on_way`), not on the straight line between the walk's ends. The engine re-evaluates the actor's package where it stands
    /// (docs/re/AI.md 4.4, 16). Origin: leg 04 on g12n (batch-1230-1131): a script stopped scene 000A3F58 with two guards on the road, the story
    /// had them 2,038 and 1,784 units off it, one in the air, and every game had them put there.
    pub scene_cut_on_way: bool,
    /// (mq-run round 196) a scene's package conditions run in the scene's quest (a run-on-alias subject is the quest's alias: MQ302's
    /// council ForceGreets read GetInFaction on the Player alias 43), decided on the story's model; a ForceGreet package action runs
    /// until its actor's greeting line ends (`line_ends`). SK_SCENE_QUEST_CONDS=0: off (conditions with no quest, the action ends at once).
    pub scene_quest_conds: bool,
    /// (mq-run round 203) an actor's alias package stack is ranked by quest: the quests whose playing scene casts the actor first (the
    /// scene binds its actors at its start and holds them between their actions), then the other running quests by quest
    /// priority, highest first (the engine's order: the alias-instance array is kept sorted by TESQuest +0xDE at insertion, docs/re/AI.md
    /// 4.1, r674's decompile; r716 made it the only order) (story.rs `alias_actors` / `alias_packages`). MQ302's council: Tullius (MQ302 alias 6)
    /// keeps MQ302's packages over CW's CWMapTableSandboxSolitude 000D5164. SK_ALIAS_QUEST_RANK=0: off (no scene's quests first; the rest by priority still).
    pub alias_quest_rank: bool,
    /// (mq-run round 196) speaker -> how many of its lines have ended (`run_topic_info` with `end`): a ForceGreet scene action is done
    /// when its actor's count moves on (its greeting conversation's line ended)
    pub line_ends: BTreeMap<u32, u64>,
    /// (mq-run round 203) actor -> how many of the server's conversations with it have ended (`conversation_ended`: talk.rs's `end`,
    /// the replay's conversation end): a ForceGreet scene action also ends on its actor's conversation ending (`talk_ends`), so a line
    /// report naming speaker 0 does not leave it running for good
    pub conv_ends: BTreeMap<u32, u64>,
    /// (mq-run round 294) a ForceGreet scene action is done only when a conversation with its actor ends with a player's line
    /// picked in it (`conv_ends`; `conversation_ended`), not on the actor's own greeting line (`line_ends`) nor on a conversation
    /// that ended with nothing picked (main.rs: that one greets again, forcegreet.rs `greet_again`). The engine's ForceGreet
    /// procedure (0x1404116D0) completes on its dialogue's end whatever was said; the co-op difference is that a game's menu can
    /// close on that game's own judgement (round 293), so the server does not count it (docs/re/AI.md 4.6).
    /// SK_GREET_SILENT_END=0: off (any line or conversation end, `talk_ends`, as rounds 196/203).
    pub greet_silent_end: bool,
    /// (mq-run round 95) each party member's furniture (player id -> the furniture reference), the server's record of its seat
    /// (server-rs story.rs `player_sits`: one player per furniture). The story's player is the party, so IsCurrentFurnitureRef on
    /// the player holds when any member sits in it (MQ302 60: a member in the council's PlayerChair)
    pub player_seats: BTreeMap<u32, u32>,
    /// SK_STORY_PLAYER_SEATS=0 starts it off: the player's furniture is not known (IsCurrentFurnitureRef refused, as before)
    pub player_seats_on: bool,
    /// (mq-run round 113) the cast of a server-played scene is a puppet on every screen (the server crate's storyactors.rs `scenes`).
    /// SK_SCENE_ACTORS=0 (server `--no-scene-actors`) off: the cast is not taken. Either way a scene's away action ends by the server's
    /// walk clock with its MoveTo: no game's report holds one (r928: the owner paths are gone).
    pub scene_actors: bool,
    /// the load doors (load_doors.txt, tools/re/load_doors.py): (the space the door stands in, where, the space it puts you in,
    /// where) -- a scene's walk across them (`walk_length`)
    pub doors: Rc<Vec<(u32, [f32; 3], u32, [f32; 3])>>,
    /// (round 522) the placed doors the cell data lists (the catalogue's `*-doors.json`): door reference -> its REFR record flags, the
    /// placed state GetOpenState (157) answers from when neither the ledger nor a script of the server's has moved the door
    /// (`placed_door_open`)
    pub placed_doors: BTreeMap<u32, u32>,
    /// (r883) the placed doors' lock as the cell data lists it (`"locked"` of each `*-doors.json` entry): the server's lock of a door no
    /// fact has moved (server-rs savetruth.rs SK_KINDS_DIGEST)
    pub placed_locked: BTreeMap<u32, bool>,
    /// each load door's own reference: (the door, the space it stands in, where), both sides of each LD line (mq-run round 110: a respawn
    /// beside a mate in another space is a MoveTo to the nearest door there, offset to the spot: a load door is always persistent)
    pub door_refs: Rc<Vec<(u32, u32, [f32; 3])>>,
    /// the doors' open state as the server's ledger has it (true open), for GetOpenState (157): the state pipeline's `door` facts,
    /// a player's open or close and the server's NPCs' (main.rs). A door not in it is not known (the condition is refused). mq-run
    /// round 55: MQ106IntroScene 00032927 phase 6 waits for the inn room's door 000E3A79 shut; the function was not ported at all
    pub doors_open: BTreeMap<u32, bool>,
    /// (round 159, `door_motion_on`) a door a script's SetOpen set moving on the server: (to open, when it began). GetOpenState reads
    /// 2 / 4 for the animation's length (`door_secs`, else `DOOR_MOVE_S`), then 1 / 3. The ledger's door (`ledger_door`) takes over
    /// once the motion has ended.
    pub doors_moving: BTreeMap<u32, (bool, f64)>,
    /// a door's own animation length in seconds, where the server knows it (none read yet: the stand-in `DOOR_MOVE_S`)
    pub door_secs: BTreeMap<u32, f64>,
    pub scene_actions: BTreeMap<(u32, u32), bool>,
    pub world: WorldData,
    pub bindings: BTreeMap<u32, QuestBinding>,
    pub quests: BTreeMap<u32, QuestState>,
    pub refs: BTreeMap<u32, RefState>,
    pub globals: BTreeMap<u32, f32>,
    pub timers: Vec<Timer>,
    pub los_watches: Vec<LosWatch>,
    pub anim_watches: Vec<AnimWatch>,
    pub idle_ends: Vec<IdleEnd>,
    /// (mq-run round 152, `SK_ENABLE_LOADS`, default on; 0: None, off) references a server script enabled while a player of the party
    /// is near them: their 3D loads, so their own scripts hear `OnLoad` at the next host tick (host.rs `anim_tick`). The engine loads
    /// an enabled reference's 3D in an attached cell and sends OnLoad (the Creation Kit's "OnLoad: the object's 3D has loaded ...
    /// including when it is enabled"; the loader itself is not decompiled). MQ105 255: the outro's word wall FX 000C437C
    /// (FXGreybeardShoutScript, auto state "waiting") is enabled by a stage fragment; its OnLoad plays "Play" and its "End" enables the
    /// stage's trigger box 000C437E, which nothing else enables.
    pub enable_loads: Option<Vec<u32>>,
    /// (mq-run round 153, `SK_ENABLE_LOADS`) references a server script enabled while no player was near them: their 3D loads when
    /// a party member comes near (`party_near`), and host.rs `anim_tick` sends their OnLoad then, once. MQ105 250 is set by tick
    /// while the party is not yet in High Hrothgar (leg 05c), so the word wall FX loads when they arrive. A disable drops it.
    pub enable_far: Vec<u32>,
    /// (r1051) what the natives refused since the last outcome, in the engine's own words: script errors (story.rs `collect_parts`)
    pub native_errors: Vec<String>,
    /// (r1051) `enable_parent_refuses_on`, `enable_child_starts_on`
    pub enable_parent_refuses: bool,
    pub enable_child_starts: bool,
    /// (r1057) `record_child_follows_on`
    pub record_child_follows: bool,
    /// (mq-run round 157, `SK_PARTWAY_DOORS`, default on) a walk through load doors cut short leaves its actor along the route
    /// (`partway_to`, `walk_route`); off: where it started, as before
    pub partway_doors: bool,
    /// actor -> when a script's `Actor.SetAllowFlying(false)` grounded it (mq-run round 91: MQ206BattleScene 00044241 phase 34 waits
    /// for GetIsFlying == 0 on Ancient Alduin, alias 57, after 70's fragment grounds him); `LANDING_S` later GetIsFlying reads 0
    pub landing: BTreeMap<u32, f64>,
    /// actor -> when the server's fight struck it down and the story kept it (an essential or protected story actor at no health: the
    /// engine's bleedout; mq-run round 99, MQ206PresentDayScene 0004496D phase 11 waits for IsBleedingOut on Alduin). IsBleedingOut reads 1
    /// for it; anything else is still refused (the games' fights)
    pub bleeding: BTreeMap<u32, f64>,
    /// (mq-run round 147) The shout a script equipped on an NPC (Actor.EquipShout / UnequipShout run on the server, natives.rs): the
    /// story's GetEquippedShout and Actor.GetEquippedShout read it. MQ105 125's fragment equips Whirlwind Sprint on Wulfgar and
    /// MQ105BorriTeachScene phase 26 waits for it (MQ105 127); before, the condition was refused and the scene held for good.
    /// None: off (SK_STORY_EQUIPPED_SHOUT=0; refused as before).
    pub equipped_shouts: Option<BTreeMap<u32, u32>>,
    /// (mq-run round 248) What each actor holds in its hands, [left, right] (`ActorProcess::GetEquippedInLeftHand` / `...RightHand`,
    /// AIProcess +0xF0 / +0xF8): Actor.GetEquippedItemType and condition 597 read it (natives.rs `equipped_item_type`). (round 270)
    /// Filled from the games' equip reports with the hand (playerin.rs `Hand`, main.rs `hands`: the reporting member's hands are the
    /// player's while its OnObjectEquipped runs); an actor not listed holds nothing (0).
    pub hand_items: BTreeMap<u32, [HandItem; 2]>,
    pub events: Vec<String>, // timeline: "stage MS13 10", "cmd StartCombat ..." ...
    /// Stages no script may set itself (the server's story decisions: the party votes): a script's SetStage of one is not run,
    /// it is noted in `held_asked` for the caller to put to the party (Story::take_held_asks). The authoritative `set_stage` runs them.
    pub held_stages: BTreeSet<(u32, i32)>,
    pub held_asked: Vec<(u32, i32)>,
    pub commands: Vec<Command>, // the engine-side effects in `events`, as calls (taken by the server)
    /// (r494) while a native runs: its VM thread's root (vm.rs `native_root`), which `record` gives each command
    pub native_root: Root,
    /// When the last fade to black a script started (Game.FadeOutGame / VR's FadeOutGameRemain, fading out) is fully black, on
    /// the VM's clock; a fade in clears it. A player move waits for it (natives.rs `held_move`).
    pub fade_black_at: f64,
    /// Aliases nobody filled get a stand-in reference so scripts keep running (cold runs, coverage).
    pub placeholder_fills: bool,
    /// (mq-run round 186) An Optional (or No Fill Type) alias whose fill finds nothing is empty (None), as in the engine, not a stand-in
    /// (`QuestBinding::empty_when_unfilled`; needs the catalogue's `AL` lines). `SK_ALIAS_EMPTY_OPTIONAL=0` off: a stand-in as before.
    pub empty_optional_aliases: bool,
    pub empty_optional: u64, // how many asks found such an alias empty
    /// (mq-run round 124) faction -> the quest aliases whose reference is in it while the alias holds it (QUST ALFC "Alias
    /// Factions", server-rs/data/alias-factions.txt): DialogueWhiterun's Jarl alias (000270A4 2, Balgruuf) puts him in JobJarlFaction
    /// 00050920, which MQ301's Jarl alias (00044C56 2) asks before its line 00045D05 can be said. `SK_ALIAS_FACTIONS=0` off.
    pub alias_factions: BTreeMap<u32, Vec<(u32, i32)>>,
    /// (r1039) the same by quest: its (alias, faction)s. Written with `alias_factions` alone (`load_alias_factions`).
    alias_factions_by_quest: BTreeMap<u32, Vec<(i32, u32)>>,
    pub alias_factions_on: bool,
    /// (bench world-encounters, 12-23, `sm_created_actors_on`, SK_SM_CREATED_ACTORS) a quest the server's Story Manager starts gets its created actors at its
    /// start (`create_start_actors`). Read once at construction.
    pub sm_created_actors: bool,
    /// (r1025, `created_at_start_on`, SK_CREATED_AT_START) ... and so does a quest started any other way. Read once at construction.
    pub created_at_start: bool,
    /// (r1037, SK_CREATED_KEEPS_NUMBER) while a restore runs: the number the campaign's record has for the character of (quest, alias)
    /// (`keep_numbers`); empty otherwise, so a fill of the running game never takes one.
    pub(crate) kept_numbers: BTreeMap<(u32, i32), u32>,
    /// (r1025) the quest `start_with_event` is starting: its created actors are that function's to make (SK_SM_CREATED_ACTORS), not `start`'s.
    sm_starting: Option<u32>,
    /// (r989, `sm_match_fills_on`, SK_SM_MATCH_FILLS) and its find-matching aliases filled (`fill_start_matches`). Read once at construction.
    pub sm_match_fills: bool,
    /// (r989) set while `fill_start_matches` runs: `editor_location` places a persistent exterior reference by its grid cell. Only there:
    /// every other reader keeps its answer (a wider change of the story's fills needs the leg replays' proof).
    locate_by_grid: bool,
    pub run_fragments: bool, // false: SetStage records only (per-fragment coverage runs)
    pub placeholders: u64,
    pub placeholder_aliases: Vec<(u32, i32)>,
    pub fills_by_kind: BTreeMap<String, u64>,
    pub conditions_unknown: BTreeMap<u16, u64>, // condition functions not implemented yet (evaluated as true)
    /// (round 418) the scene condition lists already said refused (scene, which list): `scene_refusal_lines` gets one line per
    /// function of such a list, once (scenes.rs `conditions`; the story prints the scenes' trace). Never saved: a restart says them again.
    pub scene_refusals_said: BTreeSet<(u32, sk_sim::ai::scene::Cond)>,
    pub scene_refusal_lines: Vec<String>,
    pub fill_no_candidates: u64,
    pub fill_none_matched: u64,
    pub failed_by: BTreeMap<u16, u64>, // first failing condition function when candidates existed
    pub story_nodes: BTreeMap<u32, StoryNode>,
    pub story_events_sent: Vec<StoryEvent>, // what scripts have sent (cold starts replay them)
    pub story_starts: u64,
    /// Each stage's log entries (stages.txt): the engine runs the fragment of the first entry whose
    /// conditions pass. (quest, stage) -> entries' conditions; (quest, function) -> its entry.
    pub stage_entries: BTreeMap<(u32, i32), Vec<Vec<Condition>>>,
    /// The stage the engine sets when a quest starts: the lowest stage flagged Start Up (stages.txt `U`).
    pub startup_stage: BTreeMap<u32, i32>,
    /// The stage the engine sets when a quest stops (Quest.Stop, a scene's Stop Quest on End): its Shut Down stage (INDX 0x04;
    /// startup.txt `SD`).
    pub shutdown_stage: BTreeMap<u32, i32>,
    /// The story's player's current location (0 none): where the last player to change location went (host.rs `location_change`; a
    /// player's first place, main.rs `location_of_player`). None until one is known (GetCurrentLocation then reads the record's).
    pub player_location: Option<u32>,
    /// The location each quest alias's actor was last seen in by `host::npc_location_tick` (0: none): a change sends its scripts and
    /// aliases OnLocationChange, as the engine sends any actor's (mq-run round 70: MQ106DelphineScript's 80 at the burial mound).
    pub npc_locations: BTreeMap<u32, u32>,
    /// Quests started since the story last looked (`start_except`): their Begin on Quest Start scenes play (story.rs `play_scenes`).
    pub quests_started: Vec<u32>,
    /// (r886, SK_SM_START_RELAY) Quests the server's own Story Manager started (`send_story_event`: a location change, a skill-up, a
    /// script's story event) since the story last looked: every game is told to start them (story.rs `sm_start_calls`), so no game
    /// needs its own Story Manager (the client stops its own starts by default: OwnQuestStartsStop).
    pub sm_started: Vec<u32>,
    /// Quests a scene's end stopped (Stop Quest on End, scenes.rs): the story stops them (`stop_quest`).
    pub quests_to_stop: Vec<u32>,
    /// Quests flagged Run Once (QUST DNAM 0x100; dialogue.txt `Q <form> <edid> flags=<hex>`): once stopped, Start fails, and so does
    /// a SetStage on it. Decompiled (mq-run round 27): `TESQuest::EnsureQuestStarted` (SkyrimVR.exe 0x1403802B0, SE 24481) returns
    /// true at once for a running quest (+0xDC bit 0); otherwise it fails when the Run Once flag (+0xDD bit 0, DNAM 0x100) is set and
    /// the quest's already-run byte (+0x22A) is set, and starts it otherwise. `TESQuest::SetStage` (0x1403803D0) sets nothing on a
    /// quest that is not running; Papyrus SetStage queues the stage and the start-stop handler (0x14094BC40 -> 0x14094D180) runs the
    /// queued stages only when the start succeeded. mq-run round 26: RiverwoodIntroSceneHildeSoldierScene
    /// (Stop Quest on End) ran its end fragment's SetStage 20 on its stopped quest, which started it again, which began the scene
    /// (Begin on Quest Start), which stopped at once (its quest stopped): started and stopped every tick for a whole leg.
    pub run_once: BTreeSet<u32>,
    /// Placed references whose scripts have had OnInit on the server (`instance_created`).
    pub refs_initialized: BTreeSet<u32>,
    /// Words of power Game.UnlockWord unlocked here (each sends the Story Manager's NVPE once: natives.rs).
    pub words_newly_unlocked: BTreeSet<u32>,
    /// Game.TeachWord also marks the word unlocked for Game.IsWordUnlocked (the behaviour before round 328; `words_party_on` off).
    pub teach_unlocks: bool,
    /// Quest script variables as the scripts left them ((quest, variable lower-case) -> value), for
    /// GetVMQuestVariable conditions; kept by the story from the VM's changes.
    pub quest_vars: BTreeMap<(u32, String), f32>,
    /// trigger volume reference -> how many bodies are inside it now (the sim's zones, synced by the host): GetTriggerObjectCount
    pub trigger_counts: BTreeMap<u32, u32>,
    /// (mq-run round 187) placed references whose own scripts heard OnLoad / OnCellAttach for the load they are in (host.rs `sync`,
    /// `cell_load_except`; cleared on their detach / unload): the engine sends each once per load of the reference's 3D
    pub own_loaded: BTreeSet<u32>,
    /// sim entity id -> the form scripts see it as, for bodies that were in the world last tick (a taken item has left the state by the time its
    /// OnTriggerLeave is delivered)
    pub last_forms: BTreeMap<u32, u32>,
    /// The players' base skills (18, DNAM order: one-handed .. enchanting), reported by their games (the lead's PlayerState):
    /// the party's lowest-id player's is the one the conditions read as the player's. None until a game reports.
    pub player_skills: Option<[u8; 18]>,
    /// Behave exactly like the frozen C++ reference (the parity oracle): no GetVMQuestVariable.
    pub cpp_compat: bool,
    pub fragment_entry: BTreeMap<(u32, String), i32>,

    pub(crate) natives: HashMap<String, Native>,
    pub(crate) bound: bool, // natives bound (the C++ `_vm` is set)
    pub(crate) clock: Option<Rc<Cell<f64>>>,
    pub(crate) game: Option<Rc<Cell<super::vm::GameClock>>>,
    pub(crate) rng_int: super::Mt19937,
    pub(crate) rng_float: super::Mt19937,
    pub(crate) placed_by_base: BTreeMap<u32, u32>, // NPC base -> its placed actor (unique actors)
    pub(crate) refs_by_base: BTreeMap<u32, Vec<u32>>,
    pub(crate) refs_by_ref_type: BTreeMap<u32, Vec<u32>>,
    pub(crate) npcs_by_faction: BTreeMap<u32, Vec<u32>>,
    pub(crate) actors: Vec<u32>,
    pub fill_lean: bool, // (r958) `SK_FILL_LEAN`
    actor_facts: Option<fillscan::ActorFacts>, // (r958) what the alias fills' search reads of each
    pub(crate) locations: Vec<u32>,
    pub(crate) story_children: BTreeMap<u32, Vec<u32>>, // node -> children in sibling order (0: event nodes)
    pub(crate) event: Option<StoryEvent>,              // the story event being dispatched
    pub(crate) placeholder_refs: BTreeSet<u32>,
    pub(crate) created: BTreeMap<u32, Created>,
    pub(crate) ref_types_in_location: BTreeSet<(u32, u32)>, // (location, location ref type)
    pub(crate) persistent_location: BTreeMap<u32, u32>,    // exterior persistent ref -> location of its cell
    /// (mq-run round 92) the server's fight's health of an actor as a fraction of its whole (fights.rs, main.rs `tick_fights`): what
    /// GetActorValuePercentage("health") reads; an actor the server does not fight is whole (1.0), as before
    pub health_fraction: BTreeMap<u32, f32>,
    pub(crate) relationships_of: BTreeMap<u32, Vec<usize>>, // NPC base -> indices into world.relationships
    pub(crate) voices: bool,                               // the export has NPC voice types
    pub(crate) words_unlocked: BTreeSet<u32>,
    pub(crate) keyword_data: BTreeMap<(u32, u32), i32>, // (location, keyword) -> value
    pub(crate) next_ref: u32,
    /// runtime references `create_at` made (a summon): they run their base's scripts, with its properties, as a placed reference does
    pub(crate) summoned: BTreeSet<u32>,
    /// (mq-run round 168) the scripted references by where they were placed, for `host::cell_load_except`: rebuilt when the world's
    /// `refs`, `cells` or `cell_scripted` is a different map
    pub(crate) scripted_index: super::host::ScriptedIndex,
    /// (r1136, `characters_by_space_on`) `characters_in`'s index
    pub(crate) character_index: std::cell::RefCell<Option<Rc<CharacterIndex>>>,
    /// (round 459) a stamp for what main.rs's `tick_fights` reads each pass from the story (every reference's `factions` and `av`, and
    /// `faction_reactions`): a new process-wide value at each write to them (`touch_live`), so an unchanged stamp means unchanged input
    /// and the server skips rebuilding its live map. Compared for equality only: never part of a result. SK_PASS_VERIFY=1 checks it.
    live_gen: u64,
}

static LIVE_GEN: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);

impl Model {
    /// (round 459) The stamp of the references' factions and actor values and the faction reactions (`live_gen`).
    pub fn live_gen(&self) -> u64 {
        self.live_gen
    }
    /// (round 459) Mark the references' factions, actor values or the faction reactions changed (`live_gen`): every writer calls it.
    pub fn touch_live(&mut self) {
        self.live_gen = LIVE_GEN.fetch_add(1, std::sync::atomic::Ordering::Relaxed) + 1;
    }
}

impl Default for Model {
    fn default() -> Self {
        Model {
            live_gen: LIVE_GEN.fetch_add(1, std::sync::atomic::Ordering::Relaxed) + 1,
            scripted_index: Default::default(),
            character_index: Default::default(),
            talked: BTreeSet::new(),
            frag_stand_ins: BTreeSet::new(),
            running_packages: BTreeMap::new(),
            persuaded: BTreeSet::new(),
            faction_reactions: BTreeMap::new(),
            ref_cell: BTreeMap::new(),
            scenes_playing: BTreeSet::new(),
            scenes_held: BTreeSet::new(),
            ref_pos: BTreeMap::new(),
            combat: BTreeSet::new(),
            sky: None,
            cond_players: BTreeMap::new(),
            picked: BTreeMap::new(),
            leveled_members: BTreeMap::new(),
            talking_now: BTreeSet::new(),
            healths: BTreeMap::new(),
            destruction: BTreeMap::new(),
            flying: BTreeMap::new(),
            party: Vec::new(),
            party_ids: Vec::new(),
            party_place: party_place_on(),
            party_wait_s: scene_party_wait_s(),
            party_waits: BTreeMap::new(),
            party_waits_ended: Vec::new(),
            party_wait_reach: scene_wait_reach_on(),
            party_wait_at_place: scene_wait_at_place_on(),
            scene_wait_stop_end: scene_wait_stop_end_on(),
            scene_stop_ends_packages: scene_stop_ends_packages_on(),
            travel_ends_in_radius: travel_ends_in_radius_on(),
            walk_ends: BTreeMap::new(),
            nav_reach: None,
            player_location: None,
            npc_locations: BTreeMap::new(),
            bodies_seen: BTreeSet::new(),
            moveto_places: std::env::var("SK_STORY_MOVETO_PLACE").map_or(true, |v| v != "0"),
            unloaded_by_body: std::env::var("SK_UNLOADED_BY_BODY").map_or(true, |v| v.trim() != "0"), // (r1190, 12-31)
            walk_bodies: BTreeMap::new(),
            move_if_unloaded: std::env::var("SK_MOVE_IF_UNLOADED").map_or(true, |v| v != "0"), // (r1122, 12-29) default on: the field's doc
            trig_loaded_only: trig_loaded_only_on(),
            fight_flights: BTreeMap::new(),
            flight_on: std::env::var("SK_STORY_FLIGHT").map_or(true, |v| v != "0"),
            fight_resume_on: crate::natives::story_fight_resume_on(),
            fragment_runtime_on: std::env::var("SK_RESTORE_FRAGMENT_RUNTIME").map_or(true, |v| v != "0"),
            reread_combats: std::env::var("SK_RESTORE_STORY_FOES").map_or(true, |v| v != "0"),
            reread_relations: std::env::var("SK_RESTORE_RELATIONS").map_or(true, |v| v != "0"),
            scene_activate: std::env::var("SK_SCENE_ACTIVATE").map_or(true, |v| v != "0"),
            scene_activate_alias: std::env::var("SK_SCENE_ACTIVATE_ALIAS").map_or(true, |v| v != "0"),
            place_told: Default::default(),
            activate_children: std::env::var("SK_ACTIVATE_CHILDREN").map_or(true, |v| v != "0"),
            setup_shut_silent: std::env::var("SK_SETUP_SHUT_SILENT").map_or(true, |v| v.trim() != "0"), // (r985, 12-23)
            furniture_levers: std::env::var("SK_USE_LEVERS").map_or(true, |v| v.trim() != "0"), // (r981, 12-23)
            created_activate: std::env::var("SK_CREATED_ACTIVATE").map_or(true, |v| v.trim() != "0"), // (r1021, 12-25)
            made_presses: Vec::new(),
            script_setopen: std::env::var("SK_SCRIPT_SETOPEN").map_or(true, |v| v.trim() != "0"), // (r1021, 12-25)
            act2_flips: Vec::new(),
            act2_vm_owns: act2_vm_owns_on(),
            act2_script_var: act2_script_var_on(),
            dialogue_ref_vars: Vec::new(),
            act2_moving: BTreeMap::new(),
            act2_vm_driven: BTreeSet::new(),
            two_state_once: BTreeSet::new(),
            activation_blocked: BTreeSet::new(),
            block_activation: std::env::var("SK_BLOCK_ACTIVATION").map_or(true, |v| v != "0"),
            script_activate_runs: std::env::var("SK_SCRIPT_ACTIVATE_RUNS").map_or(true, |v| v != "0"),
            away_seat_anim: std::env::var("SK_AWAY_SEAT_ANIM").map_or(true, |v| v != "0"),
            seat_heard: BTreeMap::new(),
            seat_log: Vec::new(),
            furn_hears_seats: std::env::var("SK_FURN_HEARS_SEATS").map_or(true, |v| v != "0"), // (r1028, 12-25)
            scene_walk_on: std::env::var("SK_SCENE_WALK_ON").map_or(true, |v| v != "0"),       // (r1028, 12-25)
            scene_escort: std::env::var("SK_SCENE_ESCORT").map_or(true, |v| v != "0"),
            dead_stay: std::env::var("SK_DEAD_STAY").map_or(true, |v| v.trim() != "0"), // (r1181, 12-30) default on; 0: off
            fell: BTreeSet::new(),
            scene_repeat_runs: std::env::var("SK_SCENE_REPEAT_RUNS").map_or(true, |v| v != "0"), // (r1125, 12-29)
            escort_engine_wait: std::env::var("SK_ESCORT_ENGINE_WAIT").map_or(true, |v| v != "0"),
            escort_navmesh: std::env::var("SK_ESCORT_NAVMESH").map_or(true, |v| v != "0"),
            created_place: std::env::var("SK_CREATED_PLACE").map_or(true, |v| v != "0"),
            nav_path: None,
            walk_way: None,
            scene_cut_on_way: std::env::var("SK_SCENE_CUT_ON_WAY").map_or(true, |v| v.trim() != "0"), // (r1158, 12-30)
            walk_lag: Default::default(),
            walk_log: Vec::new(),
            walk_trip: false,
            alias_walk_arrives: std::env::var("SK_ALIAS_WALK_ARRIVES").map_or(true, |v| v.trim() != "0"), // (r1158, 12-30)
            walk_arrives: std::env::var("SK_WALK_ARRIVES").map_or(true, |v| v.trim() != "0"), // (r1158, 12-30)
            scene_quest_conds: std::env::var("SK_SCENE_QUEST_CONDS").map_or(true, |v| v != "0"),
            alias_quest_rank: std::env::var("SK_ALIAS_QUEST_RANK").map_or(true, |v| v != "0"),
            line_ends: BTreeMap::new(),
            conv_ends: BTreeMap::new(),
            greet_silent_end: std::env::var("SK_GREET_SILENT_END").map_or(true, |v| v != "0"),
            player_seats: BTreeMap::new(),
            player_seats_on: std::env::var("SK_STORY_PLAYER_SEATS").map_or(true, |v| v != "0"),
            scene_actors: std::env::var("SK_SCENE_ACTORS").map_or(true, |v| v != "0"),
            doors: Rc::new(Vec::new()),
            placed_doors: BTreeMap::new(),
            placed_locked: BTreeMap::new(),
            door_refs: Rc::new(Vec::new()),
            doors_open: BTreeMap::new(),
            doors_moving: BTreeMap::new(),
            door_secs: BTreeMap::new(),
            scene_actions: BTreeMap::new(),
            world: WorldData::default(),
            bindings: BTreeMap::new(),
            quests: BTreeMap::new(),
            refs: BTreeMap::new(),
            globals: BTreeMap::new(),
            timers: Vec::new(),
            los_watches: Vec::new(),
            anim_watches: Vec::new(),
            idle_ends: Vec::new(),
            enable_loads: std::env::var("SK_ENABLE_LOADS").map_or(true, |v| v != "0").then(Vec::new),
            enable_far: Vec::new(),
            native_errors: Vec::new(),
            enable_parent_refuses: enable_parent_refuses_on(),
            enable_child_starts: enable_child_starts_on(),
            record_child_follows: record_child_follows_on(),
            partway_doors: partway_doors(),
            landing: BTreeMap::new(),
            bleeding: BTreeMap::new(),
            equipped_shouts: std::env::var("SK_STORY_EQUIPPED_SHOUT").map_or(true, |v| v != "0").then(BTreeMap::new),
            hand_items: BTreeMap::new(),
            events: Vec::new(),
            held_stages: BTreeSet::new(),
            held_asked: Vec::new(),
            commands: Vec::new(),
            native_root: Root::default(),
            fade_black_at: 0.0,
            placeholder_fills: true,
            empty_optional_aliases: std::env::var("SK_ALIAS_EMPTY_OPTIONAL").map_or(true, |v| v != "0"),
            empty_optional: 0,
            alias_factions: BTreeMap::new(),
            alias_factions_by_quest: BTreeMap::new(),
            alias_factions_on: std::env::var("SK_ALIAS_FACTIONS").map_or(true, |v| v != "0"),
            sm_created_actors: sm_created_actors_on(),
            created_at_start: created_at_start_on(),
            kept_numbers: BTreeMap::new(),
            sm_starting: None,
            sm_match_fills: sm_match_fills_on(),
            locate_by_grid: false,
            run_fragments: true,
            placeholders: 0,
            placeholder_aliases: Vec::new(),
            fills_by_kind: BTreeMap::new(),
            conditions_unknown: BTreeMap::new(),
            scene_refusals_said: BTreeSet::new(),
            scene_refusal_lines: Vec::new(),
            fill_no_candidates: 0,
            fill_none_matched: 0,
            failed_by: BTreeMap::new(),
            story_nodes: BTreeMap::new(),
            story_events_sent: Vec::new(),
            story_starts: 0,
            stage_entries: BTreeMap::new(),
            startup_stage: BTreeMap::new(),
            shutdown_stage: BTreeMap::new(),
            quests_started: Vec::new(),
            sm_started: Vec::new(),
            quests_to_stop: Vec::new(),
            run_once: BTreeSet::new(),
            refs_initialized: BTreeSet::new(),
            words_newly_unlocked: BTreeSet::new(),
            teach_unlocks: !words_party_on(),
            quest_vars: BTreeMap::new(),
            player_skills: None,
            trigger_counts: BTreeMap::new(),
            own_loaded: BTreeSet::new(),
            last_forms: BTreeMap::new(),
            cpp_compat: false,
            fragment_entry: BTreeMap::new(),
            natives: HashMap::new(),
            bound: false,
            clock: None,
            game: None,
            rng_int: super::Mt19937::new(7),
            rng_float: super::Mt19937::new(7),
            placed_by_base: BTreeMap::new(),
            refs_by_base: BTreeMap::new(),
            refs_by_ref_type: BTreeMap::new(),
            npcs_by_faction: BTreeMap::new(),
            actors: Vec::new(),
            fill_lean: fillscan::lean(),
            actor_facts: None,
            locations: Vec::new(),
            story_children: BTreeMap::new(),
            event: None,
            placeholder_refs: BTreeSet::new(),
            created: BTreeMap::new(),
            ref_types_in_location: BTreeSet::new(),
            persistent_location: BTreeMap::new(),
            health_fraction: BTreeMap::new(),
            relationships_of: BTreeMap::new(),
            voices: false,
            words_unlocked: BTreeSet::new(),
            keyword_data: BTreeMap::new(),
            next_ref: 0xFD00_0000,
            summoned: BTreeSet::new(),
        }
    }
}

/// Whitespace tokens of one text line, like reading it with `std::istringstream >>`.
struct Tok<'a> {
    s: &'a str,
    p: usize,
}

impl<'a> Tok<'a> {
    fn new(s: &'a str) -> Tok<'a> {
        Tok { s, p: 0 }
    }
    fn next(&mut self) -> Option<&'a str> {
        let b = self.s.as_bytes();
        while self.p < b.len() && b[self.p].is_ascii_whitespace() {
            self.p += 1;
        }
        if self.p >= b.len() {
            return None;
        }
        let start = self.p;
        while self.p < b.len() && !b[self.p].is_ascii_whitespace() {
            self.p += 1;
        }
        Some(&self.s[start..self.p])
    }
    fn word(&mut self) -> String {
        self.next().unwrap_or("").to_string()
    }
    fn int<N: std::str::FromStr>(&mut self) -> Option<N> {
        self.next().and_then(|t| int_prefix(t).parse().ok())
    }
    fn hex(&mut self) -> u32 {
        self.next().map_or(0, parse_hex)
    }
    fn float(&mut self) -> Option<f32> {
        self.next().map(super::strtof)
    }
    /// The rest of the line after leading whitespace (`std::getline(in >> std::ws, v)`).
    fn rest(&mut self) -> &'a str {
        let b = self.s.as_bytes();
        while self.p < b.len() && b[self.p].is_ascii_whitespace() {
            self.p += 1;
        }
        let r = &self.s[self.p..];
        self.p = b.len();
        r
    }
}

/// The leading integer of a token (an optional sign and digits), as `>>` into an int reads it.
fn int_prefix(t: &str) -> &str {
    let b = t.as_bytes();
    let mut i = 0;
    if i < b.len() && (b[i] == b'-' || b[i] == b'+') {
        i += 1;
    }
    while i < b.len() && b[i].is_ascii_digit() {
        i += 1;
    }
    &t[..i]
}

/// `std::stoul(s, nullptr, 16)` for the export's hex form ids.
fn parse_hex(s: &str) -> u32 {
    let end = s.find(|c: char| !c.is_ascii_hexdigit()).unwrap_or(s.len());
    u32::from_str_radix(&s[..end], 16).unwrap_or(0)
}

fn csv(s: &str) -> Vec<u32> {
    s.split(',').filter(|t| !t.is_empty()).map(parse_hex).collect()
}

fn unescape(s: &str) -> String {
    let c: Vec<char> = s.chars().collect();
    let mut out = String::new();
    let mut i = 0;
    while i < c.len() {
        if c[i] == '%' && i + 2 < c.len() {
            let pair: String = c[i + 1..i + 3].iter().collect();
            out.push(char::from(u8::from_str_radix(&pair, 16).unwrap_or(0)));
            i += 3;
        } else {
            out.push(c[i]);
            i += 1;
        }
    }
    out
}

fn obj_value(form: u32, alias: i32) -> Value {
    if form == 0 {
        return Value::none();
    }
    // type filled from the property's declared type by the VM
    Value { t: T::Object, h: Handle { form, alias: if alias >= 0 { alias } else { -1 } }, ..Default::default() }
}

/// "obj F A" | "objs F:A F:A" | "int n" | "float x" | "bool b" | "str s"
fn parse_value(t: &mut Tok) -> Option<Value> {
    let kind = t.word();
    match kind.as_str() {
        "obj" => {
            let f = t.word();
            let a: i32 = t.int().unwrap_or(-1);
            Some(obj_value(parse_hex(&f), a))
        }
        "objs" => {
            let mut items = Vec::new();
            while let Some(tok) = t.next() {
                let (f, a) = tok.split_once(':').unwrap_or((tok, "0"));
                items.push(obj_value(parse_hex(f), int_prefix(a).parse().unwrap_or(0)));
            }
            Some(Value::array(items))
        }
        _ => {
            let v = t.rest();
            match kind.as_str() {
                "int" => Some(Value::int(int_prefix(v).parse().unwrap_or(0))),
                "float" => Some(Value::float(super::strtof(v))),
                "bool" => Some(Value::boolean(v == "1")),
                "str" => Some(Value::str(unescape(v))),
                _ => None,
            }
        }
    }
}

/// "func op or aliases value p1 p2 runOn ref [p3]" (quest_catalog.py ctda_fields)
fn parse_condition(t: &mut Tok) -> Condition {
    let mut c = Condition { p3: -1, ..Default::default() };
    c.func = t.int().unwrap_or(0);
    c.op = t.int::<i32>().unwrap_or(0) as u8;
    c.or_next = t.int::<i32>().unwrap_or(0) != 0;
    c.use_aliases = t.int::<i32>().unwrap_or(0) != 0;
    let value = t.word();
    c.p1 = t.hex();
    c.p2 = t.hex();
    c.run_on = t.int().unwrap_or(0);
    c.reference = t.hex();
    if let Some(p3) = t.int::<i32>() {
        c.p3 = p3; // older bindings: no p3
    }
    if let Some(g) = value.strip_prefix("G:") {
        c.global = parse_hex(g);
    } else {
        c.value = super::strtof(&value);
    }
    c
}

/// A story event member as conditions encode it: two characters in the low 16 bits ("R1" = 0x3152).
pub(crate) fn member(code: u32) -> String {
    (0..4).map(|k| ((code >> (8 * k)) & 0xFF) as u8).filter(|&c| c != 0).map(|c| c as char).collect()
}

fn read_lines(path: &str) -> Option<Vec<String>> {
    let bytes = std::fs::read(path).ok()?;
    Some(lines_of(&bytes))
}

/// A file's lines, one char per byte (`read_lines`).
pub(crate) fn lines_of(bytes: &[u8]) -> Vec<String> {
    bytes.split(|&b| b == b'\n').map(from_bytes).collect()
}

impl Model {
    /// Whether a native is bound ("Class.Method", case-insensitive): the dialogue audit's test of what the VM implements (an unbound
    /// native returns its type's default and is counted, vm.rs).
    pub fn has_native(&self, name: &str) -> bool {
        self.natives.contains_key(&lower(name))
    }

    /// Binds a native by "Class.Method" (case-insensitive; a later binding replaces an earlier one).
    pub fn bind(&mut self, name: &str, f: impl Fn(&mut Model, &mut Vm, &mut NativeCall) -> NativeResult + 'static) {
        self.natives.insert(lower(name), Rc::new(f));
    }

    /// A script grounded this actor (`SetAllowFlying(false)`) at least `LANDING_S` ago: GetIsFlying reads 0 (round 91).
    pub fn grounded(&self, actor: u32) -> bool {
        self.landing.get(&actor).is_some_and(|&t| self.now() - t >= LANDING_S)
    }

    /// The server's fight struck this story actor down and the story kept it (`bleeding`): IsBleedingOut reads 1 (round 99;
    /// SK_STORY_BLEEDOUT=0 turns it off: refused as before).
    /// SK_STORY_BLEEDOUT (round 99): on unless 0.
    pub fn bleedout_switch() -> bool {
        bleedout_on()
    }

    pub fn bleeding_out(&self, actor: u32) -> bool {
        bleedout_on() && self.bleeding.contains_key(&actor)
    }

    /// GetOpenState of door `r` now (1 open, 2 opening, 3 closed, 4 closing): a script's SetOpen under way on the server
    /// (`doors_moving`), else the ledger's door; None: not known.
    pub fn door_state(&self, r: u32) -> Option<u8> {
        if let Some(&(open, t0)) = self.doors_moving.get(&r) {
            let secs = self.door_secs.get(&r).copied().unwrap_or(DOOR_MOVE_S);
            let moving = self.now() - t0 < secs;
            return Some(match (open, moving) {
                (true, true) => 2,
                (true, false) => 1,
                (false, true) => 4,
                (false, false) => 3,
            });
        }
        self.doors_open.get(&r).map(|&open| if open { 1 } else { 3 })
    }

    /// (round 324) A two-state activator's isOpen as the model has it: what a script's Activate or a ledgered `act2` fact left
    /// (`quest_vars` "::isopen_var", story.rs `set_two_state`), else its placed state. None: not a two-state activator.
    pub fn two_state_open(&self, r: u32) -> Option<bool> {
        let start = self.two_state_start(r)?;
        Some(self.quest_vars.get(&(r, "::isopen_var".to_string())).map_or(start, |&v| v != 0.0))
    }

    /// A door's placed open state. Open: its reference carries ONAM, "open by default" (`open_by_default`; r1121). Else (round 522) the
    /// cell data's record flags (`placed_doors`): the open bit is no record flag, and a listed door is placed shut. One whose flags carry
    /// either bit once taken for it (0x4, 0x04000000: none in the catalogue's doors files) stays not known (None), as does a reference
    /// the data does not list.
    pub fn placed_door_open(&self, r: u32) -> Option<bool> {
        if open_by_default_on() && open_by_default(r) {
            return Some(true);
        }
        const OPEN_BY_DEFAULT_CANDIDATES: u32 = 0x4 | 0x0400_0000;
        let &flags = self.placed_doors.get(&r)?;
        (flags & OPEN_BY_DEFAULT_CANDIDATES == 0).then_some(false)
    }

    /// (r588) `r`'s current actor value `av` (the exe's index) as the server knows it honestly, for the region sim's package conditions
    /// (GetActorValue 14, through the story's `vm_vars`, sk-sim `actor_value_var`). Only Variable01..Variable10 (68..77): no NPC record
    /// carries them (the base is 0) and scripts are what set them, here the server's own VM (SetActorValue / ModActorValue /
    /// ForceActorValue / DamageActorValue, a package or scene fragment's: the `av` map by lower-case name) over that 0.
    /// MQ201PartyScript.OnUpdate's Variable01 for MQ201GuestPartySandboxHello 000FEAA4. Unknown (a named miss, never a guess): any
    /// other value (health, magicka, stamina in a fight; a skill's current value with its enchantments; the AI values a Calm or Fear
    /// effect changes; the engine's WaitingForPlayer), an actor with no NPC record (world.txt N). Not seen: a magic effect on the
    /// actor (an ability) that modifies a Variable; the export carries no NPC spell list to rule it out.
    pub fn actor_value_known(&self, r: u32, av: u32) -> Result<f32, String> {
        if !(68..=77).contains(&av) {
            return Err(format!("{r:08X}'s actor value {av}: not one the server holds (only Variable01..10, 68..77)"));
        }
        let base = self.base_of(r);
        if !self.world.npcs.contains_key(&base) {
            return Err(format!("{r:08X}'s actor value {av}: no NPC record for {base:08X} (world.txt N)"));
        }
        let name = format!("variable{:02}", av - 67);
        Ok(self.refs.get(&r).and_then(|st| st.av.get(&name).copied()).unwrap_or(0.0))
    }

    /// (r611) Global `g`'s value as the server knows it, for the region sim's package conditions (GetGlobalValue 74 and a global
    /// comparison value, through the story's `vm_vars`, sk-sim `GLOBAL_VAR`): `global_value` (the server's VM's SetValue / Mod over the
    /// start saves' values over the record's, world.txt G; GameHour and GameDaysPassed from the world clock). Unknown (a named miss):
    /// a calendar global the clock does not keep here (GameYear 35, GameMonth 36, GameDay 37, TimeScale 3A: the record's value would be
    /// a guess), a form with no G line and no value set.
    pub fn global_known(&self, g: u32) -> Result<f32, String> {
        if matches!(g, 0x35 | 0x36 | 0x37 | 0x3A) {
            return Err(format!("global {g:08X}: a calendar global the server's clock does not keep here"));
        }
        self.global_value(g).ok_or_else(|| format!("global {g:08X}: no record value (world.txt G) and none set"))
    }

    /// (r851) A condition function's value over the server's own story (sk-sim `value_of`: the engine's function), for the region sim's and
    /// the schedule's package conditions (worlddata.rs `STORY_FUNCTIONS`). None: it reads what the server does not know.
    /// On the player it is any member of the party (the largest value of the members' own).
    pub fn story_condition(&self, func: u16, s: u32, p1: u64, p2: u64, package: u32) -> Option<f64> {
        use sk_sim::ai::conditions::{value_of, Solution};
        if func == 72 && s != PLAYER_REF && !self.created.contains_key(&s) && !self.world.refs.contains_key(&s) {
            return None; // `base_of` has no base for it: not known, never "another base"
        }
        let quest = if package != 0 { self.package_quest(package) } else { 0 };
        let players: Vec<u16> = if s == PLAYER_REF && !self.cond_players.is_empty() { self.cond_players.keys().copied().collect() } else { vec![0] };
        let (facts, talking, health) = (self.cond_players.clone(), self.talking_now.clone(), self.healths.clone());
        let mut env = ModelEnv::reading(self);
        env.player_facts = facts;
        env.talking = talking;
        env.health = health;
        // (as the forced greets: the party's rides are carts, and no player is between spaces in the server's world)
        env.riding_mount = Some(false);
        env.moving_into_new_space = Some(false);
        let sol = Solution { subject: s, quest, package, ..Default::default() };
        let mut best: Option<f64> = None;
        for p in players {
            env.asker.set(p);
            let mut rolls = sk_sim::rng::Rolls { seed: 0x5eed_133c6, entity: s, stream: sk_sim::rng::stream::AI, tick: 0, n: 0 };
            if let Ok(v) = value_of(func, s, p1, p2, &sol, &env, &mut rolls) {
                best = Some(best.map_or(v, |b| b.max(v)));
            }
        }
        best.filter(|_| env.unknown.borrow().is_empty())
    }

    /// (round 526) `r`'s rank in faction `f` as the server knows it, for the region sim's package conditions (GetInFaction 71,
    /// GetFactionRank 73, through the story's `vm_vars`, sk-sim `faction_rank_var`): -1 not a member. The server's own VM's change
    /// (AddToFaction 0, RemoveFromFaction -1, SetFactionRank) wins; else the base record's factions with their ranks (world.txt NF),
    /// taken from its template when the base's ACBS template flags say "use factions" (0x04; the walk ends at a base with no such
    /// flag); else an alias faction (ALFC, rank 0, as `ModelEnv::faction_rank`). Unknown (a named miss, never a guess): a base with no
    /// NPC record (world.txt N), a faction template that is not an NPC record (a leveled list: which NPC it picks is a game's roll).
    pub fn faction_rank_known(&self, r: u32, f: u32) -> Result<i32, String> {
        if let Some(&rank) = self.refs.get(&r).and_then(|st| st.factions.get(&f)) {
            return Ok(rank);
        }
        let rank = self.base_faction_rank(self.rolled_base(r), f, 0).map_err(|e| format!("{r:08X}'s factions: {e}"))?;
        Ok(if rank < 0 && self.in_alias_faction(r, f) { 0 } else { rank })
    }

    /// `faction_rank_known`'s record walk from `base`: the faction template chain (at most 8 records); (r862) a leveled character list
    /// no pick decided answers when every member it can give agrees (MQ201's escape guards FD00009D/9E, base 000683A5 -> 0002B35E ->
    /// list 0002B129, created by the story so never rolled: DefaultMasterPackageTemplate's node 10 asks GetInFaction(CreatureFaction)).
    fn base_faction_rank(&self, mut base: u32, f: u32, depth: u32) -> Result<i32, String> {
        for _ in 0..8 {
            match self.world.npcs.get(&base) {
                None => {
                    let Some(members) = self.leveled_members.get(&base).filter(|m| !m.is_empty() && depth < 4) else {
                        return Err(format!("no NPC record for {base:08X} (world.txt N)"));
                    };
                    let mut one = None;
                    for &m in members {
                        let x = self.base_faction_rank(m, f, depth + 1)?;
                        if one.is_some_and(|o| o != x) {
                            return Err(format!("leveled list {base:08X}'s members differ in {f:08X} and no pick decided it"));
                        }
                        one = Some(x);
                    }
                    return one.ok_or_else(|| format!("leveled list {base:08X} is empty"));
                }
                Some(n) if n.tmpl != 0 && n.tmpl_flags & 0x04 != 0 => base = n.tmpl,
                Some(_) => return Ok(self.world.npc_factions.get(&base).and_then(|fs| fs.iter().find(|&&(fa, _)| fa == f)).map_or(-1, |&(_, x)| x)),
            }
        }
        Err("a faction template chain past 8 records".to_string())
    }

    /// (round 522) GetOpenState (157) of `r` as the server knows it, the ONE answer for every condition evaluator (the story's scene and
    /// phase conditions through `ModelEnv`, the region sim's package conditions through the story's `vm_vars`, simhost
    /// `OPEN_STATE_VAR`): 1 open, 2 opening, 3 closed, 4 closing. A door: a script's SetOpen still swinging it (2 / 4, the server
    /// models the swing: `doors_moving`), else the ledger's `door` fact, else its placed state (`placed_door_open`); a two-state
    /// activator: its isOpen (an `act2` fact, a script's Activate, 2 / 4 while that swings it), else its placed `isOpen`. Anything else:
    /// a named miss, never a guess.
    pub fn open_state_known(&self, r: u32) -> Result<u8, String> {
        if let Some(s) = self.door_state(r) {
            return Ok(s);
        }
        if self.two_state_start(r).is_some() {
            return Ok(self.open_state(r));
        }
        match self.placed_door_open(r) {
            Some(open) => Ok(if open { 1 } else { 3 }),
            None => Err(format!("GetOpenState {r:08X}: no placed state")),
        }
    }

    /// (round 522) Reads `placed_doors` from one catalogue `*-doors.json` text (tools/nav/geometry.py `doors`: {"doors": {"<ref hex>":
    /// {"locked": .., "lock": .., .., "scale": .., "flags": <REFR record flags>, "story": [..]}}}; no JSON library in this crate:
    /// each door object starts with its `"locked"` key, and its own flags follow its `"scale"`, after the lock's). Returns how many.
    pub fn load_placed_doors(&mut self, text: &str) -> usize {
        let mut n = 0;
        let starts: Vec<usize> = text.match_indices(": {\"locked\"").map(|(i, _)| i).collect();
        for (k, &i) in starts.iter().enumerate() {
            let Some(r) = text.get(i.saturating_sub(9)..i.saturating_sub(1)).and_then(|h| u32::from_str_radix(h, 16).ok()) else { continue };
            let obj = &text[i..starts.get(k + 1).copied().unwrap_or(text.len())];
            if obj.starts_with(": {\"locked\": true") || obj.starts_with(": {\"locked\": false") {
                self.placed_locked.entry(r).or_insert(obj.starts_with(": {\"locked\": true"));
            }
            let Some(after_scale) = obj.find("\"scale\"").map(|j| &obj[j..]) else { continue };
            let Some(f) = after_scale.find("\"flags\": ").map(|j| &after_scale[j + 9..]) else { continue };
            if let Ok(flags) = f[..f.find(|c: char| !c.is_ascii_digit()).unwrap_or(f.len())].parse::<u32>() {
                self.placed_doors.insert(r, flags);
                n += 1;
            }
        }
        n
    }

    /// (round 324) A script's GetOpenState on `r` (1 open, 2 opening, 3 closed, 4 closing; 0 not known): a door's (`door_state`),
    /// else a two-state activator's, 2 / 4 while a script's Activate still moves it. A state another source set since (a ledgered
    /// fact that differs from where the Activate was taking it) is read as it stands.
    pub fn open_state(&self, r: u32) -> u8 {
        if let Some(s) = self.door_state(r) {
            return s;
        }
        let Some(open) = self.two_state_open(r) else { return 0 };
        let moving = self.act2_moving.get(&r).is_some_and(|&(to, t0)| to == open && self.now() - t0 < self.door_secs.get(&r).copied().unwrap_or(DOOR_MOVE_S));
        match (open, moving) {
            (true, true) => 2,
            (true, false) => 1,
            (false, true) => 4,
            (false, false) => 3,
        }
    }

    /// (round 324) A script's Activate on `r` by `by`: a two-state activator flips (default2StateActivator's OnActivate in its state
    /// "waiting": SetOpen(!isOpen); with `doOnce`, once only), starts moving, and the flip is queued in `act2_flips`. Returns the
    /// new isOpen, or None: not a two-state activator (the Activate is the games' command, as before). A doOnce one already
    /// activated: Some(its state), nothing queued.
    pub fn script_activates_two_state(&mut self, r: u32, by: u32) -> Option<bool> {
        let was = self.two_state_open(r)?;
        if self.two_state_once.contains(&r) {
            return Some(was);
        }
        self.quest_vars.insert((r, "::isopen_var".to_string()), if was { 0.0 } else { 1.0 });
        let now = self.now();
        self.act2_moving.insert(r, (!was, now));
        self.act2_vm_driven.insert(r);
        self.act2_flips.push((r, !was, by));
        if self.two_state_do_once(r) {
            self.two_state_once.insert(r);
        }
        Some(!was)
    }

    /// (r1021, SK_SCRIPT_SETOPEN) default2StateActivator.SetOpen(abOpen), called by another object's script (MQ101 275's Fragment_76:
    /// `KeepGate1.SetOpen(true)` after the soldier's pull; the pull alone moves nothing once 270 has blocked the chain), plays the way it
    /// moves here: opening when its isOpen is false, shutting when true. The games were sent the animation only: a joiner, and the
    /// server's own doors and sight, had it as it stood. An activation's own SetOpen (the thread is the activator's) is flipped by
    /// `script_activates_two_state` / host.rs `two_state_activated`, a cell's set-up plays outside SetOpen.
    fn script_sets_two_state(&mut self, vm: &Vm, h: Handle) {
        let me = h.form;
        let Some(caller) = vm.native_caller().filter(|_| h.alias < 0) else { return };
        let Some((script, _)) = caller.rsplit_once('.').filter(|c| c.1.eq_ignore_ascii_case("SetOpen")) else { return };
        if self.native_root.form == me || self.native_root.form == 0 {
            return;
        }
        let (Some(was), Some(is_open)) = (self.two_state_open(me), vm.script_int(me, &lower(script), "::isopen_var")) else { return };
        let open = is_open == 0;
        if was == open {
            return;
        }
        self.quest_vars.insert((me, "::isopen_var".to_string()), open as i32 as f32);
        let now = self.now();
        self.act2_moving.insert(me, (open, now));
        self.act2_vm_driven.insert(me);
        self.act2_flips.push((me, open, self.native_root.form));
        self.events.push(format!("act2 {me:08X} {} by a script's SetOpen (the server's own, every game told)", open as i32));
    }

    /// (r737) What the engine's `TESObjectDOOR::Activate` (0x14023DEA0, decompiled 2026-12-13) does to the placed door
    /// `r` when the activator is no actor (its activate parent, `ActivateRefChildren` 0x1402BA430): Ok(the open state it moves to),
    /// Err(None) when `r` is not a placed DOOR, Err(Some(why)) when it does not move. With no actor as the activator the whole lock
    /// branch is skipped (no key, no lockpicking menu: a locked door moves and stays locked) and so is a load door's travel; what is left
    /// is the open/close animation (`FUN_140198ad0`), a toggle by GetOpenState (open or opening: close; closed or closing: open) that
    /// moves nothing while the door's open or close sequence plays. A disabled reference does not move (the flag test before everything,
    /// INTERACTION.md 5). The server's open state of it: `door_state` (its own SetOpen still swinging, `DOOR_MOVE_S`; the ledger's
    /// fact), else its placed state (`placed_door_open`); one the server does not know is a named miss, never a guess.
    pub fn door_child_toggle(&self, r: u32) -> Result<bool, Option<&'static str>> {
        let base = self.world.refs.get(&r).map(|x| x.base).ok_or(None)?;
        if self.world.types.get(&base).map(String::as_str) != Some("DOOR") {
            return Err(None);
        }
        if !self.is_enabled(r) {
            return Err(Some("disabled (TESObjectDOOR::Activate refuses it)"));
        }
        match self.door_state(r) {
            Some(2 | 4) => Err(Some("its open or close sequence still plays (the engine's toggle moves nothing then)")),
            Some(s) => Ok(s != 1),
            None => self.placed_door_open(r).map(|open| !open).ok_or(Some("no open state known (no fact, not in the catalogue's doors files)")),
        }
    }

    /// A script's SetOpen(open) on door `r` (round 159): the door starts its open or close animation now, unless it is already
    /// there or on its way there.
    pub fn set_open(&mut self, r: u32, open: bool) {
        if r == 0 {
            return;
        }
        let there = matches!((open, self.door_state(r)), (true, Some(1 | 2)) | (false, Some(3 | 4)));
        if !there {
            let now = self.now();
            self.doors_moving.insert(r, (open, now));
        }
    }

    /// The ledger's door (the state pipeline's `door` fact: a game shows it so): GetOpenState reads it once no SetOpen of the
    /// server's is still moving the door (a game's report of the old state, sent before the server's SetOpen reached it, does not
    /// stop the server's own close).
    pub fn ledger_door(&mut self, r: u32, open: Option<bool>) {
        if let Some(&(_, t0)) = self.doors_moving.get(&r) {
            let secs = self.door_secs.get(&r).copied().unwrap_or(DOOR_MOVE_S);
            if self.now() - t0 < secs {
                match open {
                    Some(o) => {
                        self.doors_open.insert(r, o);
                    }
                    None => {
                        self.doors_open.remove(&r);
                    }
                }
                return;
            }
            self.doors_moving.remove(&r);
        }
        match open {
            Some(o) => {
                self.doors_open.insert(r, o);
            }
            None => {
                self.doors_open.remove(&r);
            }
        }
    }

    pub(crate) fn now(&self) -> f64 {
        self.clock.as_ref().map_or(0.0, |c| c.get())
    }

    /// Game days passed now, on the world clock (the shared one when the server has it, else the old fake: timescale 20).
    pub(crate) fn game_days(&self) -> f64 {
        let g = self.game.as_ref().map_or_else(Default::default, |g| g.get());
        g.days_at(self.now())
    }

    /// A global's value as the scripts and conditions read it. The calendar's globals are the world clock's, as the engine's calendar
    /// writes them each frame: GameDaysPassed 00000039 (days, with the fraction) and GameHour 00000038 (0..24). The server held them at
    /// the plugin's values (GameDaysPassed 1.0), so a script counting game time by them never saw time pass (mq-run round 25: the
    /// favours' FavorChangeLocationQuestScript.OnUpdateGameTime, Favor013/017/110/204 200 first set by a game's report).
    pub(crate) fn global_value(&self, g: u32) -> Option<f32> {
        match g {
            GAME_DAYS_PASSED => Some(self.game_days() as f32),
            GAME_HOUR => Some((self.game_days().rem_euclid(1.0) * 24.0) as f32),
            _ => self.globals.get(&g).or_else(|| self.world.globals.get(&g)).copied(),
        }
    }

    /// (r975, server-rs ownevents.rs) Whether the VM has a binding for `class.function` (lower case).
    pub fn knows_native(&self, key: &str) -> bool {
        // (r1082) GetLength is answered for the bases of natives.rs LENGTHS alone: whoever asks for another base's still lacks it
        key != "objectreference.getlength" && self.natives.contains_key(key)
    }

    pub(crate) fn record(&mut self, c: &NativeCall) {
        let h = c.self_.h;
        let alias = if c.self_.t == super::vm::T::Object && h.alias >= 0 && self.bindings.contains_key(&h.form) { h.alias } else { -1 };
        self.commands.push(Command { native: format!("{}.{}", c.cls, c.method), target: h.form, alias, args: c.args.clone(), root: self.native_root.clone() });
        // a bribe or an intimidation the scripts made (the dialogue's persuasion fragments): IsInFriendStatewithPlayer reads it
        let on = c.args.first().is_none_or(|v| v.b);
        match (c.cls.to_ascii_lowercase().as_str(), c.method.to_ascii_lowercase().as_str()) {
            ("actor", "setbribed") if on => {
                self.persuaded.insert(h.form);
            }
            ("actor", "setintimidated") if on => {
                self.persuaded.insert(h.form);
            }
            _ => {}
        }
    }

    pub(crate) fn event_line(&mut self, e: String) {
        self.events.push(e);
    }

    /// Loads tools/re/quest_catalog.py --bindings output (shieldkin-gamedata catalog --bindings).
    pub fn load_bindings(&mut self, path: &str) -> Result<(), String> {
        let lines = read_lines(path).ok_or_else(|| format!("cannot open {path}"))?;
        let mut q: Option<u32> = None;
        for line in &lines {
            let mut t = Tok::new(line);
            let tag = t.word();
            if tag == "SM" {
                // the Story Manager tree (after the quests)
                let node = t.hex();
                let kind = t.word();
                let mut n = StoryNode { parent: t.hex(), previous: t.hex(), ..Default::default() };
                n.kind = kind.chars().next().unwrap_or('B');
                n.flags = t.int().unwrap_or(0);
                let event = t.word();
                n.event = if event == "-" { String::new() } else { event };
                n.max_concurrent = t.int().unwrap_or(0);
                n.num_quests = t.int().unwrap_or(0);
                self.story_nodes.insert(node, n);
                continue;
            }
            if tag == "SMC" || tag == "SMQ" {
                let node = t.hex();
                if tag == "SMC" {
                    let c = parse_condition(&mut t);
                    self.story_nodes.entry(node).or_default().conditions.push(c);
                } else {
                    let quest = t.hex();
                    let flags = t.int().unwrap_or(0);
                    self.story_nodes.entry(node).or_default().quests.push((quest, flags));
                }
                continue;
            }
            if tag == "Q" {
                let form = t.hex();
                let edid = t.word();
                self.bindings.entry(form).or_default().editor_id = edid;
                q = Some(form);
                continue;
            }
            let Some(qf) = q else { continue };
            let b = self.bindings.get_mut(&qf).unwrap();
            match tag.as_str() {
                "S" => b.scripts.push(t.word()),
                "P" => {
                    let (s, p) = (t.word(), t.word());
                    if let Some(v) = parse_value(&mut t) {
                        b.props.entry(lower(&s)).or_default().insert(lower(&p), v);
                    }
                }
                "F" => {
                    let stage = t.int().unwrap_or(0);
                    let (script, function) = (t.word(), t.word());
                    b.fragments.push(Fragment { stage, script, function });
                }
                "A" => {
                    let a: i32 = t.int().unwrap_or(0);
                    let s = t.word();
                    b.alias_scripts.entry(a).or_default().push(s);
                }
                "AP" => {
                    let a: i32 = t.int().unwrap_or(0);
                    let (s, p) = (t.word(), t.word());
                    if let Some(v) = parse_value(&mut t) {
                        b.alias_props.entry(a).or_default().entry(lower(&s)).or_default().insert(lower(&p), v);
                    }
                }
                "LL" => {
                    let a: i32 = t.int().unwrap_or(0);
                    b.forced_locations.insert(a, t.hex());
                }
                "LA" | "RR" => {
                    let a: i32 = t.int().unwrap_or(0);
                    let other: i32 = t.int().unwrap_or(0);
                    let f = t.hex();
                    if tag == "LA" {
                        b.from_alias.insert(a, (other, f));
                    } else {
                        b.location_refs.insert(a, (other, f));
                    }
                }
                "LK" => {
                    let a: i32 = t.int().unwrap_or(0);
                    b.location_aliases.insert(a);
                }
                "AL" => {
                    // (round 186) alias flags (FNAM, hex) and fill type
                    let a: i32 = t.int().unwrap_or(0);
                    let flags = t.hex();
                    b.alias_info.insert(a, (flags, t.word()));
                }
                "C" => {
                    let a: i32 = t.int().unwrap_or(0);
                    let c = parse_condition(&mut t);
                    b.conditions.entry(a).or_default().push(c);
                }
                "SC" => {
                    let c = parse_condition(&mut t);
                    b.start_conditions.push(c);
                }
                "SE" => b.start_event = t.word(),
                "E" => {
                    let a: i32 = t.int().unwrap_or(0);
                    let _event = t.word();
                    b.event_fills.insert(a, t.word());
                }
                "L" | "U" | "N" => {
                    let a: i32 = t.int().unwrap_or(0);
                    let form = t.hex();
                    let at: i32 = t.int().unwrap_or(-1); // N: alias base [create-at alias]
                    match tag.as_str() {
                        "L" => b.forced_refs.insert(a, form),
                        "U" => b.unique_actors.insert(a, form),
                        _ => b.creates.insert(a, form),
                    };
                    if tag == "N" && at >= 0 {
                        b.create_at.insert(a, at);
                        if t.next() == Some("in") && create_in_on() {
                            b.create_in.insert(a);
                        }
                    }
                }
                "X" => {
                    let a: i32 = t.int().unwrap_or(0);
                    let eq = t.hex();
                    let ea: i32 = t.int().unwrap_or(0);
                    b.externals.insert(a, (eq, ea));
                }
                "AK" => {
                    // the alias's package stack (ALPC), in order: what its actor runs first (sk-sim packages.rs select_engine_alias)
                    let a: i32 = t.int().unwrap_or(0);
                    let mut v = Vec::new();
                    loop {
                        let f = t.hex();
                        if f == 0 {
                            break;
                        }
                        v.push(f);
                    }
                    b.alias_packages.insert(a, v);
                }
                _ => {}
            }
        }
        // Children in sibling order: each names its previous sibling.
        self.story_children.clear();
        let mut by_parent: BTreeMap<u32, Vec<u32>> = BTreeMap::new();
        for (&id, n) in &self.story_nodes {
            by_parent.entry(if n.kind == 'E' { 0 } else { n.parent }).or_default().push(id);
        }
        for (parent, kids) in by_parent {
            let siblings: BTreeSet<u32> = kids.iter().copied().collect();
            let mut after: BTreeMap<u32, u32> = BTreeMap::new(); // previous -> node
            for &k in &kids {
                let prev = self.story_nodes[&k].previous;
                after.insert(if siblings.contains(&prev) { prev } else { 0 }, k);
            }
            let mut ordered: Vec<u32> = Vec::new();
            let mut cur = after.get(&0).copied();
            while let Some(next) = cur {
                if ordered.len() >= kids.len() {
                    break;
                }
                ordered.push(next);
                cur = after.get(ordered.last().unwrap()).copied();
            }
            for &k in &kids {
                // a broken chain: keep the rest in form order
                if !ordered.contains(&k) {
                    ordered.push(k);
                }
            }
            self.story_children.insert(parent, ordered);
        }
        Ok(())
    }

    /// Loads world_export.py output (and seeds globals with their starting values).
    /// Loads stages.txt (gamedata Catalog::stages_text).
    pub fn load_stages(&mut self, path: &str) -> Result<(), String> {
        let lines = read_lines(path).ok_or_else(|| format!("cannot open {path}"))?;
        let mut quest = 0u32;
        for line in &lines {
            let mut t = Tok::new(line);
            match t.word().as_str() {
                "Q" => quest = t.hex(),
                "U" => {
                    let stage: i32 = t.int().unwrap_or(0);
                    let e = self.startup_stage.entry(quest).or_insert(stage);
                    *e = (*e).min(stage);
                }
                "SD" => {
                    let stage: i32 = t.int().unwrap_or(0);
                    let e = self.shutdown_stage.entry(quest).or_insert(stage);
                    *e = (*e).min(stage);
                }
                "E" => {
                    let stage: i32 = t.int().unwrap_or(0);
                    self.stage_entries.entry((quest, stage)).or_default().push(Vec::new());
                }
                "C" => {
                    let (stage, entry): (i32, i32) = (t.int().unwrap_or(0), t.int().unwrap_or(0));
                    let mut c = parse_condition(&mut t);
                    let rest = t.word();
                    if let Some(v) = rest.strip_prefix("var=") {
                        c.var = lower(v);
                    }
                    if let Some(e) = self.stage_entries.get_mut(&(quest, stage)).and_then(|v| v.get_mut(entry as usize)) {
                        e.push(c);
                    }
                }
                "X" => {
                    let (_stage, entry): (i32, i32) = (t.int().unwrap_or(0), t.int().unwrap_or(0));
                    self.fragment_entry.insert((quest, lower(&t.word())), entry);
                }
                _ => {}
            }
        }
        Ok(())
    }

    /// The log entries of a stage whose conditions pass: the engine runs each one's fragment (MQ101's stage 250
    /// has an unconditioned entry and one per path chosen; stage 0 one per debug start). None: no entry
    /// data, so every fragment runs as before.
    fn stage_entries_passing(&mut self, quest: u32, stage: i32) -> Option<Vec<i32>> {
        let entries = self.stage_entries.get(&(quest, stage)).cloned()?;
        Some((0..entries.len()).filter(|&k| entries[k].is_empty() || self.evaluate(quest, &entries[k], PLAYER_REF)).map(|k| k as i32).collect())
    }

    /// (mq-run round 243) Whether `function`, a stage fragment of (quest, stage), is one the engine runs as the quest stands now: its
    /// log entry's conditions pass (`set_stage`'s rule, read against the scripts' variables as they are now). A fragment of no
    /// known entry, or a stage with no entry data, runs. MQ101 500: Fragment_152 (FactionPath 1, starts KeepScene5A) runs on
    /// Hadvar's path, Fragment_154 (FactionPath 2, KeepScene5B) on Ralof's.
    pub fn fragment_runs(&mut self, vm: &mut Vm, quest: u32, stage: i32, function: &str) -> bool {
        for (name, v) in vm.quest_vars(quest) {
            self.quest_vars.insert((quest, name), v);
        }
        let Some(passing) = self.stage_entries_passing(quest, stage) else { return true };
        self.fragment_entry.get(&(quest, lower(function))).is_none_or(|e| passing.contains(e))
    }

    /// `NX` lines (see tools/re/world_export.py) from a file of their own: the NPCs' level calc bounds and AI data, for a cache whose
    /// world.txt predates them. Lines for NPCs the world does not have are ignored.
    pub fn load_npc_ai(&mut self, path: &str) -> Result<(), String> {
        let lines = read_lines(path).ok_or_else(|| format!("cannot open {path}"))?;
        self.actor_facts = None;
        for line in &lines {
            let mut t = Tok::new(line);
            if t.word() != "NX" {
                continue;
            }
            let npc = parse_hex(&t.word());
            let v: Vec<i32> = (0..6).map(|_| t.int().unwrap_or(0)).collect();
            if let Some(n) = self.world.npcs.get_mut(&npc) {
                n.calc_min = v[0] as u16;
                n.calc_max = v[1] as u16;
                n.ai = Some([v[2] as u8, v[3] as u8, v[4] as u8, v[5] as u8]);
            }
        }
        Ok(())
    }

    pub fn load_world(&mut self, path: &str) -> Result<(), String> {
        // (r708) SK_WORLD_CACHE, the test runners' setting (worldcache.rs): the line loop's outcome from the cache when it has it
        self.load_world_with(path, super::worldcache::dir().as_deref().map(|d| (d, super::worldcache::MIN_BYTES)))
    }

    /// world.txt's lines into `w`; the NS lines' skills and the XE lines' enable pairs are returned, for `load_world_with` to apply
    /// once the loop is done.
    pub(crate) fn parse_world_lines(w: &mut WorldData, lines: &[String]) -> (BTreeMap<u32, [u8; 18]>, Vec<(u32, u32, bool)>) {
        let (types, refs) = (Rc::make_mut(&mut w.types), Rc::make_mut(&mut w.refs));
        let mut ns: BTreeMap<u32, [u8; 18]> = BTreeMap::new(); // (the NS lines come before their N line)
        let mut enable_pairs: Vec<(u32, u32, bool)> = Vec::new(); // (XE lines: added once the borrows above are done)
        for line in lines {
            let mut t = Tok::new(line);
            let tag = t.word();
            let a = t.word();
            let ha = parse_hex(&a);
            match tag.as_str() {
                "T" => {
                    types.insert(ha, t.word());
                }
                "R" => {
                    let (b, c) = (t.hex(), t.hex());
                    let r = refs.entry(ha).or_default();
                    r.base = b;
                    r.cell = c;
                    for k in 0..6 {
                        let Some(v) = t.float() else { break };
                        if k < 3 {
                            r.pos[k] = v;
                        } else {
                            r.rot[k - 3] = v;
                        }
                    }
                    while let Some(link) = t.next() {
                        let (k, target) = link.split_once(':').unwrap_or((link, ""));
                        r.links.push((parse_hex(k), parse_hex(target)));
                    }
                }
                "C" => {
                    let (b, c) = (t.hex(), t.hex());
                    let interior: i32 = t.int().unwrap_or(0);
                    let cell = Rc::make_mut(&mut w.cells).entry(ha).or_default();
                    *cell = CellData { location: b, world: c, interior: interior != 0, grid: None, persistent: false };
                    if let (Some(gx), Some(gy), Some(p)) = (t.int::<i32>(), t.int::<i32>(), t.int::<i32>()) {
                        cell.grid = Some((gx, gy));
                        cell.persistent = p != 0;
                        if interior == 0 && p == 0 {
                            w.exterior_cells.insert((c, gx, gy), b);
                        }
                    }
                }
                "L" => {
                    w.parent_location.insert(ha, t.hex());
                }
                "RT" => {
                    w.ref_types.insert(ha, csv(&t.word()));
                }
                "NF" => {
                    let list = t.word();
                    for tok in list.split(',').filter(|s| !s.is_empty()) {
                        let (f, r) = tok.split_once(':').unwrap_or((tok, "0"));
                        w.npc_factions.entry(ha).or_default().push((parse_hex(f), int_prefix(r).parse().unwrap_or(0)));
                    }
                }
                "K" => {
                    w.keywords.insert(ha, csv(&t.word()));
                }
                "N" => {
                    let level: i32 = t.int().unwrap_or(0);
                    let (race, crime) = (t.hex(), t.hex());
                    let flags: u32 = t.int().unwrap_or(0);
                    let voice = t.next().map_or(0, parse_hex); // voice/template: newer exports only
                    let tmpl = t.next().map_or(0, parse_hex);
                    let tmpl_flags: u32 = t.int().unwrap_or(0);
                    w.npcs.insert(ha, Npc { level, race, crime_faction: crime, flags, voice, tmpl, tmpl_flags, ..Npc::default() });
                }
                "NX" => {
                    // NX <npc> <calc min> <calc max> <aggression> <confidence> <energy> <morality>
                    let v: Vec<i32> = (0..6).map(|_| t.int().unwrap_or(0)).collect();
                    if let Some(n) = w.npcs.get_mut(&ha) {
                        n.calc_min = v[0] as u16;
                        n.calc_max = v[1] as u16;
                        n.ai = Some([v[2] as u8, v[3] as u8, v[4] as u8, v[5] as u8]);
                    }
                }
                "NS" => {
                    // NS <npc> <18 base skills> <18 skill offsets> (the detection export's NS lines carry `key=value` words instead)
                    let v: Vec<Option<u8>> = (0..18).map(|_| t.next().and_then(|x| x.parse::<u8>().ok())).collect();
                    if v.iter().all(|x| x.is_some()) {
                        ns.insert(ha, std::array::from_fn(|i| v[i].unwrap()));
                    }
                }
                "FV" => {
                    // FV <faction> <start> <end> <radius> <vendor list> <vendor chest> <location type> <location value>
                    let (start, end, radius): (u32, u32, u32) = (t.int().unwrap_or(0), t.int().unwrap_or(0), t.int().unwrap_or(0));
                    let (_list, chest) = (t.hex(), t.hex());
                    let (loc_type, loc_value): (i32, u32) = (t.int().unwrap_or(-1), t.hex());
                    let conds = w.vendors.remove(&ha).map(|v| v.conds).unwrap_or_default();
                    w.vendors.insert(ha, sk_sim::ai::conditions::Vendor { start: start as u16, end: end as u16, radius, chest, loc_type, loc_value, conds });
                }
                "FVC" => {
                    if let Some(it) = sk_sim::ai::conditions::Item::from_hex(&t.word()) {
                        w.vendors.entry(ha).or_default().conds.push(it);
                    }
                }
                "RS" => {
                    w.race_spells.insert(ha, csv(&t.word()));
                }
                "RC" => {
                    w.race_flags.insert(ha, t.int().unwrap_or(0));
                }
                "RL" => {
                    let b = t.hex();
                    let rank: i32 = t.int().unwrap_or(0);
                    let c = t.hex();
                    w.relationships.push(Relationship { a: ha, b, association: c, rank });
                }
                "AT" => {
                    let flags: u32 = t.int().unwrap_or(0);
                    w.associations.insert(ha, (flags, t.word()));
                }
                "FR" => {
                    let list = t.word();
                    for tok in list.split(',').filter(|s| !s.is_empty()) {
                        let (f, r) = tok.split_once(':').unwrap_or((tok, "0"));
                        w.faction_relations.entry(ha).or_default().push((parse_hex(f), int_prefix(r).parse().unwrap_or(0)));
                    }
                }
                "V" => {
                    w.values.insert(ha, t.int().unwrap_or(0));
                }
                "SP" => {
                    w.spells.insert(ha, csv(&t.word()));
                }
                "SQ" => {
                    w.scene_quests.insert(ha, t.hex());
                }
                "OW" => {
                    w.owners.insert(ha, t.hex());
                }
                "O" => {
                    let i: usize = int_prefix(&a).parse().unwrap_or(0);
                    if w.load_order.len() <= i {
                        w.load_order.resize(i + 1, String::new());
                    }
                    w.load_order[i] = t.word();
                }
                "F" => {
                    w.lists.insert(ha, csv(&t.word()));
                }
                "G" => {
                    w.globals.insert(ha, t.float().unwrap_or(0.0));
                }
                "XA" => w.activate_parents.entry(ha).or_default().push(t.hex()),
                "XE" => {
                    let parent: u32 = t.hex();
                    let flags: u32 = t.int().unwrap_or(0);
                    enable_pairs.push((ha, parent, flags & 1 != 0));
                }
                "D" => {
                    w.initially_disabled.insert(ha);
                }
                "LG" => {
                    // LG <ligh> <radius> <r> <g> <b> <flags> <fade> (tools/re/world_export.py)
                    let v: Vec<u32> = (0..5).map(|_| t.int::<i64>().unwrap_or(0) as u32).collect();
                    w.light_flags.insert(ha, v[4]);
                }
                "XP" => {
                    let v: Vec<f32> = (0..3).map(|_| t.float().unwrap_or(0.0)).collect();
                    let kind: i32 = t.int().unwrap_or(0);
                    let scale = t.float().unwrap_or(1.0);
                    if kind == 1 || kind == 2 {
                        w.primitives.insert(ha, ([v[0] * scale, v[1] * scale, v[2] * scale], kind == 2));
                    }
                }
                "S" => w.scripts.entry(ha).or_default().push(t.word()),
                "P" => {
                    let (b, c) = (t.word(), t.word());
                    if let Some(v) = parse_value(&mut t) {
                        w.props.entry(ha).or_default().entry(lower(&b)).or_default().insert(lower(&c), v);
                    }
                }
                _ => {}
            }
        }
        (ns, enable_pairs)
    }

    /// (r708) `load_world` with the world cache `cache` (its directory, and the smallest world.txt it keeps), or with none: the line
    /// loop as before.
    pub(crate) fn load_world_with(&mut self, path: &str, cache: Option<(&std::path::Path, u64)>) -> Result<(), String> {
        let (ns, enable_pairs) = match cache {
            Some((dir, min)) => self.world_lines_cached(path, dir, min)?,
            None => {
                let lines = read_lines(path).ok_or_else(|| format!("cannot open {path}"))?;
                Self::parse_world_lines(&mut self.world, &lines)
            }
        };
        self.actor_facts = None;
        for (&g, &v) in &self.world.globals {
            self.globals.entry(g).or_insert(v);
        }
        for (&r, rf) in self.world.refs.iter() {
            self.refs_by_base.entry(rf.base).or_default().push(r);
            if self.world.types.get(&r).is_some_and(|t| t == "ACHR") {
                self.placed_by_base.entry(rf.base).or_insert(r);
                self.actors.push(r);
            }
        }
        // (mq-run round 164, `SK_PLAYER_UNIQUE_ALIAS`, default on; 0 off) the Player base (NPC_ 00000007) has one actor, the
        // player (0x14), which no plugin places: an alias whose fill is "unique actor: Player" (ALUA 7, MQ203's Alias_Player 65)
        // held nothing on the server. A condition on it was refused (MQ203RemansWallScene phase 5's GetDistance(alias 65) < 1000 on
        // Esbern: the phase held with the party beside him, 260 refused) and its alias script heard none of the player's events.
        if std::env::var("SK_PLAYER_UNIQUE_ALIAS").map_or(true, |v| v != "0") {
            self.placed_by_base.entry(PLAYER_BASE).or_insert(PLAYER_REF);
        }
        for (&form, t) in self.world.types.iter() {
            if t == "LCTN" {
                self.locations.push(form);
            }
        }
        for (&r, rts) in &self.world.ref_types {
            for &rt in rts {
                self.refs_by_ref_type.entry(rt).or_default().push(r);
            }
        }
        for (&npc, fs) in &self.world.npc_factions {
            for &(f, rank) in fs {
                if rank >= 0 {
                    self.npcs_by_faction.entry(f).or_default().push(npc);
                }
            }
        }
        self.locate_persistent_refs();
        let ref_types: Vec<(u32, Vec<u32>)> = self.world.ref_types.iter().map(|(k, v)| (*k, v.clone())).collect();
        for (r, rts) in ref_types {
            // what a location's LCTN record lists: its references' roles
            let loc = self.editor_location(r);
            for rt in rts {
                if loc != 0 {
                    self.ref_types_in_location.insert((loc, rt));
                }
            }
        }
        self.voices = self.world.npcs.values().any(|n| n.voice != 0);
        for (npc, k) in ns {
            if let Some(n) = self.world.npcs.get_mut(&npc) {
                n.skills = Some(k);
            }
        }
        {
            let w = &self.world;
            let mut by_cell: BTreeMap<u32, Vec<u32>> = BTreeMap::new();
            for (r, rf) in w.refs.iter() {
                if w.scripts.contains_key(r) || w.scripts.contains_key(&rf.base) {
                    by_cell.entry(rf.cell).or_default().push(*r);
                }
            }
            self.world.cell_scripted = Rc::new(by_cell);
        }
        for (k, rel) in self.world.relationships.iter().enumerate() {
            self.relationships_of.entry(rel.a).or_default().push(k);
            self.relationships_of.entry(rel.b).or_default().push(k);
        }
        for (child, parent, opposite) in enable_pairs {
            self.world.add_enable_parent(child, parent, opposite);
        }
        let off: Vec<u32> = self.world.initially_disabled.iter().copied().collect();
        for f in off {
            self.start_disabled(f);
        }
        self.settle_enable_parents();
        Ok(())
    }

    /// (r708) The line loop through the world cache in `dir` (worldcache.rs): the entry made from exactly this file and parser, else the
    /// loop as before, its outcome then kept for the next load. A world.txt under `min` bytes, or a world not empty before, is parsed
    /// and not kept.
    fn world_lines_cached(&mut self, path: &str, dir: &std::path::Path, min: u64) -> Result<(BTreeMap<u32, [u8; 18]>, Vec<(u32, u32, bool)>), String> {
        use super::worldcache as wc;
        let bytes = std::fs::read(path).map_err(|_| format!("cannot open {path}"))?;
        let key = (bytes.len() as u64 >= min && wc::is_empty(&self.world)).then(|| wc::Key::of(path, &bytes));
        if let Some((world, ns, pairs)) = key.as_ref().and_then(|k| wc::get(dir, k)) {
            self.world = world;
            return Ok((ns, pairs));
        }
        let lines = lines_of(&bytes);
        drop(bytes);
        let out = Self::parse_world_lines(&mut self.world, &lines);
        drop(lines);
        if let Some(k) = key {
            wc::put(dir, &k, &self.world, &out.0, &out.1);
        }
        Ok(out)
    }

    /// The enabled state the engine gives a child when its parent's is `parent_on` (XESP: the same, or the opposite with flag 0x1).
    fn follows(parent_on: bool, opposite: bool) -> bool {
        parent_on != opposite
    }

    /// Whether a reference is enabled as the server has it: as a script left it, else as the plugin places it.
    pub fn is_enabled(&self, form: u32) -> bool {
        self.refs.get(&form).map_or(!self.world.initially_disabled.contains(&form), |s| s.enabled)
    }

    fn set_enabled_state(&mut self, form: u32, on: bool) {
        self.refs.entry(form).or_insert_with(|| RefState { enabled: on, ..Default::default() }).enabled = on;
    }

    /// (r1051) The enable-state parent that makes the engine refuse a script's Enable / Disable of `form` (`enable_parent_refuses_on`).
    pub fn enable_refused_by(&self, form: u32) -> Option<u32> {
        if !enable_parents_on() || !self.enable_parent_refuses {
            return None;
        }
        self.world.enable_parent.get(&form).map(|p| p.0)
    }

    /// (r1051) A script's Enable (`on`) or Disable of a child: refused with the engine's error, nothing changed, nothing told to a game.
    /// Disable of one already off returns before the engine's check: no error (+0x9E3F00).
    pub fn refuse_enable(&mut self, form: u32, on: bool) -> bool {
        let Some(parent) = self.enable_refused_by(form) else { return false };
        if on || self.is_enabled(form) {
            let what = if on { "enable" } else { "disable" };
            self.events.push(format!("refused {what} {} (enable parent {})", hex(form), hex(parent)));
            if self.native_errors.len() < 1000 {
                self.native_errors.push(format!("({}): cannot {what} an object with an enable state parent.", hex(form)));
            }
        }
        true
    }

    /// A reference's Enable or Disable carries its enable children (XESP) with it: each child takes the parent's new state (or the
    /// opposite, with the flag), and each of its own children follow in turn (a chain: Skyrim's are at most 4 deep). The rule is the
    /// engine's, decompiled (r1051, docs/re/ENABLE.md 3): in the parent's own call, whatever is loaded. A child already in that state is left as it
    /// is; one that changes gets the story's own `ObjectReference.Enable` / `Disable` command (with `commands`: routed to every game,
    /// replayed to a joiner, adopted by the server's fight as any story Enable) and an event line. A cycle is walked once. Work: the
    /// changed parent's subtree only. Returns the children that changed, in walk order.
    pub fn follow_enable_parent(&mut self, parent: u32, parent_on: bool, commands: bool) -> Vec<(u32, bool)> {
        let mut changed = Vec::new();
        if !enable_parents_on() || self.world.enable_children.is_empty() {
            return changed;
        }
        let mut seen: BTreeSet<u32> = BTreeSet::from([parent]);
        let mut todo: Vec<(u32, bool)> = vec![(parent, parent_on)];
        while let Some((p, on)) = todo.pop() {
            let Some(kids) = self.world.enable_children.get(&p).cloned() else { continue };
            for (kid, opposite) in kids {
                if !seen.insert(kid) {
                    continue; // (a cycle, or a reference reached twice: walked once)
                }
                let want = Self::follows(on, opposite);
                if self.is_enabled(kid) != want {
                    self.set_enabled_state(kid, want);
                    self.events.push(format!("{} {} (enable parent {}{})", if want { "enable" } else { "disable" }, hex(kid), hex(p), if opposite { ", opposite" } else { "" }));
                    if commands {
                        let native = if want { "ObjectReference.Enable" } else { "ObjectReference.Disable" };
                        self.commands.push(Command { native: native.into(), target: kid, alias: -1, args: vec![Value::boolean(false)], root: self.native_root.clone() });
                    }
                    changed.push((kid, want));
                }
                todo.push((kid, want));
            }
        }
        changed
    }

    /// The enable children's states at load (after the D lines and any restored script changes): a child whose parent is at the
    /// plugin's state is enabled only if its own flag and its parent both allow it (own && (parent on != opposite): geometry.py and
    /// sk-sim esm.rs `enabled_mask`, e.g. a Civil War garrison under a disabled marker); a child whose parent a script already changed
    /// (a restored stage's Enable) follows that change. (r1051, `enable_child_starts_on`: its parent alone says, as in the engine; 99 of the
    /// catalogue's 35766 children, flagged off under a parent that has them on, start on.) A child turned off here counts as starting disabled, so settling again (the
    /// --activate-parents file after world.txt) leaves it. State only (no command: each game's engine settles its own at load).
    /// Returns how many changed.
    pub fn settle_enable_parents(&mut self) -> usize {
        if !enable_parents_on() || self.world.enable_children.is_empty() {
            return 0;
        }
        // (from each chain's root down: a parent is settled before its children; a pure cycle has no root and keeps its states)
        let mut todo: Vec<u32> = self.world.enable_children.keys().copied().filter(|p| !self.world.enable_parent.contains_key(p)).collect();
        todo.reverse();
        let mut seen: BTreeSet<u32> = BTreeSet::new();
        let mut n = 0;
        let parent_alone = self.enable_child_starts;
        while let Some(p) = todo.pop() {
            if !seen.insert(p) {
                continue;
            }
            let Some(kids) = self.world.enable_children.get(&p).cloned() else { continue };
            let p_on = self.is_enabled(p);
            let p_changed = p_on == self.world.initially_disabled.contains(&p);
            for (kid, opposite) in kids {
                let want = Self::follows(p_on, opposite);
                let k_on = self.is_enabled(kid);
                if parent_alone && !p_changed {
                    if want {
                        self.world.initially_disabled.remove(&kid);
                    } else if !self.world.initially_disabled.contains(&kid) {
                        self.start_disabled(kid);
                    }
                    if k_on != want {
                        self.set_enabled_state(kid, want);
                        n += 1;
                    }
                } else if p_changed {
                    if k_on != want {
                        self.set_enabled_state(kid, want);
                        n += 1;
                    }
                } else if k_on && !want && k_on != self.world.initially_disabled.contains(&kid) {
                    self.start_disabled(kid);
                    self.set_enabled_state(kid, false);
                    n += 1;
                }
                todo.push(kid);
            }
        }
        n
    }

    /// Whether the server has `form` at another state than its start.
    fn off_its_start(&self, form: u32) -> bool {
        self.is_enabled(form) == self.world.initially_disabled.contains(&form)
    }

    /// (r1057, `record_child_follows_on`) After a runtime record's enables were set, the others at their start states: each child the record
    /// is silent on (not in `named`) whose parent is not at its start state takes that parent's state, or the opposite, from each
    /// chain's root down. One the record names keeps the record's value, and its own children go by it. State only (no command).
    /// Returns the children that changed.
    pub fn settle_record_children(&mut self, named: &BTreeSet<u32>) -> Vec<(u32, bool)> {
        let mut changed = Vec::new();
        if !enable_parents_on() || !self.record_child_follows {
            return changed;
        }
        let mut todo: Vec<u32> = self.world.enable_children.keys().copied().filter(|p| !self.world.enable_parent.contains_key(p)).collect();
        while let Some(p) = todo.pop() {
            let Some(kids) = self.world.enable_children.get(&p).cloned() else { continue };
            let (p_on, p_changed) = (self.is_enabled(p), self.off_its_start(p));
            for (kid, opposite) in kids {
                let want = Self::follows(p_on, opposite);
                if p_changed && !named.contains(&kid) && self.is_enabled(kid) != want {
                    self.set_enabled_state(kid, want);
                    changed.push((kid, want));
                }
                todo.push(kid);
            }
        }
        changed
    }

    /// (r1057, `record_child_follows_on`) The children at their start state that a record's reader would not leave there: their parent is
    /// not at its own, and they are not as it says. The engine's rule leaves none (a script's Enable of a child is refused); with that
    /// switch off, or a state set past the natives, there can be, and the record names them.
    pub fn unlike_their_parents(&self) -> Vec<(u32, bool)> {
        if !enable_parents_on() || !self.record_child_follows {
            return Vec::new();
        }
        let parents = self.refs.keys().filter(|p| self.off_its_start(**p)).filter_map(|p| Some((self.is_enabled(*p), self.world.enable_children.get(p)?)));
        parents.flat_map(|(on, kids)| kids.iter().map(move |&(k, opposite)| (k, Self::follows(on, opposite)))).filter(|&(k, want)| !self.off_its_start(k) && self.is_enabled(k) != want).map(|(k, want)| (k, !want)).collect()
    }

    /// A reference that starts disabled (world.txt / --activate-parents D lines): its state starts off, so every reader
    /// (IsEnabled, the trigger volumes, the shout walls) and every later write to another of its fields (a MoveTo, an item)
    /// keeps it off until a script enables it. (A bare `refs.entry(f).or_default()` would make it enabled.) Idempotent; a
    /// reference a script already touched keeps what the script left.
    pub fn start_disabled(&mut self, form: u32) {
        self.world.initially_disabled.insert(form);
        self.refs.entry(form).or_insert_with(|| RefState { enabled: false, ..Default::default() });
    }

    /// The Papyrus class for a form's record type ("ACHR" -> "Actor"), "" if unknown.
    pub fn class_of(&self, form: u32) -> String {
        if form == PLAYER_REF {
            return "Actor".into();
        }
        if let Some(c) = self.created.get(&form) {
            // a runtime reference: an actor if its base is an NPC
            return if self.world.types.get(&c.base).is_some_and(|t| t == "NPC_") { "Actor" } else { "ObjectReference" }.into();
        }
        let Some(t) = self.world.types.get(&form) else { return String::new() };
        class_of_type(t).to_string()
    }

    pub(crate) fn name(&self, quest: u32) -> String {
        match self.bindings.get(&quest) {
            Some(b) if b.editor_id != "-" => b.editor_id.clone(),
            _ => hex(quest),
        }
    }

    fn fill_kind(&mut self, kind: &str) {
        *self.fills_by_kind.entry(kind.to_string()).or_insert(0) += 1;
    }

    /// The reference a running quest's alias holds without asking: filled already, or one the engine fills at the quest's start
    /// (a forced reference, ALFR; a unique actor's one placed actor, ALUA). 0: none of those (a fill that needs its conditions asked).
    pub fn start_fill(&self, quest: u32, alias: i32) -> u32 {
        if let Some(&f) = self.quests.get(&quest).and_then(|q| q.fills.get(&alias)) {
            return f;
        }
        let Some(b) = self.bindings.get(&quest) else { return 0 };
        if let Some(&f) = b.forced_refs.get(&alias) {
            return f;
        }
        b.unique_actors.get(&alias).and_then(|u| self.placed_by_base.get(u)).copied().unwrap_or(0)
    }

    /// (round 237) A two-state activator's placed state (the scripts whose OnActivate flips one, `TWO_STATE`): Some(open) from the
    /// reference's own `isOpen`, else its base's, else the script's default (shut); None: not a two-state activator. storyact.rs's
    /// lever rules read the same.
    /// (round 508b) Whether an activation of `r` is the server's to resolve whole (host.rs `activate_ref`): an activator (ACTI base)
    /// that has activate children (XA lines). The engine's `ActivateRef` walks the children first whoever activates it
    /// (INTERACTION.md 3.1) and an activator's base `Activate` does nothing but the script event, so the server runs all of it: the
    /// children's flips become its facts, the activator's own OnActivate (a lever's pull animation) runs on its VM, and no game is
    /// told to Activate it (its engine would walk the children again on top of the facts). With `activate_children` off: never.
    pub fn server_activates(&self, r: u32) -> bool {
        if !self.activate_children || r == 0 {
            return false;
        }
        let w = &self.world;
        let Some(base) = w.refs.get(&r).map(|x| x.base) else { return false };
        match w.types.get(&base).map(String::as_str) {
            Some("ACTI") => w.activate_parents.values().any(|ps| ps.contains(&r)),
            Some("FURN") => self.furniture_levers && self.over_gates(r),
            _ => false,
        }
    }

    /// (r981) Two-state gates are all `r` activates. For a lever a body works as furniture (TrapLever on the FURN 00109A7D: Helgen keep's chains
    /// 00047CC0 and 00090A06) the engine's ActivateRef walks any reference's activate children; a player's press here walked an activator's only, so
    /// these gates were never moved by the server's run of it.
    pub fn over_gates(&self, r: u32) -> bool {
        let mut kids = self.world.activate_parents.iter().filter(|(_, ps)| ps.contains(&r)).map(|(&k, _)| k).peekable();
        kids.peek().is_some() && kids.all(|k| self.two_state_start(k).is_some())
    }

    /// (r612, `block_activation`) Whether `r`'s activation is blocked by a script's BlockActivation(true).
    pub fn activation_is_blocked(&self, r: u32) -> bool {
        self.block_activation && self.activation_blocked.contains(&r)
    }

    /// (r612, `script_activate_runs`) Whether a script's Activate on `r` is the server's to run (its OnActivate on the VM, no game's
    /// command): a placed activator (ACTI base) with scripts attached, none of them a trap's (`is_trap(script)`: extends TrapBase or
    /// TrapTriggerBase). Activators with children are `server_activates`' (checked before this).
    pub fn script_activate_runs_on(&self, r: u32, mut is_trap: impl FnMut(&str) -> bool) -> bool {
        if !self.script_activate_runs || r == 0 {
            return false;
        }
        let w = &self.world;
        let Some(base) = w.refs.get(&r).map(|x| x.base) else { return false };
        if w.types.get(&base).map(String::as_str) != Some("ACTI") {
            return false;
        }
        let names: Vec<&String> = [base, r].iter().flat_map(|f| w.scripts.get(f).map(Vec::as_slice).unwrap_or(&[])).collect();
        !names.is_empty() && !names.iter().any(|n| is_trap(n.as_str()))
    }

    pub fn two_state_start(&self, r: u32) -> Option<bool> {
        self.two_state_source_with(r, Self::placed_first()).map(|(_, open)| open)
    }

    /// Only a placement which changes the inherited script selection needs a
    /// named read when the runtime rebuilds its conditional variables.
    pub fn two_state_override(&self, r: u32) -> Option<(String, bool)> {
        if !Self::placed_first() {
            return None;
        }
        let chosen = self.two_state_source_with(r, true)?;
        (chosen != self.two_state_source_with(r, false)?).then(|| (chosen.0.to_string(), chosen.1))
    }

    fn placed_first() -> bool {
        // (12-14, Codex) 01e6d426: the placed bridge's custom script starts raised.
        // Its inherited default script is listed first and starts lowered.
        static PLACED_FIRST: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
        *PLACED_FIRST.get_or_init(|| !std::env::var("SK_ACT2_PLACED_FIRST").is_ok_and(|v| v == "0"))
    }

    fn two_state_source_with(&self, r: u32, placed_first: bool) -> Option<(&'static str, bool)> {
        let w = &self.world;
        let base = w.refs.get(&r).map_or(0, |x| x.base);
        let prop = |form, script: &str| w.props.get(&form)?.get(script)?.get("isopen").map(|v| v.truthy());
        let mut inherited = None;
        for form in [r, base] {
            for s in w.scripts.get(&form).map(Vec::as_slice).unwrap_or(&[]) {
                // (r1039: no lower-case copy of each script's name: asked of every placed reference of a region)
                if let Some(s) = TWO_STATE.iter().copied().find(|t| t.eq_ignore_ascii_case(s)) {
                    if let Some(open) = prop(r, s) {
                        return Some((s, open));
                    }
                    // A later script can have an explicit placement property. Only
                    // fall back to the first script's base after checking them all.
                    if inherited.is_none() {
                        let open = prop(base, s).unwrap_or(false);
                        inherited = Some((s, open));
                        if !placed_first {
                            return inherited;
                        }
                    }
                }
            }
        }
        inherited
    }

    /// (r985) Whether a set-up animation `event` on `r` changes nothing in any game: `r` is a two-state activator placed shut that nothing has
    /// moved (the server holds no fact of it, so no game was ever told another state), and `event` is its own shut animation. A game's copy
    /// loads with its graph in that very state: read from the archives' graphs of every model the masters'
    /// two-state activators use, the start state is the one the shut animation ends in wherever the graph knows it (r985 starts.jsonl). Once
    /// moved, even back to shut, the animation is sent as before: a game may have kept the other pose.
    pub fn set_up_changes_nothing(&self, r: u32, event: &str) -> bool {
        if !self.setup_shut_silent || self.two_state_start(r) != Some(false) || self.quest_vars.contains_key(&(r, "::isopen_var".to_string())) {
            return false;
        }
        let w = &self.world;
        let base = w.refs.get(&r).map_or(0, |x| x.base);
        // default2StateActivator's own default is "close"
        let shut = [r, base].iter().find_map(|f| w.props.get(f)?.iter().find(|(s, _)| TWO_STATE.contains(&s.as_str()))?.1.get("closeanim"));
        shut.map_or("close", |v| v.s.as_str()).eq_ignore_ascii_case(event)
    }

    /// (round 237) A two-state activator's `doOnce` (its reference's property, else its base's).
    pub fn two_state_do_once(&self, r: u32) -> bool {
        let w = &self.world;
        let base = w.refs.get(&r).map_or(0, |x| x.base);
        [r, base].iter().find_map(|f| w.props.get(f).and_then(|p| p.values().find_map(|q| q.get("doonce")))).is_some_and(|v| v.truthy())
    }

    /// The alias factions (`AF <quest> <alias> <faction>` lines: QUST ALFC, quest_catalog.py `--alias-factions`); returns how many.
    pub fn load_alias_factions(&mut self, text: &str) -> usize {
        let mut n = 0;
        for l in text.lines() {
            let mut w = l.split_whitespace();
            if w.next() != Some("AF") {
                continue;
            }
            let (Some(q), Some(a), Some(f)) = (w.next().map(parse_hex), w.next().and_then(|a| a.parse::<i32>().ok()), w.next().map(parse_hex)) else { continue };
            let v = self.alias_factions.entry(f).or_default();
            if !v.contains(&(q, a)) {
                v.push((q, a));
                self.alias_factions_by_quest.entry(q).or_default().push((a, f));
                n += 1;
            }
        }
        n
    }

    /// (mq-run round 429) The game's created-In aliases (`CI <quest> <alias> <base> <create-at alias>`, server-rs/data/created-in.txt):
    /// a line marks the loaded bindings' created alias as made In its create-at alias's inventory (`create_in`, as a bindings.txt
    /// `N .. in` line does) when the bindings have that very alias: the same base, created at the same alias. An old catalogue's `N`
    /// lines have no flag, so the server took every such item for one lying At its holder, in nobody's inventory
    /// (`container_of` None). Returns how many it marked. Nothing with SK_ALIAS_CREATE_IN=0, or with SK_CREATED_IN_TABLE=0 (the
    /// off-switch: the catalogue's own flags alone).
    pub fn load_created_in(&mut self, text: &str) -> usize {
        if !create_in_on() || std::env::var("SK_CREATED_IN_TABLE").is_ok_and(|v| v == "0") {
            return 0;
        }
        let mut n = 0;
        for l in text.lines() {
            let mut w = l.split_whitespace();
            if w.next() != Some("CI") {
                continue;
            }
            let (Some(q), Some(a), Some(base), Some(at)) =
                (w.next().map(parse_hex), w.next().and_then(|a| a.parse::<i32>().ok()), w.next().map(parse_hex), w.next().and_then(|a| a.parse::<i32>().ok()))
            else {
                continue;
            };
            let Some(b) = self.bindings.get_mut(&q) else { continue };
            if b.creates.get(&a) == Some(&base) && b.create_at.get(&a) == Some(&at) && b.create_in.insert(a) {
                n += 1;
            }
        }
        n
    }

    /// The references a faction's alias factions hold now: the fills of its running quests' aliases (a filled alias, or one the
    /// engine fills at the quest's start: forced, unique actor). The engine adds an alias's ALFC factions to the reference while it
    /// fills the alias (stand-in: rank 0, as the CK's alias factions; the exact walk in Actor's faction lookup is not decompiled).
    pub fn alias_faction_members(&self, f: u32) -> Vec<u32> {
        if !self.alias_factions_on {
            return Vec::new();
        }
        let mut out = Vec::new();
        for &(q, a) in self.alias_factions.get(&f).map(|v| v.as_slice()).unwrap_or(&[]) {
            if self.quests.get(&q).is_some_and(|s| s.running) {
                let r = self.start_fill(q, a);
                if r != 0 && !out.contains(&r) {
                    out.push(r);
                }
            }
        }
        out
    }

    /// Is `r` in faction `f` by an alias it fills (`alias_faction_members`)?
    /// (mq-run round 171: `alias_faction_members`' own walk, stopping at `r`, without building the list a fill's conditions built
    /// once per candidate: the same answer -- no list when the alias factions are off, and `r` is in it iff one of the faction's
    /// running aliases' `start_fill` is `r`)
    pub fn in_alias_faction(&self, r: u32, f: u32) -> bool {
        r != 0
            && self.alias_factions_on
            && self.alias_factions.get(&f).is_some_and(|v| v.iter().any(|&(q, a)| self.quests.get(&q).is_some_and(|s| s.running) && self.start_fill(q, a) == r))
    }

    /// The factions `r`'s aliases put it in.
    pub fn alias_factions_of(&self, r: u32) -> Vec<u32> {
        self.alias_factions.keys().copied().filter(|&f| self.in_alias_faction(r, f)).collect()
    }

    /// (r711) `alias_factions_of` for every reference at once: reference -> the factions its aliases put it in, ascending, as
    /// `alias_factions_of(r)` gives them (a reference missing here: none). One walk of the alias factions instead of one per
    /// reference: `Story::live_of_ref` asked `alias_factions_of` for each actor of every on-sight pass (serverfoes::standing,
    /// createdfoes), a walk of every faction's aliases each time: 31% of a leg replay's time (leg00_mq101, out/reports/r711).
    pub fn alias_factions_by_ref(&self) -> BTreeMap<u32, Vec<u32>> {
        let mut out: BTreeMap<u32, Vec<u32>> = BTreeMap::new();
        if !self.alias_factions_on {
            return out;
        }
        // (r1039) by the running quests that have such aliases, not by every alias of every faction (most are of quests that do not run); each
        // reference's factions put in order after (`alias_factions_of`'s: ascending, once each)
        for (&q, v) in self.alias_factions_by_quest.iter().filter(|(q, _)| self.quests.get(q).is_some_and(|s| s.running)) {
            for &(a, f) in v {
                let r = self.start_fill(q, a);
                if r != 0 {
                    out.entry(r).or_default().push(f);
                }
            }
        }
        for fs in out.values_mut() {
            fs.sort_unstable();
            fs.dedup();
        }
        out
    }

    /// The reference filling a quest alias (filled on first ask, a stand-in where nothing fills it).
    pub fn fill_pub(&mut self, quest: u32, alias: i32) -> u32 {
        self.fill(quest, alias)
    }

    /// (round 186) An alias the engine leaves empty when its fill finds nothing (`QuestBinding::empty_when_unfilled`), with the rule on.
    pub fn empty_when_unfilled(&self, quest: u32, alias: i32) -> bool {
        self.empty_optional_aliases && self.bindings.get(&quest).is_some_and(|b| b.empty_when_unfilled(alias))
    }

    pub(crate) fn fill(&mut self, quest: u32, alias: i32) -> u32 {
        if let Some(&f) = self.quests.entry(quest).or_default().fills.get(&alias) {
            return f;
        }
        if self.quests[&quest].unfillable.contains(&alias) && (!self.placeholder_fills || self.empty_when_unfilled(quest, alias)) {
            return 0; // already tried (a condition can ask once per candidate); an empty optional alias stays empty until forced
        }
        let _w = sk_sim::worklog::span("alias fill", || format!("{quest:08X} alias {alias}")); // (bench tick-cost: a measure)
        let mut r = 0u32;
        let mut kind = "unfilled";
        // (round 186) the fill read another alias that holds a stand-in (a location from a stand-in reference has none): the
        // server could not run it as the engine does, so it is not judged empty
        let mut from_stand_in = false;
        if let Some(qb) = self.bindings.get(&quest) {
            if let Some(&f) = qb.forced_refs.get(&alias) {
                r = f;
                kind = "forced";
            } else if let Some(&u) = qb.unique_actors.get(&alias) {
                if let Some(&p) = self.placed_by_base.get(&u) {
                    r = p;
                    kind = "unique actor";
                }
            } else if let Some(&(xq, xa)) = qb.externals.get(&alias) {
                if xq != quest {
                    // (guarded like the other fills that ask another alias: two quests whose aliases are each other's
                    // externals would otherwise recurse until the stack ends)
                    self.quests.get_mut(&quest).unwrap().fills.insert(alias, 0);
                    r = self.fill(xq, xa);
                    self.quests.get_mut(&quest).unwrap().fills.remove(&alias);
                    kind = "external";
                }
            } else if let Some(&l) = qb.forced_locations.get(&alias) {
                r = l;
                kind = "forced location";
            } else if let Some(&(ref_alias, keyword)) = qb.from_alias.get(&alias) {
                // The location of one of this quest's references, climbing to the one with the keyword.
                self.quests.get_mut(&quest).unwrap().fills.insert(alias, 0);
                let filled = self.fill(quest, ref_alias);
                from_stand_in |= self.placeholder_refs.contains(&filled);
                let mut loc = self.editor_location(filled);
                self.quests.get_mut(&quest).unwrap().fills.remove(&alias);
                let mut depth = 0;
                while depth < 16 && loc != 0 && keyword != 0 {
                    if self.world.keywords.get(&loc).is_some_and(|k| k.contains(&keyword)) {
                        break;
                    }
                    loc = self.world.parent_location.get(&loc).copied().unwrap_or(0);
                    depth += 1;
                }
                if loc != 0 {
                    r = loc;
                    kind = "alias location";
                }
            } else if let Some(&(loc_alias, ref_type)) = qb.location_refs.get(&alias) {
                // "<Location>'s <Ref Type>": a reference of that type inside the location alias's location.
                let conds = qb.conditions.get(&alias).cloned();
                self.quests.get_mut(&quest).unwrap().fills.insert(alias, 0);
                let loc = self.fill(quest, loc_alias);
                from_stand_in |= self.placeholder_refs.contains(&loc);
                self.quests.get_mut(&quest).unwrap().fills.remove(&alias);
                let candidates = self.refs_by_ref_type.get(&ref_type).cloned().unwrap_or_default();
                // (r467, SK_FILL_DISTINCT_LOCREFS, default on; 0: off) the engine's fill skips a reference another alias of the quest
                // already holds unless this alias allows reuse in the quest (ALFL 0x08), as `find_matching`'s `taken`. Before, MQ103's
                // RiverwoodGuard01-03 (55/57/58, one location's ref type) all took its first guard: one soldier in three aliases.
                let reuse = self.bindings.get(&quest).and_then(|b| b.alias_info.get(&alias)).is_some_and(|(f, _)| f & 0x08 != 0)
                    || std::env::var("SK_FILL_DISTINCT_LOCREFS").is_ok_and(|v| v == "0");
                let taken: BTreeSet<u32> = if reuse {
                    BTreeSet::new()
                } else {
                    self.quests.get(&quest).map(|q| q.fills.iter().filter(|(&al, &f)| al != alias && f != 0).map(|(_, &f)| f).collect()).unwrap_or_default()
                };
                let own = if fill_own_locrefs_on() { own_location_refs(loc, ref_type) } else { None };
                for c in candidates {
                    if r != 0 {
                        break;
                    }
                    if taken.contains(&c) {
                        continue;
                    }
                    if let Some(own) = own {
                        if !own.contains(&c) {
                            continue;
                        }
                    } else if loc != 0 {
                        let l = self.editor_location(c);
                        if !self.in_location(l, loc) {
                            continue;
                        }
                    }
                    if let Some(conds) = &conds {
                        if !self.evaluate(quest, conds, c) {
                            continue;
                        }
                    }
                    r = c;
                    kind = "location ref type";
                }
            } else if let Some(&base) = qb.creates.get(&alias) {
                let at_alias = qb.create_at.get(&alias).copied().filter(|&a| a != alias).unwrap_or(-1);
                r = self.take_kept_number(quest, alias).unwrap_or_else(|| {
                    let n = self.next_ref;
                    self.next_ref = self.next_ref.wrapping_add(1);
                    n
                });
                kind = "created";
                // placed at another alias's reference (ALCA), if the plugin says so
                self.created.insert(r, Created { base, at: 0, quest, at_alias });
                // (r1025) an actor whose alias is Initially Disabled is made disabled, whoever asks first
                if self.created_at_start && self.initially_off(quest, alias) && self.world.types.get(&base).is_some_and(|t| t == "NPC_") {
                    self.refs.entry(r).or_default().enabled = false;
                }
                let line = format!("create {} -> {} for {} alias {alias}", hex(base), hex(r), self.name(quest));
                self.event_line(line);
            }
        }
        if r == 0 {
            // find matching reference: the first candidate that passes the alias's conditions
            if let Some(conds) = self.bindings.get(&quest).and_then(|b| b.conditions.get(&alias)).cloned() {
                self.quests.get_mut(&quest).unwrap().fills.insert(alias, 0); // guards recursion
                r = self.find_matching(quest, alias, &conds);
                self.quests.get_mut(&quest).unwrap().fills.remove(&alias);
                if r != 0 {
                    kind = "conditions";
                }
            }
        }
        if r == 0 && self.placeholder_fills && !from_stand_in && self.empty_when_unfilled(quest, alias) {
            // (round 186) the engine's rule: an optional alias that fails to fill is empty, and the scripts' own guards
            // (`if Alias.GetReference()`) handle it; a stand-in made their calls on it None-call errors (DLC1VampireTurn's NewVampire1-5)
            self.empty_optional += 1;
            kind = "empty (optional)";
        } else if r == 0 && self.placeholder_fills {
            // location / near-alias / unmatched fills: still to do
            r = self.next_ref;
            self.next_ref = self.next_ref.wrapping_add(1);
            self.placeholders += 1;
            kind = "placeholder";
            self.placeholder_aliases.push((quest, alias));
            self.placeholder_refs.insert(r);
        }
        self.fill_kind(kind);
        let qs = self.quests.entry(quest).or_default();
        if r != 0 {
            qs.fills.insert(alias, r);
        } else {
            qs.unfillable.insert(alias);
        }
        r
    }

    /// Exterior persistent references are stored in their worldspace's persistent cell, which has no
    /// location; the game places them by position, in the grid cell (4096 units square) they stand in.
    /// Exports without cell grids: a cell whose references all stand in one square is that square's cell.
    fn locate_persistent_refs(&mut self) {
        const CELL: f32 = 4096.0;
        let square = |r: &Ref| ((r.pos[0] / CELL).floor() as i32, (r.pos[1] / CELL).floor() as i32);
        let mut seen: BTreeMap<u32, BTreeMap<(i32, i32), u32>> = BTreeMap::new();
        let have_grids = self.world.cells.values().any(|c| c.grid.is_some());
        if !have_grids {
            for r in self.world.refs.values() {
                if let Some(c) = self.world.cells.get(&r.cell) {
                    if !c.interior && c.world != 0 {
                        *seen.entry(r.cell).or_default().entry(square(r)).or_insert(0) += 1;
                    }
                }
            }
        }
        let mut by_grid: BTreeMap<(u32, i32, i32), (u32, u32)> = BTreeMap::new(); // -> (cell, weight)
        let mut grid_cells: BTreeSet<u32> = BTreeSet::new();
        for (&id, c) in self.world.cells.iter() {
            if c.interior || c.world == 0 || c.persistent {
                continue;
            }
            let g;
            let mut weight = 1u32;
            if let Some(gr) = c.grid {
                g = gr;
            } else {
                let Some(s) = seen.get(&id) else { continue };
                let (mut total, mut best, mut bg) = (0u32, 0u32, (0, 0));
                for (&sq, &n) in s {
                    total += n;
                    if n > best {
                        best = n;
                        bg = sq;
                    }
                }
                if best * 10 < total * 9 {
                    continue; // spread over many squares: a persistent cell
                }
                g = bg;
                weight = best;
            }
            grid_cells.insert(id);
            let slot = by_grid.entry((c.world, g.0, g.1)).or_insert((0, 0));
            if weight > slot.1 {
                *slot = (id, weight);
            }
        }
        for (&id, r) in self.world.refs.iter() {
            let Some(c) = self.world.cells.get(&r.cell) else { continue };
            if c.interior || c.world == 0 || c.location != 0 || grid_cells.contains(&r.cell) {
                continue;
            }
            let (gx, gy) = square(r);
            let Some(&(cell, _)) = by_grid.get(&(c.world, gx, gy)) else { continue };
            let loc = self.world.cells.get(&cell).map_or(0, |c| c.location);
            if loc != 0 {
                self.persistent_location.insert(id, loc);
            }
        }
    }

    /// Where the server knows the reference is: (its space -- the worldspace of an exterior cell, an interior cell itself --,
    /// position); where it moved it (`ref_pos` / `ref_cell`), else where it was placed. None: not a placed reference.
    pub fn ref_place(&self, r: u32) -> Option<(u32, [f32; 3])> {
        let placed = self.world.refs.get(&r);
        // (r627, `created_place`) a created reference: where it stands, else where it was made
        if placed.is_none() && self.created_place && self.created.contains_key(&r) {
            return self.created_place(r);
        }
        let pos = self.ref_pos.get(&r).copied().or(placed.map(|x| x.pos))?;
        let cell = self.ref_cell.get(&r).copied().or(placed.map(|x| x.cell))?;
        let space = self.world.cells.get(&cell).map_or(cell, |c| if c.interior || c.world == 0 { cell } else { c.world });
        Some((space, pos))
    }

    /// (mq-run round 176) The cells the story's player is in: the player is the party (the GetInSameCell rule), so every member's cell
    /// (an interior is its own space; an exterior member's is the cell at its grid square), and the cell a place set for the player
    /// (`ref_cell`: main.rs `player_place`, the last mover's; the dialogue lab's). A condition on where the player is holds when it
    /// holds for one of them. Empty: the server does not know where any player is.
    pub fn player_cells(&self) -> Vec<u32> {
        let mut v: Vec<u32> = self.party.iter().map(|&(sp, p)| self.cell_at(sp, p).unwrap_or(sp)).collect(); // (a space the export lacks: an interior cell)
        v.extend(self.ref_cell.get(&PLAYER_REF).copied());
        v.sort_unstable();
        v.dedup();
        v
    }

    /// (r669) Each party member's location (host.rs `location_at` of its space and position), in the party's order.
    pub fn party_locations(&self) -> Vec<u32> {
        self.party.iter().map(|&(sp, p)| super::host::location_at(self, sp, p)).collect()
    }

    /// (mq-run round 176) The cells a condition's subject is in: the player's are the party's (`player_cells`), any other reference's
    /// the one the server moved it to (`ref_cell`), else its placement's. Empty: unknown.
    fn subject_cells(&self, s: u32) -> Vec<u32> {
        if s == PLAYER_REF {
            return self.player_cells();
        }
        self.ref_cell.get(&s).copied().or_else(|| self.world.refs.get(&s).map(|r| r.cell)).into_iter().collect()
    }

    /// HasLoaded3D on an NPC, the server's answer for the party (mq-run round 84): the engine has an actor's 3D when it is enabled and
    /// its cell is attached in some player's game -- an interior a party member is in, or an exterior cell within the loaded grid
    /// (uGridsToLoad 5: two cells each way) of a party member in the same worldspace. The server's `Player` is the party (the
    /// GetInSameCell rule), so one member near is enough. None when the server does not know where it is (refused, as before).
    /// MQ203RiverwoodScene 00037BDF phase 0 ends on HasLoaded3D(Esbern) with GetInSameCell(Delphine / Esbern): the refused item held
    /// the phase with the whole party in the Sleeping Giant beside both (leg 9 and its probe, 18c47636, batch-1128-2207).
    pub fn npc_loaded_3d(&self, r: u32) -> Option<bool> {
        if self.refs.get(&r).is_some_and(|st| !st.enabled) {
            return Some(false);
        }
        self.in_loaded_cell(r)
    }

    /// (r1190, SK_UNLOADED_BY_BODY) `npc_loaded_3d` for MoveToIfUnloaded: by its body's place while the server walks it.
    pub fn body_loaded_3d(&self, r: u32) -> Option<bool> {
        let walks = |b: &&WalkBody| self.unloaded_by_body && self.refs.get(&r).is_none_or(|st| st.enabled) && b.story == self.ref_place(r);
        match self.walk_bodies.get(&r).filter(walks) {
            Some(b) => Some(self.place_attached(b.body.0, b.body.1)),
            None => self.npc_loaded_3d(r),
        }
    }

    /// (mq-run round 152) Whether reference `r`'s cell is attached in some player's game (`npc_loaded_3d`'s rule, whatever its
    /// enabled state): an interior a party member is in, or within the loaded grid of one. False when the server has no place for it.
    pub fn party_near(&self, r: u32) -> bool {
        self.in_loaded_cell(r).unwrap_or(false)
    }

    /// (r633) Whether a party member sees `target`: the server's line-of-sight rule (host.rs `los_tick`, an APPROXIMATION: no view
    /// frustum, no occlusion ray): the target where the server has it (`ref_place`) in a member's space, in an interior within
    /// `host::LOS_RANGE`, in a worldspace inside the 5 x 5 square of cells the member's game loads. The story's player is the party,
    /// so one member seeing it is the player seeing it. None: the server has no place for the target.
    pub fn party_sees(&self, target: u32) -> Option<bool> {
        let (space, at) = self.ref_place(target)?;
        let interior = self.world.cells.get(&space).is_some_and(|c| c.interior || c.world == 0);
        let d = |p: [f32; 3]| ((p[0] - at[0]).powi(2) + (p[1] - at[1]).powi(2) + (p[2] - at[2]).powi(2)).sqrt();
        Some(self.party.iter().any(|&(s, p)| s == space && if interior { d(p) <= super::host::LOS_RANGE } else { super::host::in_loaded_square(p, at) }))
    }

    /// (r633) ObjectReference.GetDistance as the server knows it: with the player on one side, the nearest party member in the other
    /// reference's space (the story's player is the party: the conditions' rule, `distance_sq` below); between two references, where
    /// the server has each (`ref_place`). Another space: f32::MAX (the engine's "far"; the conditions' answer). None: the server
    /// knows no place (no party yet, a reference it cannot place): the caller keeps the old answer.
    pub fn script_distance(&self, a: u32, b: u32) -> Option<f32> {
        let d = |p: [f32; 3], q: [f32; 3]| ((p[0] - q[0]).powi(2) + (p[1] - q[1]).powi(2) + (p[2] - q[2]).powi(2)).sqrt();
        match (a == PLAYER_REF, b == PLAYER_REF) {
            (true, true) => Some(0.0),
            (false, false) => {
                let ((sa, pa), (sb, pb)) = (self.ref_place(a)?, self.ref_place(b)?);
                Some(if sa == sb { d(pa, pb) } else { f32::MAX })
            }
            _ => {
                if self.party.is_empty() {
                    return None;
                }
                let (s, q) = self.ref_place(if a == PLAYER_REF { b } else { a })?;
                Some(self.party.iter().filter(|(ps, _)| *ps == s).map(|(_, p)| d(*p, q)).fold(f32::MAX, f32::min))
            }
        }
    }

    fn in_loaded_cell(&self, r: u32) -> Option<bool> {
        let (space, pos) = self.ref_place(r)?;
        Some(self.place_attached(space, pos))
    }

    /// (r768) Whether a place (`space`: an interior cell or a worldspace) is in a cell attached in some player's game, `in_loaded_cell`'s
    /// rule for a place: an interior a party member is in, or an exterior cell within the loaded grid (uGridsToLoad 5: two 4096-unit cells
    /// each way) of a party member in the same worldspace. False with no party.
    pub fn place_attached(&self, space: u32, pos: [f32; 3]) -> bool {
        let interior = self.world.cells.get(&space).is_some_and(|c| c.interior || c.world == 0);
        let grid = |p: &[f32; 3]| ((p[0] / 4096.0).floor() as i32, (p[1] / 4096.0).floor() as i32);
        let (gx, gy) = grid(&pos);
        self.party.iter().any(|(sp, p)| {
            *sp == space && (interior || {
                let (px, py) = grid(p);
                (px - gx).abs() <= 2 && (py - gy).abs() <= 2
            })
        })
    }

    /// (r768, `trig_loaded_only`, SK_TRIG_LOADED_ONLY) Whether the story's trigger volumes test a body the server moves at this place:
    /// only in a cell a player's game has loaded (`place_attached`); with the switch off, everywhere (as before).
    pub fn trig_tests_body(&self, space: u32, pos: [f32; 3]) -> bool {
        !self.trig_loaded_only || self.place_attached(space, pos)
    }

    /// A runtime reference a quest's created alias made (ALCO, "Create reference to object"): (its quest, the alias, its base), when
    /// the base is an actor (NPC_). None for any other reference. Each game's engine makes its own copy of such an actor (its own
    /// FF-range form): no game has the server's (mq-run round 37, MQ101's trophy room prisoners, aliases 152 / 170).
    /// (mq-run round 128) A runtime reference a quest's created alias made, whatever its base: (its quest, the alias, its base). MQ303's
    /// Alias_PortalStaff (5, created from 0004DE5B at alias 13, then AddItem'd to Nahkriin by 200's fragment).
    /// (mq-run round 173) The reference whose inventory a created alias's item was made In (ALCA "In": MQ103's Dragonstone in the
    /// barrow's boss, alias 52, by location ref type 000130F7): its create-at alias's fill. None for an item made At a reference, a
    /// placed one, or one whose container no fill names.
    pub fn container_of(&mut self, r: u32) -> Option<u32> {
        let held = self.refs.iter().find(|(_, st)| st.items.get(&r).is_some_and(|&n| n > 0)).map(|(&h, _)| h);
        self.container_given(r, held)
    }

    /// (r1039) Whose inventory each created reference is in by a script's AddItem (the lowest holder, as `container_of` finds it): one walk of
    /// the references for a pass over many items (`container_given`), not one an item.
    pub fn created_holders(&self) -> BTreeMap<u32, u32> {
        let mut out = BTreeMap::new();
        for (&h, st) in self.refs.iter().filter(|(_, st)| !st.items.is_empty()) {
            for (&i, _) in st.items.iter().filter(|(i, &n)| n > 0 && self.created.contains_key(i)) {
                out.entry(i).or_insert(h);
            }
        }
        out
    }

    /// `container_of` with the inventory a script put `r` in given (`held`: `created_holders`).
    pub fn container_given(&mut self, r: u32, held: Option<u32>) -> Option<u32> {
        let (quest, alias, _) = self.created_ref(r)?;
        // (mq-run round 176) a script's AddItem of the reference moved it into that inventory (the engine's AddItem of a reference):
        // MQ303's staff is made In alias 13 (an X marker), then 200's Fragment_18 AddItems it to Nahkriin, whose body is looted
        if held.is_some() {
            return held;
        }
        if !self.bindings.get(&quest)?.create_in.contains(&alias) {
            return None;
        }
        let c = self.placed_at(r);
        (c != 0 && !self.placeholder_refs.contains(&c)).then_some(c)
    }

    /// (mq-run round 173) The engine makes a quest's created aliases (ALCO) when the quest starts; the model made one only when a
    /// script first asked for it, so an item alias with a script of its own (MQ103's Dragonstone, defaultSetStageAliasScript
    /// OnContainerChanged -> 180) that no script asks for never existed and no take could reach it. Fills the running quests' scripted
    /// created item aliases (not actors: those are the games' spawns, `Story::created_actor_bases`), once each. Returns how many.
    pub fn fill_created_items(&mut self) -> usize {
        if !create_in_on() {
            return 0;
        }
        let want: Vec<(u32, i32)> = self
            .quests
            .iter()
            .filter(|(_, qs)| qs.running)
            .filter_map(|(&q, qs)| self.bindings.get(&q).map(|b| (q, qs, b)))
            .flat_map(|(q, qs, b)| {
                let types = &self.world.types;
                b.creates
                    .iter()
                    .filter(move |(a, base)| {
                        b.alias_scripts.contains_key(a)
                            && !qs.fills.contains_key(a)
                            && !qs.unfillable.contains(a)
                            && !matches!(types.get(base).map(String::as_str), Some("NPC_") | Some("LVLN"))
                    })
                    .map(move |(&a, _)| (q, a))
            })
            .collect();
        let stand = std::mem::replace(&mut self.placeholder_fills, false);
        for &(q, a) in &want {
            let r = self.fill(q, a);
            // (made In another alias's reference: that alias is filled with it, as the engine fills it first)
            if r != 0 && self.bindings.get(&q).is_some_and(|b| b.create_in.contains(&a)) {
                self.container_of(r);
            }
        }
        self.placeholder_fills = stand;
        want.len()
    }

    /// (bench world-encounters, 12-23, `sm_created_actors`, SK_SM_CREATED_ACTORS) The created actor aliases of `quest` (ALCO with an NPC_ base, made At another
    /// alias: ALCA without the In flag), made now, as the quest starts: each stands at its create-at alias's reference
    /// (`created_place`), is the model's own FD reference (`created_actor`) and so is the server's to run (story.rs
    /// `created_standing`, createdfoes.rs). One is made only when its create-at alias fills with a real reference by the fill the
    /// server already runs (no stand-in): a marker alias that finds nothing (the trigger has no marker of the wanted type) leaves its
    /// actors unmade, as before. An alias with Initially Disabled (FNAM 0x8000, when the catalogue has `AL` lines) starts disabled.
    /// Returns how many it made.
    ///
    /// STAND-INS (docs/re/ has no decompiled alias-fill section; these are not the engine's read rule):
    /// - "made at the quest's start": round 173's rule for created items (`fill_created_items`), taken for actors too;
    /// - the order: the create-at aliases fill in ascending alias id, then the actors in ascending alias id (the record's own alias
    ///   order is not in bindings.txt); with two markers that pass the same conditions, which alias takes which is this order's;
    /// - the marker alias itself: a Near Alias fill (ALNA / ALNT are not in bindings.txt) is run as a find-matching over its own
    ///   conditions (IsLinkedTo the trigger alias, HasRefType), first match in the candidates' order.
    ///
    /// Not made here: a leveled base (LVLN: the pick is the level roll's), an alias made In another's inventory, an alias with no
    /// create-at alias: those stay made on first ask (r1025's count of the shared catalogue's 565 created actor aliases: one leveled base,
    /// CR01's alias 3, whose pick is not made here; none made In an inventory; none with no create-at alias). So does, with
    /// SK_CREATED_AT_START=0, every created actor of a quest started any other way than by the Story Manager.
    pub fn create_start_actors(&mut self, quest: u32) -> usize {
        let Some(b) = self.bindings.get(&quest) else { return 0 };
        let types = &self.world.types;
        let want: Vec<(i32, i32, bool)> = b
            .creates
            .iter()
            .filter(|(a, base)| types.get(base).is_some_and(|t| t == "NPC_") && !b.create_in.contains(a))
            .filter_map(|(&a, _)| {
                let at = b.create_at.get(&a).copied().filter(|&at| at >= 0 && at != a)?;
                Some((a, at, b.alias_info.get(&a).is_some_and(|(f, _)| f & ALIAS_INITIALLY_DISABLED != 0)))
            })
            .collect();
        if want.is_empty() {
            return 0;
        }
        let markers: BTreeSet<i32> = want.iter().map(|w| w.1).collect();
        let stand = std::mem::replace(&mut self.placeholder_fills, false);
        let mut real: BTreeSet<i32> = BTreeSet::new();
        for at in markers {
            let m = self.fill(quest, at);
            if m != 0 && !self.placeholder_refs.contains(&m) {
                real.insert(at);
            }
        }
        let mut n = 0;
        for (a, at, off) in want {
            if !real.contains(&at) || self.quests.get(&quest).is_some_and(|q| q.fills.contains_key(&a)) {
                continue;
            }
            let r = self.fill(quest, a);
            if r != 0 {
                if off {
                    self.refs.entry(r).or_default().enabled = false;
                }
                n += 1;
            }
        }
        self.placeholder_fills = stand;
        n
    }

    /// (r989, SK_SM_MATCH_FILLS) `quest`'s find-matching aliases (fill "conditions") nobody has asked for yet, filled now in ascending
    /// alias order: the encounter's created actors walk to them. One that matches nothing is left unasked, as before (a script that asks
    /// later gets what it got), and said: the engine would not have started a quest whose non-optional alias fills with nothing. One
    /// "in loaded area" is left too (the server's candidates do not know what a game has loaded). Returns how many it filled.
    pub fn fill_start_matches(&mut self, quest: u32) -> usize {
        let Some(b) = self.bindings.get(&quest) else { return 0 };
        let want: Vec<i32> = b.alias_info.iter().filter(|(_, (flags, fill))| fill == "conditions" && flags & ALIAS_IN_LOADED_AREA == 0).map(|(&a, _)| a).collect();
        let stand = std::mem::replace(&mut self.placeholder_fills, false);
        self.locate_by_grid = true;
        let mut n = 0;
        for a in want {
            if self.quests.get(&quest).is_some_and(|q| q.fills.contains_key(&a) || q.unfillable.contains(&a)) {
                continue;
            }
            let r = self.fill(quest, a);
            if r != 0 {
                n += 1;
            } else {
                self.quests.entry(quest).or_default().unfillable.remove(&a);
                let conds = self.bindings.get(&quest).and_then(|b| b.conditions.get(&a)).cloned().unwrap_or_default();
                let mut from = Vec::new();
                for c in &conds {
                    if self.names(c, &mut from) {
                        break;
                    }
                }
                let pass: Vec<String> = conds.iter().map(|c| format!("{}: {}", c.func, from.iter().filter(|&&r| self.evaluate(quest, std::slice::from_ref(c), r)).count())).collect();
                let line = format!("{} alias {a}: no reference matches its conditions at the quest's start (of {} candidates, by condition alone: {})", self.name(quest), from.len(), pass.join(", "));
                self.event_line(line);
            }
        }
        self.locate_by_grid = false;
        self.placeholder_fills = stand;
        n
    }

    /// (r1025) Whether `alias` of `quest` is Initially Disabled (FNAM 0x8000; false when the catalogue has no `AL` line for it).
    pub fn initially_off(&self, quest: u32, alias: i32) -> bool {
        self.bindings.get(&quest).and_then(|b| b.alias_info.get(&alias)).is_some_and(|(f, _)| f & ALIAS_INITIALLY_DISABLED != 0)
    }

    /// (r1025) A test's: the next run-time reference is `n` numbers on, as in a run that made others first.
    pub fn skip_run_time_numbers(&mut self, n: u32) {
        self.next_ref += n;
    }

    /// (r1037, SK_CREATED_KEEPS_NUMBER) Before a restore fills any alias: `made` is the record's (number, quest, alias) of each character the
    /// quests had created, `above` the highest run-time number the campaign's files name. Each such alias takes its character's number again
    /// (`take_kept_number`, `renumber_kept`), and everything else made from now on is numbered above them all: a fact, a script variable or a
    /// timer of the run before never names a new thing.
    pub fn keep_numbers(&mut self, made: &[(u32, u32, i32)], above: u32) {
        let top = made.iter().map(|m| m.0).chain([above]).max().unwrap_or(0);
        self.next_ref = self.next_ref.max(top.saturating_add(1));
        self.kept_numbers = made.iter().filter(|m| !self.created.contains_key(&m.0) && !self.placeholder_refs.contains(&m.0)).map(|&(r, q, a)| ((q, a), r)).collect();
    }

    /// (r1037) The restore is over: an alias filled from now on gets a new character, with a new number.
    pub fn end_kept_numbers(&mut self) {
        self.kept_numbers.clear();
    }

    /// (r1037) The record's number for the character `alias` of `quest` is filled with, unless an alias holds that number already. A quest
    /// the restore stops and starts again gives its character the number again, with nothing of the first one's state.
    fn take_kept_number(&mut self, quest: u32, alias: i32) -> Option<u32> {
        let r = *self.kept_numbers.get(&(quest, alias))?;
        if self.quests.values().any(|q| q.fills.values().any(|&f| f == r)) {
            return None;
        }
        (self.refs.remove(&r), self.ref_cell.remove(&r), self.ref_pos.remove(&r));
        Some(r)
    }

    /// (r1037) After the restore's re-read: a character a fragment placed and forced into its alias (PlaceAtMe, ForceRefTo: MQ301's soldiers)
    /// was numbered before anyone knew whose it is. Each takes the record's number, wherever this model, the scripts and `r` name it; whoever
    /// has that number now takes the other.
    fn renumber_kept(&mut self, vm: &mut Vm, r: &mut FragmentReread) {
        let kept: Vec<((u32, i32), u32)> = self.kept_numbers.iter().map(|(&k, &n)| (k, n)).collect();
        for ((quest, alias), old) in kept {
            let now = self.quests.get(&quest).filter(|q| q.running).and_then(|q| q.fills.get(&alias)).copied().unwrap_or(0);
            if now == old || self.runtime_alias_actor(now) != Some((quest, alias)) {
                continue;
            }
            let to = |x: u32| if x == now { old } else if x == old { now } else { x };
            fn keys<V>(m: &mut BTreeMap<u32, V>, (a, b): (u32, u32)) {
                let (x, y) = (m.remove(&a), m.remove(&b));
                m.extend(x.map(|v| (b, v)));
                m.extend(y.map(|v| (a, v)));
            }
            let two = (now, old);
            keys(&mut self.created, two);
            keys(&mut self.refs, two);
            keys(&mut self.ref_cell, two);
            keys(&mut self.ref_pos, two);
            keys(&mut self.picked, two);
            for c in self.created.values_mut() {
                c.at = to(c.at);
            }
            for s in self.refs.values_mut().filter(|s| s.relationships.contains_key(&now) || s.relationships.contains_key(&old)) {
                keys(&mut s.relationships, two);
            }
            for f in self.quests.values_mut().flat_map(|q| q.fills.values_mut()) {
                *f = to(*f);
            }
            self.summoned = self.summoned.iter().map(|&x| to(x)).collect();
            for t in self.timers.iter_mut().chain(r.timers.iter_mut()) {
                t.h.form = to(t.h.form);
            }
            r.combats.iter_mut().for_each(|c| c.0 = to(c.0));
            r.pairs.iter_mut().for_each(|c| (c.0, c.1) = (to(c.0), to(c.1)));
            r.restraints.iter_mut().for_each(|c| c.0 = to(c.0));
            vm.swap_refs(now, old);
            self.touch_live();
            r.lines.push(format!("restore: {} alias {alias}: {} is {} again, the record's number (SK_CREATED_KEEPS_NUMBER)", self.name(quest), hex(now), hex(old)));
        }
    }

    /// (r1025, SK_CREATED_AT_START) The created actors the running quests' created aliases hold now, ascending reference.
    pub fn created_alias_actors(&self) -> BTreeSet<u32> {
        self.quests.iter().filter(|(_, q)| q.running).flat_map(|(_, q)| q.fills.values().copied()).filter(|&r| self.created_actor(r).is_some()).collect()
    }

    /// (r1025, SK_CREATED_AT_START) After a restore: the created actors a running quest still lacks (its create-at alias found nobody when the
    /// restore set its first stage, and the saved world has filled it since). Those made already stay. Returns how many it made.
    pub fn create_missing_actors(&mut self) -> usize {
        if !self.created_at_start {
            return 0;
        }
        let running: Vec<u32> = self.quests.iter().filter(|(_, q)| q.running).map(|(&q, _)| q).collect();
        running.into_iter().map(|q| self.create_start_actors(q)).sum()
    }

    /// (r1025) Where the server has each of `cast` and whether it is dead: what a re-read fragment's MoveTo and Kill change of them.
    fn cast_state(&self, cast: &BTreeSet<u32>) -> Vec<(u32, Option<u32>, Option<[f32; 3]>, bool)> {
        cast.iter().map(|&r| (r, self.ref_cell.get(&r).copied(), self.ref_pos.get(&r).copied(), self.refs.get(&r).is_some_and(|x| x.dead))).collect()
    }

    /// (r1025) Puts `cast_state`'s answer on the model; the references it changed.
    fn set_cast_state(&mut self, state: &[(u32, Option<u32>, Option<[f32; 3]>, bool)]) -> Vec<u32> {
        let mut out = Vec::new();
        for &(r, cell, pos, dead) in state {
            if (self.ref_cell.get(&r).copied(), self.ref_pos.get(&r).copied(), self.refs.get(&r).is_some_and(|x| x.dead)) == (cell, pos, dead) {
                continue;
            }
            match cell {
                Some(c) => self.ref_cell.insert(r, c),
                None => self.ref_cell.remove(&r),
            };
            match pos {
                Some(p) => self.ref_pos.insert(r, p),
                None => self.ref_pos.remove(&r),
            };
            if dead || self.refs.contains_key(&r) {
                let on = self.is_enabled(r);
                let s = self.refs.entry(r).or_default();
                (s.enabled, s.dead) = (on, dead);
            }
            out.push(r);
        }
        out
    }

    /// (r1017; r1014b) What alias `alias` of `quest` holds; a Create Reference alias nobody asked for yet is filled, as any ask fills it.
    pub fn made_for(&mut self, quest: u32, alias: i32) -> u32 {
        match self.quests.get(&quest).and_then(|q| q.fills.get(&alias)) {
            Some(&r) => r,
            None if self.bindings.get(&quest).is_some_and(|b| b.creates.contains_key(&alias)) => self.fill(quest, alias),
            None => 0,
        }
    }

    /// (r861) Whether `r` is a reference the story created at run time (a PlaceAtMe's, a created alias's): one with no record, so no
    /// linked reference (the engine makes a new reference with no `ExtraLinkedRef`, and vanilla Papyrus has no SetLinkedRef).
    pub fn is_created(&self, r: u32) -> bool {
        self.created.contains_key(&r)
    }

    pub fn created_ref(&self, r: u32) -> Option<(u32, i32, u32)> {
        let c = self.created.get(&r)?;
        let alias = self.quests.get(&c.quest)?.fills.iter().find(|(_, &v)| v == r).map(|(&a, _)| a)?;
        Some((c.quest, alias, c.base))
    }

    /// (mq-run round 132) A runtime actor (a PlaceAtMe's or a created alias's, base NPC_) that a running quest's alias holds: (the
    /// quest, the alias), the lowest quest form first. MQ301 120's Fragment_12 PlaceAtMe's a soldier at aliases 5-7's markers and
    /// ForceRefTo's aliases 8-10 (MQ303's gatekeeper is MQ301's 8): each game's engine makes its own (FF) copy, so a game knows the
    /// server's only by (quest, alias). None for a placed reference, a stand-in with no base, or one no running alias holds.
    pub fn runtime_alias_actor(&self, r: u32) -> Option<(u32, i32)> {
        let c = self.created.get(&r)?;
        if self.world.types.get(&c.base).is_none_or(|t| t != "NPC_") {
            return None;
        }
        self.quests.iter().filter(|(_, q)| q.running).find_map(|(&qf, q)| q.fills.iter().find(|(_, &v)| v == r).map(|(&a, _)| (qf, a)))
    }

    /// (r1039) `runtime_alias_actor` of every reference `of` keeps, by one walk of the running quests' fills: the lowest quest, then alias.
    pub fn runtime_alias_actors(&self, of: impl Fn(u32) -> bool) -> Vec<(u32, u32, i32)> {
        let mut out: Vec<(u32, u32, i32)> = self.quests.iter().filter(|(_, q)| q.running).flat_map(|(&qf, q)| q.fills.iter().map(move |(&a, &r)| (r, qf, a))).filter(|x| of(x.0)).collect();
        out.sort_unstable();
        out.dedup_by_key(|x| x.0); // (the first of each: the lowest quest, then alias)
        out.retain(|x| self.created.get(&x.0).is_some_and(|c| self.world.types.get(&c.base).is_some_and(|t| t == "NPC_")));
        out
    }

    /// (round 132) Where a runtime reference stands, without filling anything (`runtime_place`'s reading for one placed at a reference,
    /// or at a create-at alias already filled): None when that is not known yet.
    pub fn created_place(&self, r: u32) -> Option<(u32, [f32; 3])> {
        let c = self.created.get(&r)?;
        // Marker aliases are lazy. A scene can ask for the actor before anything reads
        // its fixed marker (MQ104 aliases 25 and 39). Use the same start fill as the
        // quest, respecting explicit overrides and clears, without running a fill.
        let at = if c.at_alias < 0 {
            c.at
        } else if self.created_place && self.quests.get(&c.quest).is_some_and(|q| q.running) {
            self.start_fill(c.quest, c.at_alias)
        } else {
            self.quests.get(&c.quest).and_then(|q| q.fills.get(&c.at_alias)).copied()?
        };
        let cell = self.ref_cell.get(&r).copied().or_else(|| self.ref_cell.get(&at).copied()).or_else(|| self.world.refs.get(&at).map(|x| x.cell))?;
        let pos = self.ref_pos.get(&r).copied().or_else(|| self.ref_pos.get(&at).copied()).or_else(|| self.world.refs.get(&at).map(|x| x.pos))?;
        let space = self.world.cells.get(&cell).map_or(cell, |c| if c.interior || c.world == 0 { cell } else { c.world });
        Some((space, pos))
    }

    /// (coordinator, 12-25, class AR) The quest that made this run-time reference (a created alias's, or one made at a reference for a
    /// quest: `create_at`), whether or not that quest still runs or still has it in an alias. None: no such reference, or no quest's.
    pub fn created_maker(&self, r: u32) -> Option<u32> {
        self.created.get(&r).map(|c| c.quest).filter(|&q| q != 0)
    }

    pub fn created_actor(&self, r: u32) -> Option<(u32, i32, u32)> {
        let c = self.created.get(&r)?;
        if c.quest == 0 || self.world.types.get(&c.base).is_none_or(|t| t != "NPC_") {
            return None;
        }
        let alias = self.quests.get(&c.quest)?.fills.iter().find(|(_, &v)| v == r).map(|(&a, _)| a)?;
        Some((c.quest, alias, c.base))
    }

    /// A runtime reference of `base` made at the placed reference `at` for `quest` (no alias: an actor a package's spell summons, the
    /// server's in place of each game's own; mq-run round 58, MQ105's phantoms): enabled, its base's scripts bound as a PlaceAtMe's.
    pub fn create_at(&mut self, base: u32, at: u32, quest: u32) -> u32 {
        let r = self.next_ref;
        self.next_ref = self.next_ref.wrapping_add(1);
        self.created.insert(r, Created { base, at, quest, at_alias: -1 });
        self.refs.entry(r).or_default().enabled = true;
        self.summoned.insert(r);
        self.events.push(format!("summon {} at {} -> {}", hex(base), hex(at), hex(r)));
        r
    }

    /// Where a runtime reference stands: (its space, position) where a script or a scene moved it, else where it was made (its
    /// create-at alias's reference, or what it was placed at). None when neither is known.
    pub fn runtime_place(&mut self, r: u32) -> Option<(u32, [f32; 3])> {
        let at = if self.created.contains_key(&r) { self.placed_at(r) } else { r };
        let cell = self.ref_cell.get(&r).copied().or_else(|| self.ref_cell.get(&at).copied()).or_else(|| self.world.refs.get(&at).map(|x| x.cell))?;
        let pos = self.ref_pos.get(&r).copied().or_else(|| self.ref_pos.get(&at).copied()).or_else(|| self.world.refs.get(&at).map(|x| x.pos))?;
        let space = self.world.cells.get(&cell).map_or(cell, |c| if c.interior || c.world == 0 { cell } else { c.world });
        Some((space, pos))
    }

    /// The load doors from load_doors.txt's `LD <door> <cell> <x> <y> <z> <dest door> <dx> <dy> <dz>` lines (each side's space from the
    /// world's cells: an interior is its own, an exterior cell its worldspace). Returns how many were read.
    pub fn load_doors(&mut self, text: &str) -> usize {
        let space = |m: &Model, cell: u32| m.world.cells.get(&cell).map_or(cell, |c| if c.interior || c.world == 0 { cell } else { c.world });
        let mut v = Vec::new();
        let mut refs = Vec::new();
        for l in text.lines() {
            let w: Vec<&str> = l.split_whitespace().collect();
            if w.len() != 10 || w[0] != "LD" {
                continue;
            }
            let h = |x: &str| u32::from_str_radix(x, 16).ok();
            let f = |x: &str| x.parse::<f32>().ok();
            let (Some(cell), Some(dest), Some(x), Some(y), Some(z), Some(dx), Some(dy), Some(dz)) = (h(w[2]), h(w[6]), f(w[3]), f(w[4]), f(w[5]), f(w[7]), f(w[8]), f(w[9])) else { continue };
            let Some(dcell) = self.world.refs.get(&dest).map(|r| r.cell) else { continue };
            v.push((space(self, cell), [x, y, z], space(self, dcell), [dx, dy, dz]));
            if let Some(door) = h(w[1]) {
                refs.push((door, space(self, cell), [x, y, z]));
            }
            refs.push((dest, space(self, dcell), [dx, dy, dz]));
        }
        self.door_refs = Rc::new(refs);
        self.doors = Rc::new(v);
        self.doors.len()
    }

    /// (mq-run round 151) Where a walk from `from` to `to` is after `along` units: on the same route `walk_length` measures (straight
    /// lines in one space, through at most four load doors, the shortest). Past the end: `to`. None: no way through the doors known.
    pub fn walk_point(&self, from: (u32, [f32; 3]), to: (u32, [f32; 3]), along: f32) -> Option<(u32, [f32; 3])> {
        let d = |a: [f32; 3], b: [f32; 3]| ((a[0] - b[0]).powi(2) + (a[1] - b[1]).powi(2) + (a[2] - b[2]).powi(2)).sqrt();
        // the route as straight legs (space, start, end); a door's leg ends at the door and the next starts where it put you
        let mut legs: Vec<(u32, [f32; 3], [f32; 3])> = Vec::new();
        if from.0 == to.0 {
            legs.push((from.0, from.1, to.1));
        } else {
            let mut best: Option<(f32, Vec<(u32, [f32; 3], [f32; 3])>)> = None;
            let mut frontier: Vec<((u32, [f32; 3]), f32, Vec<(u32, [f32; 3], [f32; 3])>)> = vec![(from, 0.0, Vec::new())];
            let mut seen: BTreeMap<u32, f32> = BTreeMap::new();
            for _hop in 0..4 {
                let mut next = Vec::new();
                for ((sp, pos), cost, path) in &frontier {
                    for &(_, dp, ts, tp) in self.doors.iter().filter(|x| x.0 == *sp) {
                        let c = cost + d(*pos, dp);
                        if best.as_ref().is_some_and(|b| c >= b.0) || seen.get(&ts).is_some_and(|&s| s <= c) {
                            continue;
                        }
                        seen.insert(ts, c);
                        let mut p = path.clone();
                        p.push((*sp, *pos, dp));
                        if ts == to.0 {
                            let total = c + d(tp, to.1);
                            if best.as_ref().is_none_or(|b| total < b.0) {
                                p.push((ts, tp, to.1));
                                best = Some((total, p));
                            }
                        } else {
                            next.push(((ts, tp), c, p));
                        }
                    }
                }
                if next.is_empty() {
                    break;
                }
                frontier = next;
            }
            legs = best?.1;
        }
        let mut left = along.max(0.0);
        for &(sp, a, b) in &legs {
            let l = d(a, b);
            if left <= l {
                let f = if l > 0.0 { left / l } else { 1.0 };
                return Some((sp, [a[0] + (b[0] - a[0]) * f, a[1] + (b[1] - a[1]) * f, a[2] + (b[2] - a[2]) * f]));
            }
            left -= l;
        }
        Some(to)
    }

    /// How far a walk from `from` to `to` (space, position) is: the straight line in one space, or through load doors (at most four,
    /// the shortest sum of straight lines from door to door). None: no way through the doors known.
    pub fn walk_length(&self, from: (u32, [f32; 3]), to: (u32, [f32; 3])) -> Option<f32> {
        self.walk_route(from, to).map(|(d, _)| d)
    }

    /// (mq-run round 250, `escort_navmesh`) The walk from `from` to `to` on the navmesh: `walk_route`'s legs through the load doors,
    /// each leg the navmesh path (`nav_path`) inside its space, as (space, point, the walk's length up to it). A load door is a step
    /// of no length into the next space. None: the switch off, no navmesh, or a leg with no path (its caller keeps the straight line).
    pub fn nav_walk(&self, from: (u32, [f32; 3]), to: (u32, [f32; 3])) -> Option<Vec<(u32, [f32; 3], f32)>> {
        if !self.escort_navmesh {
            return None;
        }
        self.nav_walk_by(self.nav_path.as_ref()?, from, to)
    }

    /// (r1158) Whether `actor`'s walk waits for its body: on the way, `WALK_LAG` behind; its time over (`ended`), not there yet.
    pub fn walk_waits(&self, actor: u32, ended: bool) -> Option<f32> {
        let lag = *self.walk_lag.get(&actor)?;
        (lag > if ended { WALK_THERE } else { WALK_LAG }).then_some(lag)
    }

    /// (r1158) `nav_walk` for a scene's Travel: the way its actor's body is walked on (storyactors.rs `walk_goal`: the same search, the same ends).
    pub fn travel_way(&self, from: (u32, [f32; 3]), to: (u32, [f32; 3])) -> Option<Vec<(u32, [f32; 3], f32)>> {
        self.nav_walk_by(self.walk_way.as_ref()?, from, to).filter(|w| w.len() > 1)
    }

    fn nav_walk_by(&self, f: &NavPath, from: (u32, [f32; 3]), to: (u32, [f32; 3])) -> Option<Vec<(u32, [f32; 3], f32)>> {
        let (_, legs) = self.walk_route(from, to)?;
        let d = |a: [f32; 3], b: [f32; 3]| ((a[0] - b[0]).powi(2) + (a[1] - b[1]).powi(2) + (a[2] - b[2]).powi(2)).sqrt();
        let mut out: Vec<(u32, [f32; 3], f32)> = Vec::new();
        let mut total = 0.0f32;
        for (space, a, b) in legs {
            let interior = self.world.cells.get(&space).is_some_and(|c| c.interior || c.world == 0);
            let (w, c) = if interior { (0, space) } else { (space, 0) };
            let mut pts = f(w, c, a, b)?;
            // (the route's ends are on the navmesh, at the ground under the leg's ends; the leg's own ends may stand off it)
            if pts.first().is_none_or(|&p| d(p, a) > 1.0) {
                pts.insert(0, a);
            }
            if pts.last().is_none_or(|&p| d(p, b) > 1.0) {
                pts.push(b);
            }
            for p in pts {
                if let Some(&(s, q, _)) = out.last() {
                    if s == space {
                        total += d(q, p);
                    }
                }
                out.push((space, p, total));
            }
        }
        Some(out)
    }

    /// (r1129) The way from `from` to `to` as points (space, point, the way's length up to it): the navmesh's (`nav_walk`), else the straight
    /// legs through the load doors (`walk_route`). A load door is a step of no length. None: no way through the doors known.
    pub fn way_points(&self, from: (u32, [f32; 3]), to: (u32, [f32; 3])) -> Option<Vec<(u32, [f32; 3], f32)>> {
        if let Some(w) = self.nav_walk(from, to).filter(|w| !w.is_empty()) {
            return Some(w);
        }
        let (_, legs) = self.walk_route(from, to)?;
        let mut out = Vec::new();
        let mut total = 0.0f32;
        for (space, a, b) in legs {
            out.push((space, a, total));
            total += ((a[0] - b[0]).powi(2) + (a[1] - b[1]).powi(2) + (a[2] - b[2]).powi(2)).sqrt();
            out.push((space, b, total));
        }
        Some(out)
    }

    /// (r1129) `place_in`, and where the export has no cell for that exterior grid square: the worldspace's nearest known exterior cell
    /// holds it (as `partway_to` does), its position the one given.
    pub fn place_on_way(&mut self, actor: u32, space: u32, pos: [f32; 3]) -> bool {
        if self.place_in(actor, space, pos) {
            return true;
        }
        let g = ((pos[0] / 4096.0).floor() as i32, (pos[1] / 4096.0).floor() as i32);
        let near = self
            .world
            .cells
            .iter()
            .filter_map(|(&id, c)| c.grid.filter(|_| c.world == space && !c.interior).map(|q| (id, (q.0 - g.0).abs() + (q.1 - g.1).abs())))
            .min_by_key(|&(_, d)| d);
        let Some((cell, _)) = near else { return false };
        self.ref_cell.insert(actor, cell);
        self.ref_pos.insert(actor, pos);
        true
    }

    /// (r761, SK_SCENE_WAIT_REACH: `scene_wait_reach_on`) Whether a member at `member` (space, position) is past a one-way drop from a
    /// scene wait's `place`: in its space, more than SCENE_WAIT_DROP below it, and the server's navmesh (`nav_reach`) has no walking way
    /// from them to it. Some(why, for the log); None: not judged past (another space, not that far below, a way found, no answer).
    pub fn past_drop(&self, member: (u32, [f32; 3]), place: (u32, [f32; 3])) -> Option<String> {
        let reach = self.nav_reach.as_ref()?;
        let ((sp, p), (psp, pp)) = (member, place);
        let below = pp[2] - p[2];
        if sp != psp || below <= SCENE_WAIT_DROP {
            return None;
        }
        let interior = self.world.cells.get(&sp).is_some_and(|c| c.interior || c.world == 0);
        let (w, c) = if interior { (0, sp) } else { (sp, 0) };
        (reach(w, c, p, pp) == Some(false)).then(|| format!("{below:.0} below the place, no walking way to it on the navmesh from ({:.0},{:.0},{:.0})", p[0], p[1], p[2]))
    }

    /// (mq-run round 157) `walk_length`'s walk with its legs: each a straight line in one space (its start, its end: a load door,
    /// or `to`), the next leg starting where that door puts the walker. None: no way through the doors known.
    pub fn walk_route(&self, from: (u32, [f32; 3]), to: (u32, [f32; 3])) -> Option<(f32, Vec<(u32, [f32; 3], [f32; 3])>)> {
        let d = |a: [f32; 3], b: [f32; 3]| ((a[0] - b[0]).powi(2) + (a[1] - b[1]).powi(2) + (a[2] - b[2]).powi(2)).sqrt();
        if from.0 == to.0 {
            return Some((d(from.1, to.1), vec![(from.0, from.1, to.1)]));
        }
        // a small Dijkstra over the doors: a node is where a door put you
        type Legs = Vec<(u32, [f32; 3], [f32; 3])>;
        let mut best: Option<(f32, Legs)> = None;
        let mut frontier: Vec<((u32, [f32; 3]), f32, Legs)> = vec![(from, 0.0f32, Vec::new())];
        let mut seen: BTreeMap<u32, f32> = BTreeMap::new();
        for _hop in 0..4 {
            let mut next = Vec::new();
            for ((sp, pos), cost, legs) in &frontier {
                for &(_, dp, ts, tp) in self.doors.iter().filter(|x| x.0 == *sp) {
                    let c = cost + d(*pos, dp);
                    if best.as_ref().is_some_and(|b| c >= b.0) || seen.get(&ts).is_some_and(|&s| s <= c) {
                        continue;
                    }
                    seen.insert(ts, c);
                    let mut l = legs.clone();
                    l.push((*sp, *pos, dp));
                    if ts == to.0 {
                        let total = c + d(tp, to.1);
                        if best.as_ref().is_none_or(|b| total < b.0) {
                            l.push((ts, tp, to.1));
                            best = Some((total, l));
                        }
                    } else {
                        next.push(((ts, tp), c, l));
                    }
                }
            }
            if next.is_empty() {
                break;
            }
            frontier = next;
        }
        best
    }

    /// Bodies the server itself moves (form, space, position): each stands where the server has it. An actor in another space than the
    /// story has it in is not moved (a space change is the story's own: a MoveTo, a scene's travel), except once, when the story never
    /// moved it: its record can stand in another space than the server's body. Returns how many moved.
    pub fn set_server_bodies(&mut self, bodies: &[(u32, u32, [f32; 3])]) -> usize {
        let mut n = 0;
        for &(form, space, pos) in bodies {
            if space == 0 {
                continue;
            }
            let first = self.bodies_seen.insert(form);
            if self.ref_place(form).is_some_and(|(s, _)| s == space) {
                self.ref_pos.insert(form, pos);
                n += 1;
            } else if first && !self.ref_cell.contains_key(&form) && self.world.refs.contains_key(&form) && self.place_in(form, space, pos) {
                self.events.push(format!("place {form:08X} in {space:08X} at ({:.0}, {:.0}, {:.0}): the server's body, the first time", pos[0], pos[1], pos[2]));
                n += 1;
            }
        }
        n
    }

    /// The cell a place is in: an interior space is its own cell; in a worldspace, the exterior cell of the grid square there (None:
    /// not a space the world export knows, or an export without grids).
    pub fn cell_at(&self, space: u32, pos: [f32; 3]) -> Option<u32> {
        if self.world.cells.get(&space).is_some_and(|c| c.interior || c.world == 0) {
            return Some(space);
        }
        let g = ((pos[0] / 4096.0).floor() as i32, (pos[1] / 4096.0).floor() as i32);
        self.world.cells.iter().find(|(_, c)| c.world == space && !c.interior && c.grid == Some(g)).map(|(&id, _)| id)
    }

    /// Puts `actor` at (space, pos) in the server's model (`ref_cell`, `ref_pos`): where the story has it now. False when the space's
    /// cell isn't known (nothing changed).
    /// (round 98) A flyer's pose this frame (`flying`): its position, keeping its cell while the space is the same worldspace (an exterior
    /// cell's identity is only its grid; `cell_at` runs only on a change of space or grid). False: the space's cell is not known.
    pub fn fly_to(&mut self, actor: u32, space: u32, pos: [f32; 3]) -> bool {
        let g = |p: [f32; 3]| ((p[0] / 4096.0).floor() as i32, (p[1] / 4096.0).floor() as i32);
        let same = self.ref_place(actor).is_some_and(|(s, p)| s == space && g(p) == g(pos));
        if !same {
            match self.cell_at(space, pos) {
                Some(cell) => {
                    self.ref_cell.insert(actor, cell);
                }
                // (a grid with no cell record in that worldspace: its persistent cell stands for it, as the engine's persistent refs do)
                None if self.ref_place(actor).is_some_and(|(s, _)| s == space) => {}
                None => return false,
            }
        }
        self.ref_pos.insert(actor, pos);
        true
    }

    /// (r1181, SK_DEAD_STAY) `r` is dead by the story and so does no work.
    pub fn dead_stays(&self, r: u32) -> bool {
        self.dead_stay && self.refs.get(&r).is_some_and(|s| s.dead)
    }

    /// (r1181, SK_DEAD_STAY) `r` died at (space, pos), where its body was: the story has it there, whatever walk it was on.
    pub fn fell_at(&mut self, r: u32, space: u32, pos: [f32; 3]) {
        if self.dead_stay && self.fly_to(r, space, pos) {
            self.fell.insert(r);
        }
    }

    /// (round 98) A scene flight's pose at scene time `now` (`Flight::scene`): the actor where its route has it; past the route's end it
    /// is at the last point and the scene's part of the flight is over (it is still aloft: flyers.rs `Aloft` takes it from there).
    pub fn fly_step(&mut self, actor: u32, now: f32) {
        let Some(f) = self.flying.get(&actor).filter(|f| f.scene) else { return };
        let (space, d) = (f.space, (now - f.t0).max(0.0) * f.speed);
        let Some((p, end)) = along_path(&f.path, d) else { return };
        self.fly_to(actor, space, p);
        if end {
            if let Some(f) = self.flying.get_mut(&actor) {
                f.scene = false;
            }
            self.events.push(format!("flight {actor:08X}: its scene flight ends at ({:.0}, {:.0}, {:.0}), still aloft", p[0], p[1], p[2]));
        }
    }

    /// (round 98) GetFlyingState as the server has it: the flight's state, 0 (on the ground) for an actor it does not fly.
    pub fn flying_state(&self, actor: u32) -> i32 {
        self.fight_flights.get(&actor).copied().or_else(|| self.flying.get(&actor).map(|f| f.state)).unwrap_or(0)
    }

    pub fn place_in(&mut self, actor: u32, space: u32, pos: [f32; 3]) -> bool {
        let Some(cell) = self.cell_at(space, pos) else { return false };
        self.ref_cell.insert(actor, cell);
        self.ref_pos.insert(actor, pos);
        true
    }

    /// A scene's Travel completed away from the sim (scenes.rs `Away`): `actor` is at `dest` (its position and cell), for the
    /// story's conditions (GetDistance, GetInCell ...), and every game is told so: `ObjectReference.MoveTo <dest>`, the story's own
    /// command, routed like a script's.
    /// A walk to `dest` from `from` (space, position) cut short at `frac` of its time (a scene's phase or stop ended the package
    /// action, or the actor's package changed on the way: the engine re-evaluates its package where it stands, docs/re/AI.md 4.4 and
    /// 16's package action): the server has the actor `frac` of the way along, on the straight line in one space (a walk through a load
    /// door: along its route through the doors, `walk_route`, mq-run round 157). Nothing is sent: the server's own knowledge, as the walk's was. Returns where it is now.
    pub fn partway(&mut self, actor: u32, from: (u32, [f32; 3]), dest: u32, frac: f32) -> Option<[f32; 3]> {
        let to = self.walk_to(actor, dest)?;
        self.partway_to(actor, from, to, frac)
    }

    /// (r1158, SK_SCENE_CUT_ON_WAY) `partway` for a scene's walk: on the way its body was on (`travel_way`), a body's room short of whoever stands
    /// there. No way known in one space: where the walk began, for the body stood there all along.
    pub fn cut_on_way(&mut self, actor: u32, from: (u32, [f32; 3]), dest: u32, frac: f32) {
        let to = self.walk_to(actor, dest).filter(|_| self.scene_cut_on_way && self.walk_way.is_some());
        let Some(to) = to.filter(|_| self.ref_place(actor).is_some_and(|(s, _)| s == from.0)) else {
            self.partway(actor, from, dest, frac);
            return;
        };
        let f = frac.clamp(0.0, 1.0);
        let at = match self.travel_way(from, to) {
            Some(way) => {
                let point = |along: f32| super::scenes::path_point(&way, along);
                let mut along = way.last().map_or(0.0, |l| l.2) * f;
                let dead = self.dead_stays(actor);
                if dead {
                    // (r1183, SK_DEAD_STAY) its death gave no place: where its body was, short of the walk's clock by its lag, whoever stands there
                    along = (along - self.walk_lag.get(&actor).copied().unwrap_or(0.0)).max(0.0);
                }
                while !dead && room_sees_all_on() && along > 0.0 && { let p = point(along); !self.bodies_near(actor, p.0, p.1, WALK_END_ROOM).is_empty() } {
                    along = (along - 96.0).max(0.0);
                }
                point(along)
            }
            None if from.0 == to.0 => from,
            None => {
                self.partway(actor, from, dest, frac);
                return;
            }
        };
        if !self.place_in(actor, at.0, at.1) {
            self.partway(actor, from, dest, frac); // (an exterior grid the export has no cell for: its nearest known cell)
            self.ref_pos.insert(actor, at.1);
        }
        self.events.push(format!("place {actor:08X} {:.0}% of its way to {dest:08X} in {:08X} at ({:.0}, {:.0}, {:.0}): its scene's walk cut short (SK_SCENE_CUT_ON_WAY)", f * 100.0, at.0, at.1[0], at.1[1], at.1[2]));
    }

    /// (r1123) Where `actor`'s walk to `dest` ends: its planned end (`plan_walk_end`), else `dest`'s own place.
    pub fn walk_to(&self, actor: u32, dest: u32) -> Option<(u32, [f32; 3])> {
        let at = self.ref_place(dest)?;
        let moved = |w: &WalkEnd| w.dest_at.0 != at.0 || (0..3).any(|k| (w.dest_at.1[k] - at.1[k]).abs() > 100.0);
        Some(self.walk_ends.get(&(actor, dest)).filter(|w| !moved(w)).map_or(at, |w| w.end))
    }

    /// (r1136) Every character that stands in `space` now (`ref_place`; the player reference too): those placed there, and each the server
    /// moved or made.
    pub fn characters_in(&self, space: u32) -> BTreeSet<u32> {
        let w = &self.world;
        let current = |i: &Rc<CharacterIndex>| Rc::ptr_eq(&i.built_from.0, &w.refs) && Rc::ptr_eq(&i.built_from.1, &w.types) && Rc::ptr_eq(&i.built_from.2, &w.cells);
        let kept = self.character_index.borrow().clone().filter(current);
        let index = kept.unwrap_or_else(|| {
            let mut by_space: BTreeMap<u32, Vec<u32>> = BTreeMap::new();
            for (&r, placed) in w.refs.iter().filter(|(_, p)| w.types.get(&p.base).is_some_and(|t| t == "NPC_")) {
                // (`ref_place` without the server's moves)
                let sp = w.cells.get(&placed.cell).map_or(placed.cell, |c| if c.interior || c.world == 0 { placed.cell } else { c.world });
                by_space.entry(sp).or_default().push(r);
            }
            let i = Rc::new(CharacterIndex { built_from: (w.refs.clone(), w.types.clone(), w.cells.clone()), by_space });
            *self.character_index.borrow_mut() = Some(i.clone());
            i
        });
        let placed = index.by_space.get(&space).map_or(&[][..], |v| v);
        BODIES_LOOKED.set(BODIES_LOOKED.get() + (placed.len() + self.ref_pos.len() + self.ref_cell.len() + self.created.len()) as u64);
        let all = placed.iter().chain(self.ref_pos.keys()).chain(self.ref_cell.keys()).chain(self.created.keys()).chain([&PLAYER_REF]);
        all.copied().filter(|&r| w.types.get(&self.base_of(r)).is_some_and(|t| t == "NPC_") && self.ref_place(r).is_some_and(|p| p.0 == space)).collect()
    }

    /// (r1123) The characters standing in `space` near `at`, `actor` left out, and where the others' walks end.
    pub fn bodies_near(&self, actor: u32, space: u32, at: [f32; 3], reach: f32) -> Vec<[f32; 3]> {
        let near = |p: [f32; 3]| (p[0] - at[0]).powi(2) + (p[1] - at[1]).powi(2) < reach * reach && (p[2] - at[2]).abs() < ARRIVE_DZ;
        let npc = |r: u32| self.world.types.get(&self.base_of(r)).is_some_and(|t| t == "NPC_");
        let mut out: Vec<[f32; 3]> = self.walk_ends.iter().filter(|(k, w)| k.0 != actor && w.end.0 == space && near(w.end.1)).map(|(_, w)| w.end.1).collect();
        let known: BTreeSet<u32> = if room_sees_all_on() {
            self.characters_in(space)
        } else if characters_by_space_on() {
            // (r1136) the same characters: those of this space among them
            self.characters_in(space).into_iter().filter(|r| self.ref_pos.contains_key(r) || self.refs.contains_key(r) || self.walk_ends.keys().any(|k| k.1 == *r)).collect()
        } else {
            BODIES_LOOKED.set(BODIES_LOOKED.get() + (self.ref_pos.len() + self.refs.len()) as u64);
            self.ref_pos.keys().chain(self.refs.keys()).chain(self.walk_ends.keys().map(|k| &k.1)).copied().collect()
        };
        for r in known {
            if r == actor || r == PLAYER_REF {
                continue;
            }
            let Some((s, p)) = self.ref_place(r) else { continue };
            if s == space && near(p) && npc(r) && self.is_enabled(r) {
                out.push(p);
            }
        }
        out
    }

    /// (r1123, STAND-IN as `travel_ends_in_radius_on` says) `at`, or with another character there the nearest spot around it with a body's
    /// room that the navmesh walks to, inside the Location (`reach` round `centre`) when one is. None found, or no navmesh: `at`.
    pub fn clear_spot(&self, actor: u32, at: (u32, [f32; 3]), centre: [f32; 3], reach: f32) -> (u32, [f32; 3]) {
        let xy = |a: [f32; 3], b: [f32; 3]| ((a[0] - b[0]).powi(2) + (a[1] - b[1]).powi(2)).sqrt();
        let others = self.bodies_near(actor, at.0, at.1, 512.0);
        let clear = |p: [f32; 3]| others.iter().all(|o| xy(*o, p) >= WALK_END_ROOM);
        if clear(at.1) {
            return at;
        }
        let Some(f) = self.nav_path.as_ref() else { return at };
        let interior = self.world.cells.get(&at.0).is_some_and(|c| c.interior || c.world == 0);
        let (w, c) = if interior { (0, at.0) } else { (at.0, 0) };
        for inside in [true, false] {
            for r in [64.0f32, 96.0, 128.0, 192.0, 256.0] {
                for k in 0..8 {
                    let (sin, cos) = (k as f32 * std::f32::consts::FRAC_PI_4).sin_cos();
                    let p = [at.1[0] + r * cos, at.1[1] + r * sin, at.1[2]];
                    if !clear(p) || (xy(p, centre) < reach) != inside {
                        continue;
                    }
                    // (from the Location's centre when the spot itself is off the navmesh)
                    let way = f(w, c, at.1, p).or_else(|| f(w, c, centre, p)).filter(|v| v.windows(2).map(|q| xy(q[0], q[1])).sum::<f32>() <= 2.0 * r + xy(at.1, centre));
                    if let Some(end) = way.and_then(|v| v.last().copied()).filter(|e| xy(*e, p) < 1.0) {
                        return (at.0, end);
                    }
                }
            }
        }
        at
    }

    /// (r1123, `travel_ends_in_radius_on`) Plan where `actor`'s walk from `from` to `dest`, a Location of written radius `radius`, ends.
    /// The last plan is dropped; nothing planned (off, a radius of 0): the walk ends on `dest`'s place.
    pub fn plan_walk_end(&mut self, actor: u32, from: (u32, [f32; 3]), dest: u32, radius: f32) {
        self.walk_ends.remove(&(actor, dest));
        if !self.travel_ends_in_radius || radius <= 0.0 || dest == 0 || dest == actor {
            return;
        }
        let Some(to) = self.ref_place(dest) else { return };
        // the Location's radius (docs/re/AI.md 7.4: RefRadius 0x1403F63D0, Skyrim.esm's settings)
        let base = self.base_of(dest);
        let floor = match base {
            0x3B | 0x34 => 50.0,
            _ if self.world.types.get(&base).is_some_and(|t| t == "FURN") => 150.0,
            _ => 100.0,
        };
        let reach = radius.max(floor);
        let xy = |a: [f32; 3], b: [f32; 3]| ((a[0] - b[0]).powi(2) + (a[1] - b[1]).powi(2)).sqrt();
        let len = |p: &[[f32; 3]]| p.windows(2).map(|w| xy(w[0], w[1])).sum::<f32>();
        let (end, back) = if from.0 == to.0 && xy(from.1, to.1) < reach && (from.1[2] - to.1[2]).abs() < ARRIVE_DZ {
            let at = self.clear_spot(actor, from, to.1, reach); // (there already: no walk)
            (at, xy(at.1, to.1))
        } else {
            let Some((sp, a, b)) = self.walk_route(from, to).and_then(|(_, legs)| legs.last().copied()) else { return };
            let way = match self.nav_path.as_ref().filter(|_| self.escort_navmesh) {
                None => vec![a, b],
                Some(f) => {
                    let interior = self.world.cells.get(&sp).is_some_and(|c| c.interior || c.world == 0);
                    let (w, c) = if interior { (0, sp) } else { (sp, 0) };
                    let whole = xy(a, b);
                    let tail = |d: f32| std::array::from_fn(|k| b[k] + (a[k] - b[k]) * d / whole);
                    let starts = (whole <= 2.0 * WALK_END_TAIL).then_some(a).into_iter().chain([1.0, 0.5, 0.25].into_iter().map(|k| WALK_END_TAIL * k).filter(|&d| d < whole && d > reach).map(tail));
                    // (its ends are the leg's own, as `nav_walk`'s are)
                    let found = starts.into_iter().find_map(|s: [f32; 3]| {
                        let mut p = f(w, c, s, b).filter(|p| p.len() > 1)?;
                        p.insert(0, s);
                        p.push(b);
                        Some(p)
                    });
                    match found {
                        Some(p) => p,
                        None => {
                            // no way over the navmesh known: the target's own place, as before; somebody there: a body's room short of it
                            let taken = !self.bodies_near(actor, to.0, to.1, WALK_END_ROOM).is_empty() && whole > WALK_END_ROOM;
                            self.events.push(format!("walk end {actor:08X}: no way over the navmesh to {dest:08X} (radius {radius:.0}): {}", if taken { "off it, somebody stands there" } else { "its own place" }));
                            if !taken {
                                self.walk_ends.insert((actor, dest), WalkEnd { dest_at: to, from, radius, end: to, back: 0.0 }); // (the next walk here sees it)
                                return;
                            }
                            // (on the navmesh round it when there is one there, else back along the straight line the walk is)
                            let mut end = self.clear_spot(actor, to, to.1, reach);
                            if end == to {
                                let free = |p: &[f32; 3]| self.bodies_near(actor, to.0, *p, WALK_END_ROOM).is_empty();
                                let line = (1..=16).map(|k| WALK_END_ROOM * k as f32).take_while(|&d| d < whole).map(tail).find(free);
                                end.1 = line.unwrap_or_else(|| tail(WALK_END_ROOM));
                            }
                            self.walk_ends.insert((actor, dest), WalkEnd { dest_at: to, from, radius, end, back: xy(end.1, to.1) });
                            return;
                        }
                    }
                }
            };
            let total = len(&way);
            let point = |s: f32| {
                let mut left = s;
                for w in way.windows(2) {
                    let l = xy(w[0], w[1]);
                    if left <= l && l > 0.0 {
                        return std::array::from_fn(|k| w[0][k] + (w[1][k] - w[0][k]) * left / l);
                    }
                    left -= l;
                }
                way[way.len() - 1]
            };
            // the virtual follower's end: the path less the arrival radius (22.1), in the destination's space (it steps through the door)
            let stop = (total - reach).max(0.0);
            // (those by the goal and those by the stop: a wide Location's stop can be a floor away from its goal)
            let mut others = self.bodies_near(actor, to.0, to.1, reach + 1024.0);
            others.extend(self.bodies_near(actor, to.0, point(stop), 1024.0));
            let clear = |s: f32| {
                let p: [f32; 3] = point(s);
                others.iter().all(|o| xy(*o, p) >= WALK_END_ROOM || (o[2] - p[2]).abs() >= ARRIVE_DZ)
            };
            let on = (0..).map(|k| stop + 16.0 * k as f32).take_while(|&s| s <= total);
            let behind = (1..).map(|k| stop - 16.0 * k as f32).take_while(|&s| s >= 0.0);
            match on.chain(behind).find(|&s| clear(s)) {
                Some(s) => ((to.0, point(s)), total - s),
                None => (self.clear_spot(actor, (to.0, point(stop)), to.1, reach), total - stop), // (a way too short to pass anybody)
            }
        };
        self.events.push(format!(
            "walk end {actor:08X}: {back:.0} short of {dest:08X} (radius {radius:.0}, arrives within {reach:.0}) at ({:.0}, {:.0}, {:.0}) in {:08X} (SK_TRAVEL_ENDS_IN_RADIUS)",
            end.1[0], end.1[1], end.1[2], end.0
        ));
        self.walk_ends.insert((actor, dest), WalkEnd { dest_at: to, from, radius, end, back });
    }

    /// (r1123) `actor`'s walk to `dest` is over: where it stands. Planned again when the destination moved or somebody stands there now.
    fn take_walk_end(&mut self, actor: u32, dest: u32) -> Option<(u32, [f32; 3])> {
        let w = self.walk_ends.get(&(actor, dest)).cloned()?;
        let stood = !self.bodies_near(actor, w.end.0, w.end.1, 40.0).is_empty();
        if stood || self.walk_to(actor, dest) != Some(w.end) {
            self.plan_walk_end(actor, w.from, dest, w.radius);
        }
        self.walk_ends.remove(&(actor, dest)).map(|w| w.end)
    }

    /// `partway` to a place (space, position) rather than a reference's (an editor location has none).
    pub fn partway_to(&mut self, actor: u32, from: (u32, [f32; 3]), to: (u32, [f32; 3]), frac: f32) -> Option<[f32; 3]> {
        let (ds, dp) = to;
        if self.ref_place(actor).is_none_or(|(s, _)| s != from.0) {
            return None;
        }
        if ds != from.0 {
            // (mq-run round 157, SK_PARTWAY_DOORS, default on; 0: off, left where it started) a walk through load doors cut short:
            // as far along its route (`walk_route`) as its time had got. Leg 9: Esbern's walk from the Sleeping Giant to Karthspire
            // (MQ203WaitNearKarthspire, 601 s) was cut by scene 000A8D56 at 1137 s and left him in the inn; each later scene Travel
            // (00013136, 00071C38, then RemansWallScene's 00016FC1) was timed from there: phase 0 held 2082-4244 s
            if !self.partway_doors {
                return None;
            }
            let (total, legs) = self.walk_route(from, to)?;
            let mut left = frac.clamp(0.0, 1.0) * total;
            let lerp = |a: [f32; 3], b: [f32; 3], f: f32| [a[0] + (b[0] - a[0]) * f, a[1] + (b[1] - a[1]) * f, a[2] + (b[2] - a[2]) * f];
            let mut at = (ds, dp);
            for &(sp, a, b) in &legs {
                let len = ((a[0] - b[0]).powi(2) + (a[1] - b[1]).powi(2) + (a[2] - b[2]).powi(2)).sqrt();
                if left <= len {
                    at = (sp, if len > 0.0 { lerp(a, b, left / len) } else { a });
                    break;
                }
                left -= len;
            }
            if !self.place_in(actor, at.0, at.1) {
                // (an exterior grid the export has no cell for: the worldspace's nearest known exterior cell holds it; its space is
                // the worldspace either way, and the position is the route's)
                let g = ((at.1[0] / 4096.0).floor() as i32, (at.1[1] / 4096.0).floor() as i32);
                let near = self.world.cells.iter()
                    .filter_map(|(&id, c)| c.grid.filter(|_| c.world == at.0 && !c.interior).map(|q| (id, (q.0 - g.0).abs() + (q.1 - g.1).abs())))
                    .min_by_key(|&(_, d)| d)?;
                self.ref_cell.insert(actor, near.0);
                self.ref_pos.insert(actor, at.1);
            }
            self.events.push(format!("place {actor:08X} {:.0}% of the way to {ds:08X}: in {:08X} at ({:.0}, {:.0}, {:.0}): its walk through the doors cut short", frac.clamp(0.0, 1.0) * 100.0, at.0, at.1[0], at.1[1], at.1[2]));
            return Some(at.1);
        }
        let f = frac.clamp(0.0, 1.0);
        let p = [from.1[0] + (dp[0] - from.1[0]) * f, from.1[1] + (dp[1] - from.1[1]) * f, from.1[2] + (dp[2] - from.1[2]) * f];
        self.ref_pos.insert(actor, p);
        self.events.push(format!("place {actor:08X} {:.0}% of the way to {ds:08X} at ({:.0}, {:.0}, {:.0}): its walk cut short", f * 100.0, p[0], p[1], p[2]));
        Some(p)
    }

    /// `arrive` without the MoveTo: the server's own knowledge of where an actor no game reports has walked to (simhost `alias_walks`).
    /// Each game's engine runs that actor's package itself while the server does not drive it; nothing is sent.
    pub fn arrive_quiet(&mut self, actor: u32, dest: u32) {
        let Some((_, pos)) = self.ref_place(dest) else { return };
        if let Some(end) = self.take_walk_end(actor, dest).filter(|e| self.place_in(actor, e.0, e.1)) {
            self.events.push(format!("place {actor:08X} near {dest:08X} at ({:.0}, {:.0}, {:.0}): its alias's Travel walked by the server", end.1[0], end.1[1], end.1[2]));
            return;
        }
        if let Some(c) = self.ref_cell.get(&dest).copied().or(self.world.refs.get(&dest).map(|x| x.cell)) {
            self.ref_cell.insert(actor, c);
        }
        self.ref_pos.insert(actor, pos);
        self.events.push(format!("place {actor:08X} at {dest:08X}: its alias's Travel walked by the server"));
    }

    pub fn arrive(&mut self, actor: u32, dest: u32) {
        let Some((_, pos)) = self.ref_place(dest) else { return };
        if let Some(c) = self.ref_cell.get(&dest).copied().or(self.world.refs.get(&dest).map(|x| x.cell)) {
            self.ref_cell.insert(actor, c);
        }
        self.ref_pos.insert(actor, pos);
        // (r1123) near it, not on it: the MoveTo's own offsets say so to every game
        let end = self.take_walk_end(actor, dest).filter(|e| self.place_in(actor, e.0, e.1)).map_or(pos, |e| e.1);
        let off: [f32; 3] = std::array::from_fn(|k| end[k] - pos[k]);
        self.events.push(format!("cmd MoveTo {actor:08X} {dest:08X} (a scene's travel, completed by its rule)"));
        let at = Value::obj(Handle::form(dest), "ObjectReference");
        let args = vec![at, Value::float(off[0]), Value::float(off[1]), Value::float(off[2]), Value::boolean(true)];
        self.commands.push(Command { native: "ObjectReference.MoveTo".into(), target: actor, alias: -1, args, root: self.native_root.clone() });
    }

    /// (r588) `arrive` at the actor's own editor location (a package's "near editor location", which has no reference to MoveTo):
    /// the server has it at (space, pos) and every game is told so with `ObjectReference.MoveToMyEditorLocation`, the story's own
    /// command. False when the space's cell isn't known (nothing changed, nothing sent).
    pub fn arrive_editor(&mut self, actor: u32, space: u32, pos: [f32; 3]) -> bool {
        if !self.place_in(actor, space, pos) {
            return false;
        }
        self.events.push(format!("cmd MoveToMyEditorLocation {actor:08X} (its own package's walk home, completed by its rule)"));
        self.commands.push(Command { native: "ObjectReference.MoveToMyEditorLocation".into(), target: actor, alias: -1, args: Vec::new(), root: self.native_root.clone() });
        true
    }

    pub(crate) fn editor_location(&mut self, mut r: u32) -> u32 {
        if self.world.types.get(&r).is_some_and(|t| t == "LCTN") {
            return r; // a location is in itself
        }
        if self.created.contains_key(&r) {
            r = self.placed_at(r); // a runtime reference is where it was placed
        }
        if let Some(&c) = self.ref_cell.get(&r) {
            return self.cell_location(c);
        }
        if let Some(&l) = self.persistent_location.get(&r) {
            return l;
        }
        let Some(rf) = self.world.refs.get(&r) else { return 0 };
        let l = self.cell_location(rf.cell);
        // (r989, `fill_start_matches`) a persistent exterior reference is recorded in its worldspace's persistent cell (00000D74), which has
        // no location (and the export flags none persistent, so `persistent_location` misses it): its editor location is its grid cell's
        if l == 0 && self.locate_by_grid {
            if let Some((space, pos)) = self.ref_place(r).filter(|(s, _)| !self.world.cells.get(s).is_some_and(|c| c.interior)) {
                return super::host::location_at(self, space, pos);
            }
        }
        l
    }

    /// A cell's location (`TESObjectCELL::GetLocation` 0x140273830): its own (XLCN), else for an exterior cell its worldspace's
    /// (WRLD XLCN, the `WL` lines). mq-run round 92: Skuldafn's dragon priest 00013B66 stands in exterior cell 0002794E (no XLCN), so his
    /// editor location was none and MQ303's Alias_BossDragonPriest ("SkuldafnLocation's Boss", ALRT 000130F7 in 000192AB) never found
    /// him: the alias was a placeholder, MQ303PortalScene's phase 0 Travel never ended and MQ303 200 never came. SK_STORY_NO_CELL_WORLD_LOC=1:
    /// the cell's own location only, as before.
    pub(crate) fn cell_location(&self, cell: u32) -> u32 {
        let Some(c) = self.world.cells.get(&cell) else { return 0 };
        if c.location != 0 || c.interior || !cell_world_location_on() {
            return c.location;
        }
        self.world.world_location.get(&c.world).copied().unwrap_or(0)
    }

    /// A reference's current location (`TESObjectREFR::GetCurrentLocation` 0x1402AABF0, docs/re mq-run round 27): the player's is the
    /// one OnLocationChange moves (PlayerCharacter +0x11C8: here the story's player's, `player_location`, the last player to change
    /// location; the record's editor location only before any did); any other reference's is its cell's (where a script moved it, else
    /// placed), an exterior cell with no location of its own in its worldspace's (`TESObjectCELL::GetLocation` 0x140273830). The
    /// conditions GetInCurrentLoc (359), GetInCurrentLocAlias (360) and GetInCurrentLocFormList (444) read it; GetIsEditorLocation
    /// (565) and GetIsEditorLocAlias (567) read `editor_location`.
    pub(crate) fn current_location_read(&self, r: u32) -> u32 {
        if r == PLAYER_REF {
            if let Some(l) = self.player_location {
                return l;
            }
        }
        if let (false, Some(&l)) = (self.ref_cell.contains_key(&r), self.persistent_location.get(&r)) {
            return l;
        }
        // a runtime reference never moved: where what it was placed at is
        let at = self.created.get(&r).filter(|_| !self.ref_cell.contains_key(&r)).map_or(r, |c| c.at);
        let cell = self.ref_cell.get(&at).copied().or_else(|| self.world.refs.get(&at).map(|x| x.cell)).unwrap_or(0);
        self.cell_location(cell)
    }

    /// `current_location_read` for a model that may change (an alias a runtime reference was placed at is filled).
    pub(crate) fn current_location(&mut self, r: u32) -> u32 {
        if r == PLAYER_REF {
            if let Some(l) = self.player_location {
                return l;
            }
        }
        let l = self.editor_location(r);
        if l != 0 || self.world.types.get(&r).is_some_and(|t| t == "LCTN") {
            return l;
        }
        let r = if self.created.contains_key(&r) { self.placed_at(r) } else { r };
        let cell = self.ref_cell.get(&r).copied().or_else(|| self.world.refs.get(&r).map(|x| x.cell)).unwrap_or(0);
        match self.world.cells.get(&cell) {
            Some(c) if !c.interior => self.world.world_location.get(&c.world).copied().unwrap_or(0),
            _ => 0,
        }
    }

    /// The location of the exterior cell at `grid` in worldspace `world` (0: none, or a cell the export lacks).
    /// The location of the exterior cell at `grid` in `world`: its own (XLCN), else its worldspace's (WRLD XLCN), as the engine's
    /// current location there. mq-run round 26, leg 4: 113 of WhiterunWorld's 114 cells have no XLCN; a player entering the city
    /// was in no location on the server (no OnLocationChange), while the engine's was WhiterunLocation: MQ104PlayerScript's
    /// OnLocationChange (90 done, the new location HQLocation = WhiterunLocation) sets 110 there, and the game's report set it first.
    pub fn exterior_location(&self, world: u32, grid: (i32, i32)) -> u32 {
        match self.world.exterior_cells.get(&(world, grid.0, grid.1)).copied().unwrap_or(0) {
            0 => self.world.world_location.get(&world).copied().unwrap_or(0),
            loc => loc,
        }
    }

    /// `WL <worldspace> <location>` lines (scene_export.py's, in the per-build scenes.txt): the worldspaces' own locations. Returns
    /// how many were read.
    pub fn load_world_locations(&mut self, text: &str) -> usize {
        let mut n = 0;
        for l in text.lines().filter(|l| l.starts_with("WL ")) {
            let w: Vec<&str> = l.split_whitespace().collect();
            if let (Some(world), Some(loc)) = (w.get(1).and_then(|x| u32::from_str_radix(x, 16).ok()), w.get(2).and_then(|x| u32::from_str_radix(x, 16).ok())) {
                self.world.world_location.insert(world, loc);
                n += 1;
            }
        }
        n
    }

    pub fn in_location(&self, mut loc: u32, within: u32) -> bool {
        let mut depth = 0;
        while depth < 16 && loc != 0 {
            if loc == within {
                return true;
            }
            loc = self.world.parent_location.get(&loc).copied().unwrap_or(0);
            depth += 1;
        }
        false
    }

    /// `loc` or its nearest parent with the keyword.
    pub(crate) fn location_with_keyword(&self, mut loc: u32, keyword: u32) -> u32 {
        let mut depth = 0;
        while depth < 16 && loc != 0 && keyword != 0 {
            if self.world.keywords.get(&loc).is_some_and(|k| k.contains(&keyword)) {
                return loc;
            }
            loc = self.world.parent_location.get(&loc).copied().unwrap_or(0);
            depth += 1;
        }
        if keyword != 0 {
            0
        } else {
            loc
        }
    }

    /// The placed reference a runtime one stands at (itself otherwise).
    pub(crate) fn placed_at(&mut self, mut r: u32) -> u32 {
        for _ in 0..8 {
            let Some(c) = self.created.get(&r).copied() else { break };
            let mut at = c.at;
            if c.at_alias >= 0 {
                // a created alias: where its create-at alias is (filled now, as the game has it); only a
                // real fill helps: a stand-in has no location either, so none is made for this.
                let stand = std::mem::replace(&mut self.placeholder_fills, false);
                self.created.get_mut(&r).unwrap().at_alias = -1;
                at = self.fill(c.quest, c.at_alias);
                self.created.get_mut(&r).unwrap().at = at;
                self.placeholder_fills = stand;
            }
            r = at;
        }
        r
    }

    /// The server's deaths by base (GetDeadCount): every reference the server has dead (`refs` with `dead`: a death in its fight, a
    /// ledgered death, a script's Kill), counted under its `base_of`. The one walk both the dialogue conditions (ModelEnv
    /// `dead_count`, kept until the model changes) and the stage-entry / alias-fill conditions (`condition_value` 84) read.
    pub fn dead_counts(&self) -> BTreeMap<u32, i32> {
        let mut c: BTreeMap<u32, i32> = BTreeMap::new();
        for (&r, _) in self.refs.iter().filter(|(_, st)| st.dead) {
            *c.entry(self.base_of(r)).or_insert(0) += 1;
        }
        c
    }

    /// (r851) `r`'s base as the server rolled it (a placed leveled actor's pick), else its own. (r862) The story's own picks first, then
    /// the process's (sk_sim::packages `picked`: the ones the regions' package lists walk, main.rs notes the ledger's there too), so a
    /// leveled draugr's GetInFaction is its pick's factions wherever its package list already is its pick's: the fresh packages.txt
    /// (exporter fix 0b671460) gave Bleak Falls' 00038E5F (base 000C3B26, factions from leveled list 000A6844) a tree whose Sandbox
    /// node reads GetInFaction, refused as "no NPC record for 000A6844" while its region had the pick (r849's sweep).
    pub fn rolled_base(&self, r: u32) -> u32 {
        self.picked.get(&r).copied().or_else(|| sk_sim::packages::picked(r)).unwrap_or_else(|| self.base_of(r))
    }

    pub fn base_of(&self, r: u32) -> u32 {
        if r == PLAYER_REF {
            return PLAYER_BASE;
        }
        if let Some(c) = self.created.get(&r) {
            return c.base;
        }
        self.world.refs.get(&r).map_or(r, |rf| rf.base)
    }

    /// Can the player talk to this actor (mq-run round 127; the engine's Actor "can talk to player": an Actor.AllowPCDialogue
    /// a script set on the reference or its base wins; else true when the reference or its base carries
    /// defaultAllowPCDialogueScript (its OnLoad is AllowPCDialogue(true): Paarthurnax 0003C57C, Odahviing 00045920, a hagraven
    /// 00039B3E, Durnehviir); else the race's DATA flag Allow PC Dialogue (0x200000: the playable races, DogRace for Barbas;
    /// not ChickenRace, HorseRace, DragonRace, the atronachs). None: not known (no race table, or no race for the base), and the
    /// caller does not refuse on it.
    /// (r1149, 12-30, `SK_TALK_LEVELED_RACE`, default on; =0: as before) A base whose traits are a leveled list's has a race too: races.txt's, the
    /// list's first entry (race_export.py). Sahloknir's 00032D9B takes his from list 0005EACF, so his race was "not known" and 72 talks were
    /// opened with the dragon, before his fight and at its start (leg 06, batch-1230-0132).
    pub fn talks_to_player(&self, r: u32) -> Option<bool> {
        if r == PLAYER_REF {
            return Some(false);
        }
        let base = self.base_of(r);
        for f in [r, base] {
            if let Some(v) = self.refs.get(&f).and_then(|st| st.pc_dialogue) {
                return Some(v);
            }
        }
        let scripted = [r, base].iter().any(|f| {
            self.world.scripts.get(f).is_some_and(|v| v.iter().any(|s| s.eq_ignore_ascii_case("defaultAllowPCDialogueScript")))
        });
        if scripted {
            return Some(true);
        }
        if self.world.race_flags.is_empty() {
            return None;
        }
        let race = match self.traits(base) {
            Some(t) => t.race,
            None if std::env::var("SK_TALK_LEVELED_RACE").map_or(true, |v| v.trim() != "0") => *sk_sim::races::Races::installed().npcs.get(&base)?, // (r1149, 12-30)
            None => return None,
        };
        self.world.race_flags.get(&race).map(|f| f & RACE_ALLOW_PC_DIALOGUE != 0)
    }

    /// (r970) Whether actor `r` can open a door at all: its race has no "Can't Open Doors" flag (a wolf, a skeever). True when the export
    /// has no race flags or no race for it.
    pub fn opens_doors(&self, r: u32) -> bool {
        let base = self.world.refs.get(&r).map_or(r, |x| x.base);
        let race = self.traits(base).map(|t| t.race);
        !race.and_then(|x| self.world.race_flags.get(&x)).is_some_and(|f| f & RACE_CANT_OPEN_DOORS != 0)
    }

    /// A reference's voice type (its base's VTCK through the traits template), 0 when the world export has none (the player).
    pub fn voice_of(&self, r: u32) -> u32 {
        self.traits(self.base_of(r)).map_or(0, |n| n.voice)
    }

    /// The record an actor base's traits (race, sex, voice) come from once templates are followed.
    /// (r851) An NPC's AI data (AIDT: aggression, confidence, energy, morality): its own record's, or its template's where the base takes it
    /// (ACBS template flag 0x10, not the traits' 0x1). None: no record, or a leveled template, whose pick decides.
    pub fn ai_data(&self, base: u32) -> Option<[u8; 4]> {
        let mut it = self.world.npcs.get(&base)?;
        for _ in 0..8 {
            if it.tmpl == 0 || it.tmpl_flags & 0x10 == 0 {
                return it.ai;
            }
            it = self.world.npcs.get(&it.tmpl)?;
        }
        None
    }

    pub(crate) fn traits(&self, base: u32) -> Option<Npc> {
        let mut it = *self.world.npcs.get(&base)?;
        let mut depth = 0;
        while depth < 8 && (it.tmpl_flags & 0x1) != 0 && it.tmpl != 0 {
            it = *self.world.npcs.get(&it.tmpl)?; // a leveled-list template: traits depend on the roll
            depth += 1;
        }
        Some(it)
    }

    /// A flag scripts can change on the actor base (SetEssential...); unset, it's the plugin's ACBS flag.
    /// `actor_flag` without the borrow: a script's setting on the reference, else on its base, else the plugin's ACBS flag.
    pub fn actor_flag_now(&self, r: u32, acbs: u32, which: Flag) -> bool {
        let base = self.base_of(r);
        for f in [r, base] {
            let v = self.refs.get(&f).and_then(|st| match which {
                Flag::Essential => st.essential,
                Flag::Protected => st.protected_flag,
                Flag::Invulnerable => st.invulnerable,
            });
            if let Some(v) = v {
                return v;
            }
        }
        self.world.npcs.get(&base).is_some_and(|n| n.flags & acbs != 0)
    }

    /// An actor's health as a script set it (SetActorValue / DamageActorValue ...); None when no script touched it.
    pub fn scripted_av(&self, r: u32, name: &str) -> Option<f32> {
        self.refs.get(&r).and_then(|st| st.av.get(name).copied())
    }

    pub(crate) fn actor_flag(&mut self, r: u32, acbs: u32, which: Flag) -> bool {
        let base = self.base_of(r);
        for f in [r, base] {
            if let Some(st) = self.refs.get_mut(&f) {
                if let Some(v) = *st.flag(which) {
                    return v;
                }
            }
        }
        self.world.npcs.get(&base).is_some_and(|n| n.flags & acbs != 0)
    }

    pub(crate) fn factions_of(&self, r: u32) -> BTreeSet<u32> {
        let mut out = BTreeSet::new();
        let removed = |fa: u32| self.refs.get(&r).and_then(|st| st.factions.get(&fa)).is_some_and(|&x| x < 0);
        if let Some(fs) = self.world.npc_factions.get(&self.base_of(r)) {
            for &(fa, rank) in fs {
                if rank >= 0 && !removed(fa) {
                    out.insert(fa);
                }
            }
        }
        if let Some(st) = self.refs.get(&r) {
            for (&fa, &rank) in &st.factions {
                if rank >= 0 {
                    out.insert(fa); // added by scripts
                }
            }
        }
        for fa in self.alias_factions_of(r) {
            if !removed(fa) {
                out.insert(fa); // an alias it fills (ALFC)
            }
        }
        out
    }

    /// How two actors' factions regard each other (0 neutral, 1 enemy, 2 ally, 3 friend). A relation set
    /// on either faction counts; any enemy relation wins, then the warmest. None: no faction data.
    pub(crate) fn faction_reaction(&self, r: u32, other: u32) -> Option<i32> {
        if self.world.faction_relations.is_empty() {
            return None;
        }
        let (mine, theirs) = (self.factions_of(r), self.factions_of(other));
        let mut best = 0;
        for (side, others) in [(&mine, &theirs), (&theirs, &mine)] {
            for f in side {
                // (a reaction a script set, Faction.SetEnemy / SetAlly, before the plugin's)
                for o in others.iter() {
                    match self.faction_reactions.get(&(*f, *o)) {
                        Some(1) => return Some(1),
                        Some(&x) => best = best.max(x),
                        None => {}
                    }
                }
                let Some(rels) = self.world.faction_relations.get(f) else { continue };
                for &(o, reaction) in rels {
                    if !others.contains(&o) || self.faction_reactions.contains_key(&(*f, o)) {
                        continue;
                    }
                    if reaction == 1 {
                        return Some(1);
                    }
                    best = best.max(reaction);
                }
            }
        }
        Some(best)
    }

    /// A relationship between two actors (by their bases) that `matches` accepts; `ordered`: `r` must be
    /// its first NPC (the parent, for parent/child associations).
    pub(crate) fn find_relationship(&self, r: u32, other: u32, ordered: bool, matches: &dyn Fn(&Relationship) -> bool) -> Option<Relationship> {
        let mine = self.base_of(r);
        let theirs = if other != 0 { self.base_of(other) } else { 0 };
        for &k in self.relationships_of.get(&mine).map_or(&[][..], |v| v.as_slice()) {
            let rel = self.world.relationships[k];
            let o = if rel.a == mine { rel.b } else { rel.a };
            if ordered && rel.a != mine {
                continue;
            }
            if (theirs == 0 || o == theirs) && matches(&rel) {
                return Some(rel);
            }
        }
        None
    }

    pub(crate) fn relationship_rank(&self, r: u32, other: u32) -> i32 {
        if let Some(v) = self.refs.get(&r).and_then(|st| st.relationships.get(&other)) {
            return *v; // set by a script
        }
        self.find_relationship(r, other, false, &|_| true).map_or(0, |rel| rel.rank)
    }

    fn is_family(&self, rel: &Relationship) -> bool {
        self.world.associations.get(&rel.association).is_some_and(|a| a.0 & 0x1 != 0)
    }

    fn is_parent_child(&self, rel: &Relationship) -> bool {
        self.world.associations.get(&rel.association).is_some_and(|a| lower(&a.1) == "parentchild")
    }

    fn has_keyword(&self, f: u32, kw: u32) -> bool {
        self.world.keywords.get(&f).is_some_and(|k| k.contains(&kw))
    }

    fn is_type(&self, f: u32, t: &str) -> bool {
        self.world.types.get(&f).is_some_and(|x| x == t)
    }

    /// The value of one condition function for a subject; None if the function isn't implemented.
    fn condition_value(&mut self, quest: u32, c: &Condition, s: u32) -> Option<f32> {
        let mut p1 = c.p1;
        if c.use_aliases {
            p1 = self.fill(quest, c.p1 as i32); // parameter names an alias of this quest
        }
        let r = self.world.refs.get(&s).cloned();
        let base = self.base_of(s);
        let npc = self.world.npcs.get(&base).copied();
        let traits = self.traits(base);
        let b = |v: bool| Some(if v { 1.0f32 } else { 0.0 });
        let found: Option<Option<f32>> = match c.func {
            629 if !self.cpp_compat => Some(Some(self.quest_vars.get(&(p1, c.var.clone())).copied().unwrap_or(0.0))), // GetVMQuestVariable
            1 => {
                // GetDistance (the arm64 build fuses the sums into multiply-adds)
                let o = self.world.refs.get(&p1);
                Some(match (&r, o) {
                    (Some(r), Some(o)) => {
                        let (dx, dy, dz) = (r.pos[0] - o.pos[0], r.pos[1] - o.pos[1], r.pos[2] - o.pos[2]);
                        Some(dz.mul_add(dz, dx.mul_add(dx, dy * dy)).sqrt())
                    }
                    _ => Some(1e9),
                })
            }
            18 => Some(Some((self.game_days().rem_euclid(1.0) * 24.0) as f32)), // GetCurrentTime: the hour on the world clock
            46 => Some(b(self.refs.entry(s).or_default().dead)),           // GetDead
            // GetDeadCount(actor base): the server's deaths of that base (`dead_counts`, the dialogue's count too). r544: unserved, it
            // passed as unknown, so MQ304 5's entries 3-6 (`GetDeadCount(<hero>) >= 1`: Sovngarde's dead heroes) ran for any party
            // and MQ302 alias 52's fill condition passed every candidate. Every NPC and fight is the server's: its deaths are the count
            84 => Some(Some(if p1 != 0 { self.dead_counts().get(&p1).copied().unwrap_or(0) as f32 } else { 0.0 })),
            // GetItemCount, from the server's record of the holder's items (on the player: the party's, questitems.rs `set_party_item`),
            // as the lines' conditions read it (ModelEnv `item_count`). r540: unserved, it passed as unknown, and MQ204 200's log entry 1
            // (GetItemCount Elder Scroll 0002D513 >= 1 on the player: Fragment_63 -> 205, the skip) ran for a party with no scroll, so
            // MQ205 went 10 -> 100 in one tick and nobody ever took the scroll in Blackreach (leg 10, batch-1210-0252)
            47 => Some(Some(self.refs.get(&s).and_then(|st| st.items.get(&p1)).copied().unwrap_or(0) as f32)),
            56 => Some(b(self.quests.get(&p1).is_some_and(|q| q.running))), // GetQuestRunning
            58 => Some(Some(self.quests.get(&p1).map_or(0, |q| q.stage) as f32)), // GetStage
            59 => Some(b(self.quests.get(&p1).is_some_and(|q| q.done.contains(&(c.p2 as i32))))), // GetStageDone
            66 | 289 | 590 => Some(Some(0.0)), // GetShouldAttack, IsInCombat, IsInScene
            // GetInCell (mq-run round 176: where the server has the subject; the player is the party, as the sim's conditions'
            // `party_cells`. Before, the placement's cell only: the player has none, so MQ103 180's log entry -- GetInCell
            // BleakFallsBarrow02 on the player, Fragment_87, which enables the way out -- never ran with the party in the barrow)
            67 => Some(b(self.subject_cells(s).contains(&p1))),
            69 => Some(b(traits.is_some_and(|t| t.race == p1))),   // GetIsRace
            70 => Some(b(traits.is_some_and(|t| (t.flags & 0x1) == p1))), // GetIsSex (0 male, 1 female)
            71 => {
                // GetInFaction
                if self.refs.entry(s).or_default().factions.contains_key(&p1) {
                    Some(Some(1.0))
                } else {
                    let any = self.world.npc_factions.get(&base).is_some_and(|fs| fs.iter().any(|&(fa, rank)| fa == p1 && rank >= 0)) || self.in_alias_faction(s, p1);
                    Some(Some(if any { 1.0 } else { 0.0 }))
                }
            }
            72 => Some(b(base == p1 || s == p1)), // GetIsID
            74 => Some(Some(*self.globals.entry(p1).or_insert(0.0))), // GetGlobalValue
            80 => Some(Some(npc.map_or(1, |n| n.level.max(1)) as f32)), // GetLevel
            136 => Some(b(s == p1)), // GetIsReference
            180 | 181 => {
                // HasSameEditorLocAsRef(ref, keyword), HasSameEditorLocAsRefAlias(alias, keyword):
                // "same location" at the level the keyword names (the same hold for LocTypeHold...)
                let other = if c.func == 180 { p1 } else { self.fill(quest, c.p1 as i32) };
                let ml = self.editor_location(s);
                let mine = self.location_with_keyword(ml, c.p2);
                let tl = self.editor_location(other);
                let theirs = self.location_with_keyword(tl, c.p2);
                Some(b(mine != 0 && mine == theirs))
            }
            258 if !self.world.relationships.is_empty() => {
                // HasAssociationType(actor, association)
                Some(b(p1 != 0 && self.find_relationship(s, p1, false, &|rel| rel.association == c.p2).is_some()))
            }
            259 if !self.world.relationships.is_empty() => {
                // HasFamilyRelationship(actor)
                let me: &Model = self;
                Some(b(p1 != 0 && me.find_relationship(s, p1, false, &|rel| me.is_family(rel)).is_some()))
            }
            261 if !self.world.relationships.is_empty() => {
                // HasParentRelationship(actor): the subject is the actor's parent
                let me: &Model = self;
                Some(b(p1 != 0 && me.find_relationship(s, p1, true, &|rel| me.is_parent_child(rel)).is_some()))
            }
            300 => {
                // IsInInterior (round 176: the subject's cells, as GetInCell)
                let cs = self.subject_cells(s);
                Some(b(cs.iter().any(|c| self.world.cells.get(c).is_some_and(|c| c.interior))))
            }
            310 => {
                // GetInWorldspace (round 176: the subject's cells, as GetInCell)
                let cs = self.subject_cells(s);
                Some(b(cs.iter().any(|c| self.world.cells.get(c).is_some_and(|c| c.world == p1))))
            }
            353 => Some(b(s == PLAYER_REF || self.is_type(s, "ACHR"))), // IsActor
            354 => Some(b(self.actor_flag(s, 0x2, Flag::Essential))),    // IsEssential
            365 if !self.world.race_flags.is_empty() => {
                // IsChild (the race's child flag)
                let rf = traits.and_then(|t| self.world.race_flags.get(&t.race));
                Some(b(rf.is_some_and(|f| f & 0x4 != 0)))
            }
            359 | 565 => {
                // GetInCurrentLoc (the subject's current location), GetIsEditorLocation (its editor location)
                let l = if c.func == 359 { self.current_location(s) } else { self.editor_location(s) };
                Some(b(self.in_location(l, p1)))
            }
            360 | 567 => {
                // GetInCurrentLocAlias, GetIsEditorLocAlias
                let l = if c.func == 360 { self.current_location(s) } else { self.editor_location(s) };
                let within = self.fill(quest, c.p1 as i32);
                Some(b(self.in_location(l, within)))
            }
            403 => Some(Some(self.relationship_rank(s, p1) as f32)), // GetRelationshipRank
            426 if self.voices && traits.is_some() => {
                // GetIsVoiceType(voice type or form list of them)
                let t = traits.unwrap();
                let l = self.world.lists.entry(p1).or_default();
                Some(b(t.voice != 0 && (t.voice == p1 || l.contains(&t.voice))))
            }
            444 => {
                // GetInCurrentLocFormList
                let l = self.world.lists.entry(p1).or_default().clone();
                let mut hit = false;
                for loc in l {
                    let el = self.current_location(s);
                    if self.in_location(el, loc) {
                        hit = true;
                        break;
                    }
                }
                Some(b(hit))
            }
            449 => self.faction_reaction(s, p1).map(|v| Some(v as f32)), // GetFactionRelation
            476 => Some(b(self.actor_flag(s, 0x800, Flag::Protected))),  // IsProtected
            503 => {
                // GetAllowWorldInteractions (sk-sim conditions.rs, 0x1402F48B0): 1 unless an actor whose running package lacks
                // interrupt flag 0x200 (a favor in progress is not known to the model: none). A running package the server
                // doesn't know: unknown (passes, counted)
                if npc.is_none() {
                    Some(Some(1.0))
                } else {
                    match self.running_packages.get(&s) {
                        Some(Some(p)) => Some(b(p.interrupt_flags & 0x200 != 0)),
                        Some(None) => Some(Some(1.0)),
                        None => None,
                    }
                }
            }
            555 => Some(Some(1.0)), // HasLoaded3D (servable)
            560 => Some(b(self.has_keyword(s, p1) || self.has_keyword(base, p1))), // HasKeyword
            563 => {
                // LocationHasRefType: the location (or the subject's) has a reference in that role
                let loc = if self.is_type(s, "LCTN") { s } else { self.editor_location(s) };
                Some(b(self.ref_types_in_location.contains(&(loc, p1))))
            }
            561 => Some(b(self.world.ref_types.get(&s).is_some_and(|v| v.contains(&p1)))), // HasRefType
            562 => {
                // LocationHasKeyword: the subject's location (or the subject, if it is a location)
                let loc = if self.is_type(s, "LCTN") { s } else { self.editor_location(s) };
                Some(b(self.has_keyword(loc, p1)))
            }
            566 => {
                let f = self.fill(quest, c.p1 as i32); // GetIsAliasRef
                Some(b(f == s))
            }
            576 => self.event_data(c), // GetEventData(function, member, data)
            641 => Some(b(npc.is_some_and(|n| n.flags & 0x20 != 0))), // IsUnique
            650 => {
                // IsLinkedTo(ref, keyword)
                Some(Some(match &r {
                    None => 0.0,
                    Some(r) => {
                        if r.links.iter().any(|&(kw, target)| target == p1 && kw == c.p2) {
                            1.0
                        } else {
                            0.0
                        }
                    }
                }))
            }
            // GetIsFlying: only an actor a script grounded (SetAllowFlying false), `LANDING_S` after; anything else is refused (the
            // flight states live in the games' engines: AI.md 594)
            // (rounds 91 + 98 merged) an actor the server is flying (`flying`, state not 0) reads 1; otherwise round 91's grounded rule
            594 => {
                if self.flight_on && self.flying_state(s) != 0 {
                    Some(Some(1.0))
                } else {
                    self.grounded(s).then_some(Some(0.0))
                }
            }
            // IsBleedingOut: only a story actor the server's fight struck down and kept (`bleeding`); anything else is refused
            580 => self.bleeding_out(s).then_some(Some(1.0)),
            651 => {
                // GetKeywordDataForCurrentLocation
                let l = self.editor_location(s);
                Some(Some(self.keyword_data.get(&(l, p1)).copied().unwrap_or(0) as f32))
            }
            _ => None,
        };
        match found {
            Some(v @ Some(_)) => v,
            _ => {
                *self.conditions_unknown.entry(c.func).or_insert(0) += 1; // not implemented, or the export lacks its data
                None
            }
        }
    }

    /// GetEventData(function, member, data): p1 = function | member << 16, p2 = the data. Some(None):
    /// a function it doesn't know (counted as unknown).
    fn event_data(&mut self, c: &Condition) -> Option<Option<f32>> {
        let ev = self.event.clone()?;
        let m = member(c.p1 >> 16);
        if c.p1 & 0xFFFF == 2 {
            if let Some(v) = ev.values.get(&m) {
                return Some(Some(*v)); // GetValue
            }
        }
        let Some(&form) = ev.forms.get(&m) else { return Some(Some(0.0)) }; // the event has no such data
        let fbase = self.base_of(form);
        let b = |v: bool| Some(Some(if v { 1.0f32 } else { 0.0 }));
        match c.p1 & 0xFFFF {
            0 => b(form == c.p2 || fbase == c.p2), // GetIsID
            1 => {
                // IsInList
                let l = self.world.lists.entry(c.p2).or_default();
                b(l.contains(&form) || l.contains(&fbase))
            }
            3 => b(self.has_keyword(form, c.p2) || self.has_keyword(fbase, c.p2)), // HasKeyword
            4 => self.world.values.get(&fbase).map(|v| Some(*v as f32)), // GetItemValue (None: unknown)
            _ => None,
        }
    }

    /// (r542) The reference a run-on-quest-alias condition (CTDA run-on 5, the alias in parameter 3) is read on: the condition's
    /// quest's alias, filled as `fill` fills it. None: an empty alias, or one holding a stand-in (the server does not know it).
    fn run_on_alias(&mut self, quest: u32, c: &Condition) -> Option<u32> {
        if quest == 0 {
            return None;
        }
        let r = self.fill(quest, c.p3);
        (r != 0 && !self.placeholder_refs.contains(&r)).then_some(r)
    }

    /// (r542) Why `evaluate` would pass one condition without knowing it, as the model stands now: `Some("run_on")` for a run-on
    /// it cannot resolve (1 target, 3 combat target, 4 linked ref, 6 package data, or 7 with no such event member: passed and NOT
    /// counted), `Some("alias_empty")` for run-on 5 on an empty or stand-in alias (passed, counted), `Some("func")` for a function `condition_value` does not serve (passed, counted). None: known.
    /// Read-only: `conditions_unknown` is left as it was.
    /// `event`: read as a Story Manager condition of that event type (its data members unknown here: GetEventData reads 0).
    pub fn condition_unknown_why(&mut self, quest: u32, c: &Condition, subject: u32, event: Option<&str>) -> Option<&'static str> {
        let outer = self.event.take();
        self.event = event.map(|ty| StoryEvent { ty: ty.to_string(), ..Default::default() }).or(outer.clone());
        let why = self.condition_unknown_why_now(quest, c, subject);
        self.event = outer;
        why
    }

    fn condition_unknown_why_now(&mut self, quest: u32, c: &Condition, subject: u32) -> Option<&'static str> {
        let mut subj = if c.run_on == 2 { c.reference } else { subject };
        let mut known = c.run_on == 0 || c.run_on == 2;
        if c.run_on == 7 {
            if let Some(&m) = self.event.as_ref().and_then(|e| e.forms.get(&member(c.p3 as u32))) {
                subj = m;
                known = true;
            }
        }
        if c.run_on == 5 {
            match self.run_on_alias(quest, c) {
                Some(r) => {
                    subj = r;
                    known = true;
                }
                None => return Some("alias_empty"),
            }
        }
        if !known {
            return Some("run_on");
        }
        let saved = self.conditions_unknown.clone();
        let v = self.condition_value(quest, c, subj);
        self.conditions_unknown = saved;
        v.is_none().then_some("func")
    }

    /// Evaluates plugin conditions with `subject` as the subject (OR binds tighter than AND).
    pub fn evaluate(&mut self, quest: u32, conds: &[Condition], subject: u32) -> bool {
        let (mut all, mut any) = (true, false);
        for (k, c) in conds.iter().enumerate() {
            let mut subj = if c.run_on == 2 { c.reference } else { subject }; // 2: a specific reference
            let mut known = c.run_on == 0 || c.run_on == 2;
            if c.run_on == 7 {
                // 7: a member of the story event being dispatched
                if let Some(&m) = self.event.as_ref().and_then(|e| e.forms.get(&member(c.p3 as u32))) {
                    subj = m;
                    known = true;
                }
            }
            if c.run_on == 5 {
                // 5: the condition's quest's alias (r542; an empty or stand-in alias stays unknown, counted)
                match self.run_on_alias(quest, c) {
                    Some(r) => {
                        subj = r;
                        known = true;
                    }
                    None => *self.conditions_unknown.entry(c.func).or_insert(0) += 1,
                }
            }
            let mut pass = true; // unknown functions and run-ons pass (counted)
            if known {
                if let Some(v) = self.condition_value(quest, c, subj) {
                    let want = if c.global != 0 { *self.globals.entry(c.global).or_insert(0.0) } else { c.value };
                    pass = match c.op {
                        0 => v == want,
                        1 => v != want,
                        2 => v > want,
                        3 => v >= want,
                        4 => v < want,
                        5 => v <= want,
                        _ => true,
                    };
                }
            }
            any = any || pass;
            if !c.or_next || k + 1 == conds.len() {
                // end of an OR group
                all = all && any;
                any = false;
            }
        }
        all
    }

    /// The references a "== 1" test names outright: GetIsReference, GetIsID (placed refs of that base),
    /// HasRefType, GetInFaction (placed actors of the faction's NPCs).
    fn names(&mut self, c: &Condition, out: &mut Vec<u32>) -> bool {
        match c.func {
            136 => out.push(c.p1),
            72 => {
                if let Some(v) = self.refs_by_base.get(&c.p1) {
                    out.extend_from_slice(v);
                }
                if self.world.refs.contains_key(&c.p1) {
                    out.push(c.p1);
                }
            }
            561 => {
                if let Some(v) = self.refs_by_ref_type.get(&c.p1) {
                    out.extend_from_slice(v);
                }
            }
            71 => {
                let npcs = self.npcs_by_faction.entry(c.p1).or_default().clone();
                for npc in npcs {
                    if let Some(v) = self.refs_by_base.get(&npc) {
                        out.extend_from_slice(v);
                    }
                }
                for r in self.alias_faction_members(c.p1) {
                    if !out.contains(&r) {
                        out.push(r); // in it by an alias it fills (ALFC)
                    }
                }
            }
            _ => return false,
        }
        true
    }

    fn find_matching(&mut self, quest: u32, alias: i32, conds: &[Condition]) -> u32 {
        // Narrow the candidates with the most selective subject condition, then test them all.
        let wants = |c: &Condition| c.run_on == 0 && c.op == 0 && c.value == 1.0 && c.global == 0 && !c.use_aliases;
        let mut candidates: Vec<u32> = Vec::new();
        // An OR group made only of such tests ("is Lucan OR is Camilla"): their union.
        let mut k = 0;
        while k < conds.len() && candidates.is_empty() {
            let mut end = k;
            while end + 1 < conds.len() && conds[end].or_next {
                end += 1; // the group is [k, end] (a last OR has no partner)
            }
            if end != k {
                let mut group = Vec::new();
                let mut all = true;
                let mut j = k;
                while j <= end && all {
                    all = wants(&conds[j]) && self.names(&conds[j], &mut group);
                    j += 1;
                }
                if all {
                    candidates = group;
                }
            }
            k = end + 1;
        }
        for c in conds {
            // else one such test on its own
            if !candidates.is_empty() {
                break;
            }
            if wants(c) && !c.or_next && self.names(c, &mut candidates) {
                break;
            }
        }
        if candidates.is_empty() && self.bindings.entry(quest).or_default().location_aliases.contains(&alias) {
            candidates = self.locations.clone(); // a location alias: conditions are about locations
        }
        if candidates.is_empty() {
            for c in conds {
                // an actor condition: search the placed actors
                if c.run_on == 0 && matches!(c.func, 69 | 80 | 46 | 353 | 641 | 71) {
                    candidates = self.actors.clone();
                    break;
                }
            }
        }
        if candidates.is_empty() {
            self.fill_no_candidates += 1;
            return 0;
        }
        let taken: BTreeSet<u32> = self.quests.entry(quest).or_default().fills.iter().filter(|(&al, &f)| al != alias && f != 0).map(|(_, &f)| f).collect();
        let r = self.first_match(quest, conds, &candidates, &taken);
        if r != 0 {
            return r;
        }
        self.fill_none_matched += 1;
        for c in conds {
            // diagnose with the first candidate: which condition rejects it?
            if self.evaluate(quest, std::slice::from_ref(c), candidates[0]) {
                continue;
            }
            *self.failed_by.entry(c.func).or_insert(0) += 1;
            break;
        }
        0
    }

    fn start_with_event(&mut self, vm: Option<&mut Vm>, quest: u32, ev: &StoryEvent) -> bool {
        if self.quests.entry(quest).or_default().running {
            return false;
        }
        let prev = std::mem::replace(&mut self.event, Some(ev.clone()));
        let b = self.bindings.get(&quest).cloned();
        let mut ok = true;
        if let Some(b) = &b {
            // Its own Story Manager conditions (about the player and the event), then every event alias
            // must get its data (and pass that alias's conditions).
            ok = self.evaluate(quest, &b.start_conditions, PLAYER_REF);
            for (alias, m) in &b.event_fills {
                if !ok {
                    break;
                }
                let f = ev.forms.get(m).copied();
                ok = f.is_some_and(|f| f != 0);
                if ok {
                    if let Some(conds) = b.conditions.get(alias) {
                        ok = self.evaluate(quest, conds, f.unwrap());
                    }
                }
            }
        }
        self.event = prev;
        let Some(vm) = vm else { return ok };
        if !ok {
            return false;
        }
        if let Some(b) = &b {
            for (alias, m) in &b.event_fills {
                let form = ev.forms[m];
                self.quests.entry(quest).or_default().fills.insert(*alias, form);
                if self.placeholder_refs.contains(&form) {
                    // the sender's own stand-in, passed on: still a placeholder
                    self.placeholders += 1;
                    self.fill_kind("placeholder");
                    self.placeholder_aliases.push((quest, *alias));
                } else {
                    self.fill_kind("story event");
                }
            }
        }
        self.story_starts += 1;
        let line = format!("story {} starts {}", ev.ty, self.name(quest));
        self.event_line(line);
        // (bench world-encounters, 12-23) before OnInit and the start-up stage, as the aliases are the engine's by then
        if self.sm_created_actors && self.create_start_actors(quest) > 0 && self.sm_match_fills {
            self.fill_start_matches(quest);
        }
        self.sm_starting = Some(quest);
        self.start(vm, quest);
        self.sm_starting = None; // (a Run Once quest that ran does not start: nothing took it)
        true
    }

    /// (started a quest, consumed the event); no vm: a dry run.
    fn try_story_node(&mut self, mut vm: Option<&mut Vm>, node: u32, ev: &StoryEvent, only: u32, started: &mut Vec<u32>) -> (bool, bool) {
        let Some(n) = self.story_nodes.get(&node).cloned() else { return (false, false) };
        if n.kind == 'E' && n.event != ev.ty {
            return (false, false);
        }
        let prev = std::mem::replace(&mut self.event, Some(ev.clone()));
        let pass = self.evaluate(0, &n.conditions, PLAYER_REF);
        self.event = prev;
        if !pass {
            return (false, false);
        }
        if n.kind == 'Q' {
            // Quest flags (DNAM high half): 0x2 shares the event (siblings still get it), 0x4 start up to MNAM quests.
            let shares = n.flags & (0x2 << 16) != 0;
            let limit = if (n.flags & (0x4 << 16)) != 0 && n.num_quests != 0 { n.num_quests as usize } else { 1 };
            let mut count = 0usize;
            // (mq-run round 222) a quest the export has no record of (tools/re/quest_catalog.py writes a quest's block, with its Story
            // Manager conditions SC and its aliases, only for a quest with scripts): its start conditions and alias fills are unknown,
            // so the server cannot tell that the engine would start it. It still starts (as before), but it does not take the event
            // from the nodes after it. Before, DLC1NPCCommentary03 02015AA5 (no scripts, quest node 0004C729 with no conditions of its
            // own) started on every SCPT event that reached it and swallowed High Hrothgar's sparring box 0010C046 event
            // (MQSkyHavenSparringKeyword 0010C043) before node 0010C044 could start MQHighHrothgarTraining1/2/3; the engine started
            // Training1 (batch-1202-0836, Freya's game). SK_SM_UNKNOWN_QUEST_SHARES=0: off (an unknown quest takes the event).
            let unknown_shares = std::env::var("SK_SM_UNKNOWN_QUEST_SHARES").map_or(true, |v| v != "0");
            let mut known = 0usize;
            for &(quest, _) in &n.quests {
                if (only != 0 && quest != only) || !self.start_with_event(vm.as_deref_mut(), quest, ev) {
                    continue;
                }
                started.push(quest);
                count += 1;
                if !unknown_shares || self.bindings.contains_key(&quest) {
                    known += 1;
                }
                if count >= limit {
                    break;
                }
            }
            return (count > 0, known > 0 && !shares);
        }
        let mut any = false; // event and branch nodes: children in order until one takes the event
        let children = self.story_children.entry(node).or_default().clone();
        for child in children {
            let (s, consumed) = self.try_story_node(vm.as_deref_mut(), child, ev, only, started);
            any = any || s;
            if consumed {
                return (true, true);
            }
        }
        (any, false)
    }

    /// Dispatches a story event the way the game does: event node, then branch and quest nodes in order,
    /// each behind its conditions. Returns the quests it started.
    /// The base object whose scripts (and their property values) a placed reference of `base` runs: an NPC whose template data
    /// flags have Use Script (ACBS 0x200) takes its template's, through the chain (TESNPC's template rule), to the first NPC that
    /// does not, or whose template is a leveled list (its pick is not exported: the chain stops at the last NPC). Mirmulnir's base
    /// 0001CA05 has no VMAD of its own; its template 000FAE86 carries DragonActorScript (deathFXrange, the soul's absorb sequence),
    /// so on the server the dragon's death ran only its alias's script and MQ104 85 and 90 came first from a game's report
    /// (mq-run round 20). Anything else: `base` itself.
    pub fn script_base(&self, base: u32) -> u32 {
        const USE_SCRIPT: u32 = 0x200;
        let mut b = base;
        for _ in 0..8 {
            let Some(n) = self.world.npcs.get(&b) else { break };
            if n.tmpl_flags & USE_SCRIPT == 0 || n.tmpl == 0 || !self.world.npcs.contains_key(&n.tmpl) {
                break;
            }
            b = n.tmpl;
        }
        b
    }

    pub fn send_story_event(&mut self, vm: &mut Vm, ev: &StoryEvent) -> Vec<u32> {
        let mut started = Vec::new();
        let roots = self.story_children.entry(0).or_default().clone();
        for root in roots {
            if self.try_story_node(Some(&mut *vm), root, ev, 0, &mut started).1 {
                break;
            }
        }
        self.sm_started.extend(started.iter().copied());
        started
    }

    /// Starts a quest through its story event, as the game would: an event of its type that scripts
    /// sent, or for location changes (CLOC) the player entering the first location the conditions
    /// accept. False if no event reaches it (the caller can still start it cold).
    pub fn start_from_story(&mut self, vm: &mut Vm, quest: u32) -> bool {
        let Some(b) = self.bindings.get(&quest) else { return false };
        if b.start_event.is_empty() || self.story_nodes.is_empty() {
            return false;
        }
        let ty = b.start_event.clone();
        if self.quests.entry(quest).or_default().running {
            return false;
        }
        let roots = self.story_children.entry(0).or_default().clone();
        let reaches = |m: &mut Model, ev: &StoryEvent| {
            // a dry run: would this event start the quest?
            let mut started = Vec::new();
            roots.iter().any(|&root| m.try_story_node(None, root, ev, quest, &mut started).0)
        };
        let start = |m: &mut Model, vm: &mut Vm, ev: &StoryEvent| {
            let mut started = Vec::new();
            roots.iter().any(|&root| m.try_story_node(Some(&mut *vm), root, ev, quest, &mut started).0)
        };
        let real = |m: &Model, ev: &StoryEvent| ev.forms.values().all(|&f| f == PLAYER_REF || m.world.types.contains_key(&f)); // no stand-ins
        let sent: Vec<StoryEvent> = self.story_events_sent.iter().rev().cloned().collect();
        for ev in &sent {
            // events scripts really sent
            if ev.ty == ty && real(self, ev) && reaches(self, ev) {
                return start(self, vm, ev);
            }
        }
        if ty == "CLOC" {
            // the player arriving somewhere: the first location the tree accepts
            let locations = self.locations.clone();
            for loc in locations {
                let ev = StoryEvent { ty: "CLOC".into(), forms: [("R1".to_string(), PLAYER_REF), ("L2".to_string(), loc)].into_iter().collect(), values: BTreeMap::new() };
                if reaches(self, &ev) {
                    return start(self, vm, &ev);
                }
            }
        }
        false
    }

    /// Quest flow: Start runs OnInit (its scripts, then its aliases'), then sets the quest's start-up stage (the
    /// lowest flagged Start Up), as the engine does.
    pub fn start(&mut self, vm: &mut Vm, quest: u32) -> bool {
        self.start_except(vm, quest, None)
    }

    /// `start`, but not setting the start-up stage if it is `except` (the stage being set is that one).
    fn start_except(&mut self, vm: &mut Vm, quest: u32, except: Option<i32>) -> bool {
        let qs = self.quests.entry(quest).or_default();
        if qs.running {
            return true;
        }
        if qs.stopped && self.run_once.contains(&quest) {
            return false; // (Run Once: it ran and stopped; the engine's Start fails)
        }
        if qs.stopped {
            // A stopped quest starting again starts anew (the engine resets it: no stage done, stage 0, objectives cleared), so its
            // start-up stage runs again. MQCallDragon (repeatable, Story Manager) stops itself in 200 after every Call Dragon.
            qs.done.clear();
            qs.stage = 0;
            qs.objectives.clear();
            qs.completed = false;
            qs.stopped = false;
        }
        qs.running = true;
        qs.initialized = true;
        let line = format!("start {}", self.name(quest));
        self.event_line(line);
        // (r1025) before OnInit and any stage, as the aliases are the engine's by then; the Story Manager's own start has made them above
        if self.sm_starting.take() != Some(quest) && self.created_at_start {
            self.create_start_actors(quest);
        }
        vm.send_event(self, Handle::form(quest), "OnInit", Vec::new());
        let aliases: Vec<i32> = self.bindings.get(&quest).map(|b| b.alias_scripts.keys().copied().collect()).unwrap_or_default();
        for alias in aliases {
            vm.send_event(self, Handle { form: quest, alias }, "OnInit", Vec::new());
        }
        self.quests_started.push(quest);
        if let Some(&stage) = self.startup_stage.get(&quest).filter(|&&s| Some(s) != except) {
            self.set_stage(vm, quest, stage);
        }
        true
    }

    /// A quest as the session's start save has it (savefile.rs `SavedQuest`: the seed every game loads), set without running anything:
    /// its done stages (the current stage the highest, as SetStage never lowers it), running or not, completed, and stopped when it
    /// ran before (the save's QUEST_ALREADY_RUN: a Run Once quest then never starts again, as EnsureQuestStarted refuses it). A running
    /// one gets OnInit on its scripts as a restored one does (`Story::restore` through SetStage), so its script instances exist.
    /// (mq-run round 223) A location keyword value as the campaign's start save has it (savefile.rs `read_location_data`), as if the
    /// script that set it (`Location.SetKeywordData`) had run here: CWScript's hold owners (CWOwner) on a seeded server.
    pub fn seed_keyword_data(&mut self, location: u32, keyword: u32, value: f32) {
        self.keyword_data.insert((location, keyword), value.round() as i32);
    }

    /// The location keyword value scripts set (0: none).
    pub fn keyword_data_of(&self, location: u32, keyword: u32) -> i32 {
        self.keyword_data.get(&(location, keyword)).copied().unwrap_or(0)
    }

    pub fn seed_quest(&mut self, vm: &mut Vm, quest: u32, running: bool, completed: bool, already_run: bool, done: &[i32]) {
        if running {
            let run = self.run_fragments;
            self.run_fragments = false;
            let startup = self.startup_stage.remove(&quest); // (the save's own stages say whether its start-up stage ran)
            self.start(vm, quest);
            if let Some(s) = startup {
                self.startup_stage.insert(quest, s);
            }
            self.run_fragments = run;
        }
        let qs = self.quests.entry(quest).or_default();
        qs.done.extend(done.iter().copied());
        if let Some(&top) = done.iter().max() {
            qs.stage = qs.stage.max(top);
        }
        qs.completed |= completed;
        if !running {
            qs.running = false;
            qs.stopped |= already_run;
        }
    }

    /// Quest flow: Stop. The quest is no longer running and its Shut Down stage (INDX flag 0x04), if it has one not yet done, is
    /// set, as the engine does when a quest stops (Quest.Stop, a scene's Stop Quest on End). MQGreybeardCall's 200 deletes its
    /// look targets. False if it was not running.
    pub fn stop_quest(&mut self, vm: &mut Vm, quest: u32) -> bool {
        if !self.quests.entry(quest).or_default().running {
            return false;
        }
        if let Some(&stage) = self.shutdown_stage.get(&quest) {
            self.set_stage(vm, quest, stage); // (while it still runs: SetStage on a stopped quest would start it again; a done stage does nothing)
        }
        let qs = self.quests.entry(quest).or_default();
        qs.running = false;
        qs.stopped = true;
        let line = format!("stop {}", self.name(quest));
        self.event_line(line);
        true
    }

    /// Loads dialogue.txt (tools/re/dialogue_export.py) for the infos' fragments: the INFO scripts and their
    /// property values (`S` / `P`, as in world.txt), the fragment functions (`IF`) and each info's quest (`D`, `I`).
    pub fn load_dialogue(&mut self, path: &str) -> Result<(), String> {
        let lines = read_lines(path).ok_or_else(|| format!("cannot open {path}"))?;
        let mut topic_quest: BTreeMap<u32, u32> = BTreeMap::new();
        let w = &mut self.world;
        for line in &lines {
            let mut t = Tok::new(line);
            let tag = t.word();
            let a = t.word();
            let ha = parse_hex(&a);
            match tag.as_str() {
                "D" => {
                    t.word(); // editor id
                    if let Some(q) = t.next().and_then(|f| f.strip_prefix("quest=")) {
                        topic_quest.insert(ha, parse_hex(q));
                    }
                }
                "I" => {
                    let topic = t.hex();
                    Rc::make_mut(&mut w.types).insert(ha, "INFO".into());
                    if let Some(&q) = topic_quest.get(&topic) {
                        w.info_quests.insert(ha, q);
                    }
                }
                "IF" => {
                    let script = t.word();
                    let mut begin = None;
                    let mut end = None;
                    while let Some(f) = t.next() {
                        if let Some(v) = f.strip_prefix("begin=").filter(|v| *v != "-") {
                            begin = Some(v.to_string());
                        } else if let Some(v) = f.strip_prefix("end=").filter(|v| *v != "-") {
                            end = Some(v.to_string());
                        }
                    }
                    w.info_fragments.insert(ha, (script, begin, end));
                }
                "S" => {
                    let s = t.word();
                    let v = w.scripts.entry(ha).or_default();
                    if !v.iter().any(|x| lower(x) == lower(&s)) {
                        v.push(s);
                    }
                }
                "P" => {
                    let (b, c) = (t.word(), t.word());
                    if let Some(v) = parse_value(&mut t) {
                        w.props.entry(ha).or_default().entry(lower(&b)).or_default().insert(lower(&c), v);
                    }
                }
                _ => {}
            }
        }
        Ok(())
    }

    /// The TopicInfo event (SkyrimVR.exe SE 25075 -> ScriptEventSourceHolder +0xEC8, docs/re/AI.md 14.7): an info's
    /// Begin fragment when its line starts, its End fragment when the line ends, called with the speaker as
    /// `akSpeakerRef` on the info's fragment script. A fragment's SetStage is how a dialogue choice advances a quest.
    /// False when the info has no such fragment.
    /// (mq-run round 203) The server's conversation with `actor` ended (its own conversation state, not a line report's speaker).
    pub fn conversation_ended(&mut self, actor: u32) {
        if actor != 0 {
            *self.conv_ends.entry(actor).or_default() += 1;
        }
    }

    /// (mq-run round 203) How many of `actor`'s lines and conversations have ended: a ForceGreet scene action is done when it moves on.
    pub fn talk_ends(&self, actor: u32) -> u64 {
        self.line_ends.get(&actor).copied().unwrap_or(0) + self.conv_ends.get(&actor).copied().unwrap_or(0)
    }

    /// (mq-run round 294) The count a ForceGreet scene action on `actor` waits to move on: its conversations that ended with a
    /// line picked (`greet_silent_end`), else `talk_ends` (rounds 196/203).
    pub fn greet_ends(&self, actor: u32) -> u64 {
        if self.greet_silent_end {
            self.conv_ends.get(&actor).copied().unwrap_or(0)
        } else {
            self.talk_ends(actor)
        }
    }

    pub fn run_topic_info(&mut self, vm: &mut Vm, info: u32, speaker: u32, end: bool) -> bool {
        if end && speaker != 0 {
            *self.line_ends.entry(speaker).or_default() += 1;
        }
        let Some((script, begin, fin)) = self.world.info_fragments.get(&info).cloned() else { return false };
        let Some(function) = (if end { fin } else { begin }) else { return false };
        let line = format!("topicinfo {info:08X} {} {speaker:08X}", if end { "end" } else { "begin" });
        self.event_line(line);
        let cls = self.class_of(speaker);
        let who = if speaker == 0 { Value::none() } else { Value::obj(Handle::form(speaker), if cls.is_empty() { "ObjectReference" } else { &cls }) };
        vm.call(self, Handle::form(info), &script, &function, vec![who])
    }

    /// A fragment property answered by a stand-in (no `FP` line for that fragment script): said once per form, script, property.
    fn stand_in_used(&mut self, form: u32, script: &str, prop: &str, value: u32) {
        if self.frag_stand_ins.insert((form, script.to_string(), prop.to_string())) {
            println!("papyrus: {form:08X} {script}.{prop}: not in the export (scenes.txt FP); a stand-in gives {value:08X}");
        }
    }

    /// The AI packages' fragments and owner quests from scenes.txt's `PF` lines (scene_export.py): how many packages have one.
    pub fn load_package_fragments(&mut self, text: &str) -> usize {
        for l in text.lines() {
            if let Some(rest) = l.strip_prefix("FP ") {
                // (mq-run round 161) a scene's or package's VMAD script property (scene_export.py `FP`): its SF_ / PF_ fragment
                // script's own property, as a placed reference's world.txt `P` (property_value reads it first)
                let mut t = Tok::new(rest);
                let form = t.hex();
                let (script, prop) = (t.word(), t.word());
                if let Some(v) = parse_value(&mut t).filter(|_| form != 0 && !prop.is_empty()) {
                    self.world.props.entry(form).or_default().entry(lower(&script)).or_default().insert(lower(&prop), v);
                    self.world.fragment_props += 1;
                }
                continue;
            }
            let w: Vec<&str> = l.split_whitespace().collect();
            if w.len() < 5 || w[0] != "PF" {
                continue;
            }
            let Ok(pkg) = u32::from_str_radix(w[1], 16) else { continue };
            let when = match w[2] {
                "begin" => PackageWhen::Begin,
                "end" => PackageWhen::End,
                "change" => PackageWhen::Change,
                _ => continue,
            };
            let e = self.world.package_fragments.entry(pkg).or_insert_with(|| (w[3].to_string(), [None, None, None]));
            e.0 = w[3].to_string();
            e.1[when.index()] = Some(w[4].to_string());
            if let Some(q) = w.iter().find_map(|x| x.strip_prefix("quest=")).and_then(|q| u32::from_str_radix(q, 16).ok()) {
                self.world.package_quests.insert(pkg, q);
            }
        }
        self.world.package_fragments.len()
    }

    /// The quest that owns package `pkg`: its record's owner quest (PACK QNAM), else the running-or-not quest whose alias carries it
    /// in its package stack (bindings `AK`); 0 when neither says.
    pub fn package_quest(&self, pkg: u32) -> u32 {
        if let Some(&q) = self.world.package_quests.get(&pkg) {
            return q;
        }
        self.bindings.iter().find(|(_, b)| b.alias_packages.values().any(|v| v.contains(&pkg))).map_or(0, |(&q, _)| q)
    }

    /// An AI package's fragment for `when` (the engine's package Begin / End / Change, PF_ scripts' `Fragment_N(Actor akActor)`):
    /// runs in the VM on the package with the actor as its argument. Whether there was one to run.
    pub fn run_package_fragment(&mut self, vm: &mut Vm, pkg: u32, when: PackageWhen, actor: u32) -> bool {
        let Some((script, fns)) = self.world.package_fragments.get(&pkg).cloned() else { return false };
        let Some(function) = fns[when.index()].clone() else { return false };
        let line = format!("package {pkg:08X} {} {actor:08X}", when.name());
        self.event_line(line);
        let cls = self.class_of(actor);
        let who = if actor == 0 { Value::none() } else { Value::obj(Handle::form(actor), if cls.is_empty() { "Actor" } else { &cls }) };
        vm.call(self, Handle::form(pkg), &script, &function, vec![who])
    }

    /// A script's own SetStage: a held stage (`held_stages`) is not set, it is asked for; any other is `set_stage`.
    pub fn script_set_stage(&mut self, vm: &mut Vm, quest: u32, stage: i32) -> bool {
        if self.held_stages.contains(&(quest, stage)) {
            if !self.quests.get(&quest).is_some_and(|q| q.done.contains(&stage)) {
                let line = format!("held {} {stage}", self.name(quest));
                self.event_line(line);
                self.held_asked.push((quest, stage));
            }
            return false;
        }
        self.set_stage(vm, quest, stage)
    }

    /// (mq-run round 198) A restore's rebuild of the runtime state the done stages' fragments made (`Story::restore`, which sets the
    /// ledger's stages without running them). Each fragment of `history`'s stages (in order: later stages win) that (read statically)
    /// does a `PlaceAtMe`, a `ForceRefTo`/`Clear` of an alias, an assignment to a script variable, or calls a function of its quest's
    /// own scripts, runs in the VM against a copy of the model, with no nested stage running its fragments. Kept from that run: the
    /// alias fills it changed on quests running before it (and the runtime references those fills hold, made as the live PlaceAtMe
    /// makes them), and the script variables it set (the VM's own, e.g. MQ301 120's Fragment_12 (instruction 39, after the soldiers'
    /// PlaceAtMe/ForceRefTo) -> MQ301Script.StartDragonAttackScene -> AdvanceDragonAttackScene(1): DragonAttackStage 1 and
    /// MQ301DragonAttackScene.Start()). Everything else it did to the model (stages, enables, moves, commands) is discarded: the games'
    /// saves have those, and the restore's own targeted rules rebuild what the server needs. (mq-run round 298) What it did that the
    /// kept variables stand for is returned with the lines, for the caller to keep (`Story::restore`): the scenes its calls started or
    /// stopped (`Scene.Start`/`ForceStart`/`Stop` commands, nested calls included: 120's start is two calls deep) and the update
    /// registrations it made (RegisterForUpdate...: 120's `RegisterForUpdate(5)`, whose OnUpdate lands the trap at DragonAttackStage 4).
    /// Round 296 found the variable kept without its scene: DragonAttackStage 1 made CallOdahviingToDragonsreach skip the start, and the
    /// server's trap scene never began. A fragment left waiting (a latent native) is dropped where it stopped.
    pub fn restore_fragment_state(&mut self, vm: &mut Vm, history: &[(u32, i32)]) -> FragmentReread {
        let mut r = FragmentReread::default();
        r.lines = self.restore_fragment_state_inner(vm, history, &mut r.scenes, &mut r.timers, (&mut r.combats, &mut r.pairs), &mut r.restraints);
        self.renumber_kept(vm, &mut r);
        r
    }

    /// (r613, `reread_relations`) After a restore's re-read: keep what it set of the actors' standing toward others (`after`, the
    /// model as the re-read left it): every faction reaction it set, and of each actor whose factions, relationship ranks or
    /// Aggression it changed, those. The rest of `after` is not kept (the caller's rules). Log lines, one per kind with its count.
    fn keep_relations(&mut self, after: &Model) -> Vec<String> {
        let mut out = Vec::new();
        let mut reactions = 0;
        for (k, &v) in &after.faction_reactions {
            if self.faction_reactions.get(k) != Some(&v) {
                self.faction_reactions.insert(*k, v);
                reactions += 1;
            }
        }
        let mut actors = Vec::new();
        for (&r, a) in &after.refs {
            let b = self.refs.get(&r);
            let factions = b.map_or(!a.factions.is_empty(), |b| b.factions != a.factions);
            let rels = b.map_or(!a.relationships.is_empty(), |b| b.relationships != a.relationships);
            let agg = a.av.get("aggression").copied();
            let aggression = agg.is_some() && b.and_then(|b| b.av.get("aggression").copied()) != agg;
            if !(factions || rels || aggression) {
                continue;
            }
            let disabled = self.world.initially_disabled.contains(&r);
            let s = self.refs.entry(r).or_insert_with(|| RefState { enabled: !disabled, ..Default::default() });
            if factions {
                s.factions = a.factions.clone();
            }
            if rels {
                s.relationships = a.relationships.clone();
            }
            if let (true, Some(v)) = (aggression, agg) {
                s.av.insert("aggression".into(), v);
            }
            actors.push(hex(r));
        }
        if reactions > 0 {
            out.push(format!("restore: {reactions} faction reactions the done stages' fragments set are kept"));
        }
        if !actors.is_empty() {
            out.push(format!("restore: the factions, relationships or Aggression the done stages' fragments set are kept for {}", actors.join(" ")));
        }
        if reactions > 0 || !actors.is_empty() {
            self.touch_live();
        }
        out
    }

    /// (r649) The actors' standing toward others (`keep_relations`' inputs): the faction reactions and each reference's factions,
    /// relationship ranks and Aggression.
    fn standing_snapshot(&self) -> (BTreeMap<(u32, u32), i32>, BTreeMap<u32, (BTreeMap<u32, i32>, BTreeMap<u32, i32>, Option<f32>)>) {
        let refs = self.refs.iter().map(|(&r, a)| (r, (a.factions.clone(), a.relationships.clone(), a.av.get("aggression").copied()))).collect();
        (self.faction_reactions.clone(), refs)
    }

    /// (r649) Puts back the standing of `standing_snapshot`; true when anything had changed since.
    fn standing_restore(&mut self, snap: (BTreeMap<(u32, u32), i32>, BTreeMap<u32, (BTreeMap<u32, i32>, BTreeMap<u32, i32>, Option<f32>)>)) -> bool {
        let (reactions, refs) = snap;
        let mut changed = self.faction_reactions != reactions;
        self.faction_reactions = reactions;
        for (r, a) in self.refs.iter_mut() {
            let (f, rel, agg) = refs.get(r).cloned().unwrap_or_default();
            if a.factions != f || a.relationships != rel || a.av.get("aggression").copied() != agg {
                changed = true;
                a.factions = f;
                a.relationships = rel;
                match agg {
                    Some(v) => {
                        a.av.insert("aggression".into(), v);
                    }
                    None => {
                        a.av.remove("aggression");
                    }
                }
            }
        }
        changed
    }

    fn restore_fragment_state_inner(&mut self, vm: &mut Vm, history: &[(u32, i32)], scenes: &mut Vec<(u32, u32, i32, bool)>, timers: &mut Vec<Timer>, (combats, pairs): (&mut Vec<(u32, u32, i32)>, &mut Vec<(u32, u32, u32, i32)>), restraints: &mut Vec<(u32, bool)>) -> Vec<String> {
        use super::pex::Op;
        let combat = self.reread_combats;
        let relations = self.reread_relations;
        let mut out = Vec::new();
        let mut runs: Vec<(u32, i32, String, String)> = Vec::new();
        // (r625) where a fragment that is not re-read calls SetRestrained: before the run of this index (`restraints`' (0, false))
        let mut voids: Vec<usize> = Vec::new();
        // (r1025, SK_CREATED_AT_START) the running quests' created actors: they exist from their quests' starts
        let cast = if self.created_at_start { self.created_alias_actors() } else { BTreeSet::new() };
        let cast_quests: BTreeSet<u32> = cast.iter().filter_map(|&r| self.created_actor(r)).map(|c| c.0).collect();
        for &(quest, stage) in history {
            let Some(b) = self.bindings.get(&quest) else { continue };
            let own: Vec<String> = b.props.keys().cloned().collect();
            let frags: Vec<(String, String)> = b.fragments.iter().filter(|f| f.stage == stage).map(|f| (f.script.clone(), f.function.clone())).collect();
            for (script, function) in frags {
                let Some(s) = vm.get_script(&script) else { continue };
                let Some(f) = s.states.get("").and_then(|fns| fns.get(&lower(&function))).cloned() else { continue };
                let mut why = None;
                let mut rel = None;
                for ins in &f.code {
                    let a0 = ins.args.first().map(|a| lower(a.s())).unwrap_or_default();
                    if relations && rel.is_none() && matches!(ins.op, Op::CallMethod) && RELATION_CALLS.contains(&a0.as_str()) {
                        rel = Some(a0.clone());
                    }
                    match ins.op {
                        Op::CallMethod if matches!(a0.as_str(), "placeatme" | "forcerefto" | "clear") => why = Some(a0.clone()),
                        Op::CallMethod if combat && a0 == "startcombat" => why = Some(a0.clone()),
                        Op::CallMethod => {
                            let theirs = own.iter().filter(|o| **o != lower(&script)).any(|o| {
                                vm.get_script(o).is_some_and(|s| s.states.get("").and_then(|fns| fns.get(&a0)).is_some_and(|g| !g.is_native))
                            });
                            if theirs {
                                why = Some(format!("calls {a0}"));
                            }
                        }
                        Op::Assign if a0.starts_with("::") && a0.ends_with("_var") => why = Some(format!("sets {a0}")),
                        Op::PropSet => why = Some(format!("sets property {a0}")),
                        _ => {}
                    }
                    if why.is_some() {
                        break;
                    }
                }
                if let Some(w) = why {
                    runs.push((quest, stage, script, format!("{function}\u{1}{w}")));
                } else if let Some(w) = rel {
                    // (r613) re-read for the actors' standing alone (`reread_relations`): nothing else of it is kept
                    runs.push((quest, stage, script, format!("{function}\u{1}{REL_ONLY}{w}")));
                } else {
                    let call = |names: &[&str]| f.code.iter().filter(|ins| matches!(ins.op, Op::CallMethod)).find_map(|ins| ins.args.first().map(|a| lower(a.s())).filter(|a| names.contains(&a.as_str())));
                    if call(&["setrestrained"]).is_some() {
                        voids.push(runs.len());
                    }
                    if let Some(w) = call(&CAST_CALLS).filter(|_| cast_quests.contains(&quest)) {
                        // (r1025) re-read for its created actors alone: nothing else of it is kept
                        runs.push((quest, stage, script, format!("{function}\u{1}{CAST_ONLY}{w}")));
                    }
                }
            }
        }
        if runs.is_empty() {
            return out;
        }
        let before = self.clone();
        let run = self.run_fragments;
        self.run_fragments = false;
        for (i, (quest, stage, script, fw)) in runs.iter().enumerate() {
            if voids.contains(&i) {
                restraints.push((0, false));
            }
            let (function, why) = fw.split_once('\u{1}').unwrap_or((fw, ""));
            let cast_only = why.starts_with(CAST_ONLY);
            let rel_only = why.starts_with(REL_ONLY) || cast_only;
            let why = why.trim_start_matches(REL_ONLY).trim_start_matches(CAST_ONLY);
            let threads = vm.thread_count();
            let cmds = self.commands.len();
            let timers_before = rel_only.then(|| self.timers.clone());
            // (r471) its fights count only when the live stage would run this fragment (its stage entry's conditions: MQ101 270's
            // Fragment_113 is FactionPath 2's barracks soldiers, Fragment_112 path 1's prisoners)
            let entry_passes = (combat || relations || !cast.is_empty()) && {
                for (name, v) in vm.quest_vars(*quest) {
                    self.quest_vars.insert((*quest, name), v);
                }
                let entry = self.fragment_entry.get(&(*quest, lower(function))).copied();
                self.stage_entries_passing(*quest, *stage).is_none_or(|p| entry.is_none_or(|e| p.contains(&e)))
            };
            // (r649) a fragment whose stage entry fails on the live state never ran in the game: what it sets of the actors'
            // standing is not kept (`keep_relations`). MQ101 270's Fragment_113 (FactionPath 2, Ralof's path) is
            // MQ101ImperialFaction.SetEnemy(PlayerFaction): kept on Hadvar's path it made the Imperials (aliases 70, 153, 154) the
            // party's enemies, and the server started their fight (created_foe_detect, builds 417-420).
            let standing_before = (relations && (!entry_passes || cast_only)).then(|| self.standing_snapshot());
            // (r1025) and one that never ran moved and killed nobody
            let cast_before = (!cast.is_empty() && !entry_passes).then(|| self.cast_state(&cast));
            vm.call(self, Handle::form(*quest), script, function, Vec::new());
            let left = vm.drop_threads_after(threads);
            if let Some(snap) = standing_before {
                if self.standing_restore(snap) && !entry_passes {
                    out.push(format!("restore: {} {stage}'s {function}: its stage entry fails now: what it set of the actors' standing is not kept", self.name(*quest)));
                }
            }
            if let Some(state) = cast_before {
                self.set_cast_state(&state);
            }
            // (r625) its restraints (Papyrus SetRestrained(bool abRestrained = true)), whatever else of it is kept
            for c in &self.commands[cmds.min(self.commands.len())..] {
                if !cast_only && c.native.eq_ignore_ascii_case("Actor.SetRestrained") && c.target != 0 {
                    restraints.push((c.target, c.args.first().is_none_or(|a| a.t == super::vm::T::None || a.truthy())));
                }
            }
            if let Some(t) = timers_before {
                // (r613) a fragment re-read for the actors' standing alone: its registrations, scenes and fights are not this re-read's
                self.timers = t;
                let what = if cast_only { "its created actors' places and deaths only" } else { "the actors' standing only" };
                out.push(format!("restore: {} {stage}'s {function} re-read ({why}: {what})", self.name(*quest)));
                continue;
            }
            for c in &self.commands[cmds.min(self.commands.len())..] {
                if c.native.eq_ignore_ascii_case("Actor.StartCombat") {
                    if entry_passes && c.args.first().is_some_and(|a| a.h.form == PLAYER_REF) && c.target != 0 {
                        combats.push((c.target, *quest, *stage));
                    } else if let (true, Some(on)) = (entry_passes && c.target != 0, c.args.first().map(|a| a.h.form).filter(|&f| f != 0)) {
                        pairs.push((c.target, on, *quest, *stage)); // (r1021)
                    }
                    continue;
                }
                let start = match c.native.to_ascii_lowercase().as_str() {
                    "scene.start" | "scene.forcestart" => true,
                    "scene.stop" => false,
                    _ => continue,
                };
                if c.target != 0 {
                    scenes.push((c.target, *quest, *stage, start));
                }
            }
            out.push(format!(
                "restore: {} {stage}'s {function} re-read ({why}){}",
                self.name(*quest),
                if left > 0 { " -- it waited (a latent call): the rest of it is not rebuilt" } else { "" }
            ));
        }
        if voids.contains(&runs.len()) {
            restraints.push((0, false));
        }
        self.run_fragments = run;
        let after = std::mem::replace(self, before);
        if relations {
            out.extend(self.keep_relations(&after));
        }
        // (r1025) where the fragments left the quests' created actors, and which they killed
        let left = after.cast_state(&cast);
        let changed = self.set_cast_state(&left);
        if !changed.is_empty() {
            self.touch_live();
            out.push(format!("restore: the done stages' fragments moved or killed the created {} (SK_CREATED_AT_START)", changed.iter().map(|&r| hex(r)).collect::<Vec<_>>().join(" ")));
        }
        for t in &after.timers {
            if !self.timers.iter().any(|x| x.h == t.h && x.event == t.event) {
                timers.retain(|x: &Timer| !(x.h == t.h && x.event == t.event));
                timers.push(t.clone());
            }
        }
        let mut made = BTreeSet::new();
        for (qf, q) in &after.quests {
            let Some(was) = self.quests.get_mut(qf).filter(|w| w.running) else { continue };
            let aliases: BTreeSet<i32> = q.fills.keys().chain(was.fills.keys()).copied().collect();
            for a in aliases {
                let (old, new) = (was.fills.get(&a).copied(), q.fills.get(&a).copied());
                if old == new {
                    continue;
                }
                match new {
                    Some(r) => {
                        was.fills.insert(a, r);
                        if after.created.contains_key(&r) && !self.created.contains_key(&r) {
                            made.insert(r);
                        }
                    }
                    None => {
                        was.fills.remove(&a);
                    }
                }
                out.push(format!("restore: {} alias {a}: {} -> {}", hex(*qf), old.map_or("none".into(), hex), new.map_or("none".into(), hex)));
            }
        }
        for r in made {
            if let Some(c) = after.created.get(&r).copied() {
                self.created.insert(r, c);
                self.refs.insert(r, after.refs.get(&r).cloned().unwrap_or_default());
                self.touch_live();
                out.push(format!("restore: runtime ref {} (base {}) made at {} as the fragment's PlaceAtMe", hex(r), hex(c.base), hex(c.at)));
            }
        }
        self.next_ref = self.next_ref.max(after.next_ref);
        out
    }

    /// Records the stage and runs its fragments (the authoritative transition, validated by the caller
    /// against the catalogue).
    pub fn set_stage(&mut self, vm: &mut Vm, quest: u32, stage: i32) -> bool {
        let _w = sk_sim::worklog::span("stage set", || format!("{quest:08X} {stage}")); // (bench tick-cost: a measure)
        if !self.quests.entry(quest).or_default().running && !self.start_except(vm, quest, Some(stage)) {
            return false; // (a Run Once quest that stopped: it does not start, so no stage is set)
        }
        let qs = self.quests.entry(quest).or_default();
        // The engine's TESQuest::SetStage (SkyrimVR.exe 0x1403803D0, SE 24482; Papyrus SetStage / SetCurrentStageID reach it through
        // the latent queue 0x14094D180): the stage found, the current stage becomes the higher of the two (`if (cur < stage) cur =
        // stage`, before the done test), then the stage runs unless done (0x140391C90: its done bit). So a lower stage runs its
        // fragment and GetStage stays where it was: the current stage never goes down (docs/re/AI.md 21).
        qs.stage = qs.stage.max(stage);
        if qs.done.contains(&stage) {
            return false; // the engine doesn't re-run a stage that's already done
        }
        qs.done.insert(stage);
        // (who set it: the script function whose SetStage this is; none when the server ran the stage itself)
        // (not in --cpp-compat: the frozen C++ reference's trace has no setter, and the differential hashes the event text)
        let line = match vm.native_caller().filter(|_| !self.cpp_compat) {
            Some(by) => format!("stage {} {stage} by {by}", self.name(quest)),
            None => format!("stage {} {stage}", self.name(quest)),
        };
        self.event_line(line);
        if self.run_fragments {
            if let Some(frags) = self.bindings.get(&quest).map(|b| b.fragments.clone()) {
                for (name, v) in vm.quest_vars(quest) {
                    self.quest_vars.insert((quest, name), v); // conditions read the scripts' variables as they are now
                }
                let passing = self.stage_entries_passing(quest, stage);
                for f in frags {
                    let entry = self.fragment_entry.get(&(quest, lower(&f.function))).copied();
                    let runs = match &passing {
                        None => true,
                        Some(p) => entry.is_none_or(|e| p.contains(&e)),
                    };
                    if f.stage == stage && runs {
                        vm.call(self, Handle::form(quest), &f.script, &f.function, Vec::new());
                    }
                }
            }
        }
        true
    }

    /// Advances script timers (RegisterForUpdate...) to `now`.
    pub fn tick(&mut self, vm: &mut Vm, now: f64) {
        let mut k = 0;
        let days = self.game_days();
        while k < self.timers.len() {
            let reading = if self.timers[k].game { days } else { now };
            if self.timers[k].due > reading {
                k += 1;
                continue;
            }
            let t = self.timers[k].clone();
            if t.interval > 0.0 {
                self.timers[k].due = reading + t.interval;
                k += 1;
            } else {
                self.timers.remove(k);
            }
            // (an event to the object: every script on it, the registering one or not; natives.rs `timer`)
            vm.send_event(self, t.h, &t.event, Vec::new());
        }
    }

    pub fn has_timers(&self) -> bool {
        !self.timers.is_empty()
    }
}

/// The Papyrus class for a record type.
pub(crate) fn class_of_type(t: &str) -> &'static str {
    match t {
        "ACHR" => "Actor",
        "REFR" => "ObjectReference",
        "NPC_" => "ActorBase",
        "QUST" => "Quest",
        "CELL" => "Cell",
        "LCTN" => "Location",
        "KYWD" => "Keyword",
        "FLST" => "FormList",
        "GLOB" => "GlobalVariable",
        "FACT" => "Faction",
        "SCEN" => "Scene",
        "MESG" => "Message",
        "SPEL" => "Spell",
        "MGEF" => "MagicEffect",
        "WEAP" => "Weapon",
        "ARMO" => "Armor",
        "MISC" => "MiscObject",
        "BOOK" => "Book",
        "KEYM" => "Key",
        "ALCH" => "Potion",
        "INGR" => "Ingredient",
        "LVLI" => "LeveledItem",
        "LVLN" => "LeveledActor",
        "SOUN" => "Sound",
        "WRLD" => "WorldSpace",
        "RACE" => "Race",
        "ACTI" => "Activator",
        "CONT" => "Container",
        "DOOR" => "Door",
        "FURN" => "Furniture",
        "IMAD" => "ImageSpaceModifier",
        "IDLE" => "Idle",
        "PACK" => "Package",
        "OTFT" => "Outfit",
        "TOPI" | "INFO" => "TopicInfo",
        "DIAL" => "Topic",
        "MUSC" => "MusicType",
        "SHOU" => "Shout",
        "WOOP" => "WordOfPower",
        "AMMO" => "Ammo",
        "SCRL" => "Scroll",
        "SLGM" => "SoulGem",
        "LIGH" => "Light",
        "STAT" => "Static",
        "WTHR" => "Weather",
        "EFSH" => "EffectShader",
        "RFCT" => "VisualEffect",
        "ENCH" => "Enchantment",
        "PERK" => "Perk",
        "CLAS" => "Class",
        "ASTP" => "AssociationType",
        "EXPL" => "Explosion",
        "HAZD" => "Hazard",
        "PROJ" => "Projectile",
        "TACT" => "TalkingActivator",
        "FLOR" => "Flora",
        "TREE" => "TreeObject",
        "SNDR" => "SoundDescriptor",
        "ENCZ" => "EncounterZone",
        _ => "",
    }
}

impl World for Model {
    fn scripts_on(&mut self, h: Handle) -> Vec<String> {
        let Some(b) = self.bindings.get(&h.form) else {
            // A placed reference runs its base object's scripts plus its own (most specific last).
            let mut out = Vec::new();
            if let Some(r) = self.world.refs.get(&h.form) {
                if let Some(s) = self.world.scripts.get(&self.script_base(r.base)) {
                    out = s.clone();
                }
            } else if let Some(c) = self.created.get(&h.form).filter(|_| self.summoned.contains(&h.form)) {
                if let Some(s) = self.world.scripts.get(&self.script_base(c.base)) {
                    out = s.clone();
                }
            }
            if let Some(s) = self.world.scripts.get(&h.form) {
                for name in s {
                    if !out.iter().any(|o| lower(o) == lower(name)) {
                        out.push(name.clone());
                    }
                }
            }
            return out;
        };
        if h.alias < 0 {
            return b.scripts.clone();
        }
        b.alias_scripts.get(&h.alias).cloned().unwrap_or_default()
    }

    fn property_value(&mut self, h: Handle, script: &str, prop: &str) -> Option<Value> {
        let (script, prop) = (lower(script), lower(prop));
        if !self.bindings.contains_key(&h.form) {
            // The reference's own value wins over its base object's (the plugin's override rule).
            let lookup = |m: &Model, form: u32| m.world.props.get(&form).and_then(|f| f.get(&script)).and_then(|s| s.get(&prop)).cloned();
            if let Some(v) = lookup(self, h.form) {
                return Some(v);
            }
            // (mq-run round 161) the export now carries the SCEN and PACK records' VMAD properties (scenes.txt `FP`): a fragment
            // script the export has properties for is the record's own word (a property it lacks is None, as in the game); the
            // stand-ins below only fill in for a fragment script the export says nothing of (an older scenes.txt), logged once.
            let exported = self.world.props.get(&h.form).is_some_and(|f| f.contains_key(&script));
            // (mq-run round 142) a package fragment's property naming its owner quest: the PACK record's VMAD properties are not in the
            // export, so PF_MQ106AlduinEscape_0003581D's `MQ106` (its SetStage(120)) read None and set nothing. A PF script's property
            // whose name is its package's owner quest's editor id (scenes.txt `PF ... quest=`) is that quest (the CK's auto-fill by name).
            if let Some((pf, _)) = self.world.package_fragments.get(&h.form).filter(|_| !exported) {
                if lower(pf) == script {
                    let q = self.package_quest(h.form);
                    if q != 0 && lower(&self.name(q)) == prop {
                        self.stand_in_used(h.form, &script, &prop, q);
                        return Some(Value::obj(Handle::form(q), "Quest"));
                    }
                }
            }
            // (mq-run round 159) a scene fragment's property: the SCEN record's VMAD properties are not in the export either (bindings.txt
            // has no SF_ script's), so SF_MQ105SprintTrialScene_0002F7B7's SprintTrialGate read None: its phase 4 end (Fragment_3:
            // SprintTrialGate.SetOpen(false)) shut nothing, phase 5 (GetOpenState == 3) held for good and its Fragment_18 never disabled
            // the success box. Stand-in (the CK's fill by name): an SF_ script's property is the same-named property of its scene's
            // quest's own scripts (world.txt SQ), when they agree. SK_SCENE_FRAG_PROPS=0: off.
            if script.starts_with("sf_") && !exported && scene_frag_props_on() {
                if let Some(b) = self.world.scene_quests.get(&h.form).and_then(|q| self.bindings.get(q)) {
                    let found: Vec<&Value> = b.props.values().filter_map(|p| p.get(&prop)).collect();
                    if let Some(&v) = found.first().filter(|v| found.iter().all(|w| w.h.form == v.h.form)) {
                        let v = v.clone();
                        self.stand_in_used(h.form, &script, &prop, v.h.form);
                        return Some(v);
                    }
                }
            }
            let base = match self.world.refs.get(&h.form) {
                Some(r) => r.base,
                None => self.created.get(&h.form).filter(|_| self.summoned.contains(&h.form))?.base,
            };
            let base = self.script_base(base);
            return lookup(self, base);
        }
        let b = self.bindings.get_mut(&h.form).unwrap();
        let props = if h.alias < 0 { &b.props } else { b.alias_props.entry(h.alias).or_default() };
        props.get(&script).and_then(|s| s.get(&prop)).cloned()
    }

    fn is_a(&mut self, vm: &mut Vm, h: Handle, ty: &str) -> bool {
        if h.alias >= 0 {
            // an alias handle: ReferenceAlias / LocationAlias / Alias
            return lower(ty).contains("alias");
        }
        let cls = self.class_of(h.form);
        if cls.is_empty() || !self.bound {
            return true; // unknown (runtime-created or placeholder): don't break scripts on missing data
        }
        vm.extends(&cls, ty)
    }

    /// The game initialises every quest's scripts (OnInit) before anything can reach them; a script
    /// that touches another quest's script first gets it initialised.
    /// (mq-run round 366) A two-state activator's `::isOpen_var` is the server's `act2` fact once one is held (`quest_vars`: a ledgered
    /// fact, a script's Activate; story.rs `set_two_state`): the reference's own script reads it in OnLoad / OnReset (SetDefaultState:
    /// isOpen plays startOpenAnim, else closeAnim), and the games are sent that animation. batch-1205-1321 23c61a1d, nav-trap-hall-bridge:
    /// the fixture's `act2 0006EF5C 0` at 16.5 s, then the cell's load ran the bridge's OnLoad with its placed isOpen 1 and every game
    /// was sent PlayAnimationAndWait 'startRaised' at 19.4 s, behind the fact: drawn back in two games, run out in the third.
    /// SK_ACT2_SCRIPT_VAR=0: off (the plugin's value, as before).
    fn ledger_vars(&mut self, h: Handle) -> Vec<(String, Value)> {
        if h.alias >= 0 || self.quest_vars.is_empty() || !self.act2_script_var {
            return Vec::new();
        }
        let key = (h.form, "::isopen_var".to_string());
        match self.quest_vars.get(&key) {
            Some(&v) if self.two_state_start(h.form).is_some() => vec![(key.1, Value::boolean(v != 0.0))],
            _ => Vec::new(),
        }
    }

    fn instance_created(&mut self, vm: &mut Vm, h: Handle, _script: &str) {
        if h.alias < 0 && !self.bindings.contains_key(&h.form) && self.world.refs.contains_key(&h.form) {
            // A placed reference's scripts had OnInit in every game when the object was initialised (game start, or first load),
            // before any event reached them: the server's first instance of them runs it too, so their state and variables are the
            // games' (DragonActorScript's OnInit sets deathFXrange to 1000 and goes to state "alive", where its onDeath is; without
            // it Mirmulnir's death on the server ran nothing of it: mq-run round 20, MQ104 85 and 90). What OnInit asked of the
            // engine is not sent again (the games did it then): its commands and timeline lines are dropped.
            if self.refs_initialized.insert(h.form) {
                let (nc, ne) = (self.commands.len(), self.events.len());
                vm.send_event(self, Handle::form(h.form), "OnInit", Vec::new());
                self.commands.truncate(nc);
                self.events.truncate(ne);
            }
            return;
        }
        if h.alias >= 0 || !self.bound || !self.bindings.contains_key(&h.form) {
            return;
        }
        let qs = self.quests.entry(h.form).or_default();
        if qs.initialized {
            return;
        }
        qs.initialized = true;
        vm.send_event(self, Handle::form(h.form), "OnInit", Vec::new());
    }

    fn native(&mut self, vm: &mut Vm, key: &str, call: &mut NativeCall) -> Option<NativeResult> {
        if key == "objectreference.getlength" && super::natives::length_of(self.base_of(call.self_.h.form)).is_none() {
            return None; // (r1082) unbound for it, as before
        }
        let f = self.natives.get(key)?.clone();
        // (r494) the commands this native records are its thread's (a native that runs scripts restores the outer root after)
        let root = vm.native_root().map(|(script, form)| Root { script, form }).unwrap_or_default();
        let outer = std::mem::replace(&mut self.native_root, root);
        if self.script_setopen && matches!(key, "objectreference.playanimationandwait" | "objectreference.playanimation") {
            self.script_sets_two_state(vm, call.self_.h);
        }
        let r = f(self, vm, call);
        self.native_root = outer;
        Some(r)
    }
}

/// The live server's world as the decompiled condition engine sees it (sk-sim `CondEnv`): the dialogue rules
/// (sk-sim ai/dialogue.rs) run their INFO, topic and quest conditions against the server's model. What the model does
/// not track answers as an engine default (not dead, not in combat, no inventory), and the answer is counted in
/// `conditions_unknown` where the model's own evaluator would count it.
pub struct ModelEnv<'a> {
    m: Hold<'a>,
    /// where the players' characters and the talking NPCs are now (the server's last reports), by reference
    pub positions: BTreeMap<u32, [f32; 3]>,
    /// references in a conversation with a player now
    pub talking: BTreeSet<u32>,
    /// the player's level (the player base's +0x40): the PC-level-mult NPCs' level and the bribe read it
    pub player_level: u16,
    /// NPC reference -> its detection level of the player talking to it (the server's detection, for the NPCs it can
    /// compute it for); an NPC not here: not known
    pub detection_of_player: BTreeMap<u32, i32>,
    /// each game's player's reported state (by connection), and which game's request is being decided (`asker`): the
    /// player the conditions read is that game's
    pub player_facts: BTreeMap<u16, PlayerFacts>,
    pub asker: std::cell::Cell<u16>,
    /// NPC reference -> (health now, its maximum) where the server's combat holds its pool (GetActorValuePercent of Health)
    pub health: BTreeMap<u32, (f32, f32)>,
    /// (package, input id) -> the input's value (run-on 6, flag 0x08, GetNumericPackageData): the server's forced greets
    /// (forcegreet.rs) fill it for the package they evaluate; empty otherwise (none known)
    pub package_inputs: BTreeMap<(u32, u8), sk_sim::ai::conditions::PackageValue>,
    /// (package, input id) -> a Location input resolved: its centre and radius (GetWithinPackageLocation), in the space of the
    /// references it is asked about (forcegreet.rs only asks for references in that space)
    pub package_locations: BTreeMap<(u32, u8), ([f32; 3], f32)>,
    /// IsPlayerMovingIntoNewSpace for the player being read; None: not known (refused)
    pub moving_into_new_space: Option<bool>,
    /// IsRidingMount for the player being read; None: not known (refused)
    pub riding_mount: Option<bool>,
    /// (r851) what was read that this model does not know (`Model::story_condition` then has no answer, never a made-up one)
    pub unknown: std::cell::RefCell<BTreeSet<&'static str>>,
    /// (mq-run round 171) GetDeadCount's answers by base, while the model is unchanged: the count walked every reference's state
    /// for each condition that asks (a hello pass asks it of many lines: ~18% of mq206_vision's work). This environment holds the
    /// model's only `&mut` and every write through it goes by `model_mut`, which forgets them, so a kept answer is the walk's.
    dead_counts: std::cell::RefCell<Option<BTreeMap<u32, i32>>>,
}

/// The model behind a `ModelEnv`: to change (the story's scenes and dialogue: an alias asked about is filled, as in the engine), or
/// (r851) to read only (`Model::story_condition`: an alias not filled is not known).
enum Hold<'a> {
    Own(std::cell::RefCell<&'a mut Model>),
    Read(&'a Model),
}
enum Held<'b, 'a> {
    Own(std::cell::Ref<'b, &'a mut Model>),
    Read(&'a Model),
}
impl std::ops::Deref for Held<'_, '_> {
    type Target = Model;
    fn deref(&self) -> &Model {
        match self {
            Held::Own(m) => m,
            Held::Read(m) => m,
        }
    }
}
impl<'a> Hold<'a> {
    fn borrow(&self) -> Held<'_, 'a> {
        match self {
            Hold::Own(m) => Held::Own(m.borrow()),
            Hold::Read(m) => Held::Read(m),
        }
    }
    fn borrow_mut(&self) -> std::cell::RefMut<'_, &'a mut Model> {
        match self {
            Hold::Own(m) => m.borrow_mut(),
            Hold::Read(_) => unreachable!("a model held to read is not changed"),
        }
    }
}

impl<'a> ModelEnv<'a> {
    pub fn new(m: &'a mut Model) -> ModelEnv<'a> {
        ModelEnv::over(Hold::Own(std::cell::RefCell::new(m)))
    }
    /// (r851) over a model that is only read
    fn reading(m: &'a Model) -> ModelEnv<'a> {
        ModelEnv::over(Hold::Read(m))
    }
    fn over(m: Hold<'a>) -> ModelEnv<'a> {
        ModelEnv { m, positions: BTreeMap::new(), talking: BTreeSet::new(), player_level: 1, detection_of_player: BTreeMap::new(), player_facts: BTreeMap::new(), asker: std::cell::Cell::new(0), health: BTreeMap::new(), package_inputs: BTreeMap::new(), package_locations: BTreeMap::new(), moving_into_new_space: None, riding_mount: None, unknown: Default::default(), dead_counts: Default::default() }
    }
    /// The model, to change: what was kept from reading it (`dead_counts`) is forgotten. Every write through this environment goes here.
    fn model_mut(&self) -> std::cell::RefMut<'_, &'a mut Model> {
        *self.dead_counts.borrow_mut() = None;
        self.m.borrow_mut()
    }
    /// Runs `f` on the model behind this environment (between condition reads, never inside one): how a line's fragment is
    /// run at the moment its event happens, while the dialogue rules still hold this environment.
    pub fn with_model<R>(&self, f: impl FnOnce(&mut Model) -> R) -> R {
        f(&mut *self.model_mut())
    }

    /// (r851) what is read here is not known to the model
    fn unknown<T>(&self, what: &'static str, v: T) -> T {
        self.unknown.borrow_mut().insert(what);
        v
    }

    /// The asking game's player's reported state.
    fn facts(&self) -> Option<&PlayerFacts> {
        self.player_facts.get(&self.asker.get())
    }

    fn pos(&self, r: u32) -> Option<[f32; 3]> {
        if let Some(p) = self.positions.get(&r) {
            return Some(*p);
        }
        let m = self.m.borrow();
        m.ref_pos.get(&r).copied().or_else(|| m.world.refs.get(&r).map(|x| x.pos))
    }
}

fn type_byte(t: &str) -> Option<u8> {
    Some(match t {
        "GLOB" => 0x09,
        "FACT" => 0x0B,
        "RACE" => 0x0E,
        "NPC_" => 0x2B,
        "CELL" => 0x3C,
        "REFR" => 0x3D,
        "ACHR" => 0x3E,
        "WRLD" => 0x47,
        "QUST" => 0x4D,
        "FLST" => 0x5B,
        "VTYP" => 0x62,
        "LCTN" => 0x68,
        "WEAP" => 0x29,
        "ARMO" => 0x1A,
        "MISC" => 0x20,
        "ALCH" => 0x2E,
        "BOOK" => 0x1B,
        "INGR" => 0x1E,
        "KEYM" => 0x2D,
        "SCEN" => 0x7E,
        "PACK" => 0x4F,
        "WTHR" => 0x36,
        _ => return None,
    })
}

impl sk_sim::ai::conditions::CondEnv for ModelEnv<'_> {
    fn talks_to_player(&self, r: u32) -> Option<bool> {
        self.m.borrow().talks_to_player(r)
    }
    fn running_package(&self, actor: u32) -> Option<Option<sk_sim::ai::conditions::RunningPackage>> {
        self.m.borrow().running_packages.get(&actor).copied()
    }
    /// GetIsCurrentPackage (161) reads it: the package the server has the actor on (its region's choice: schedule, scene or
    /// alias; else what its game reported) and that package's template. MQ106 25: Delphine's blocking greeting needs her on
    /// the intro scene's MQ106DelphineIntroGreet; with none here it was never true and her greeting was the ordinary hello.
    fn current_package(&self, actor: u32) -> (u32, u32) {
        match self.m.borrow().running_packages.get(&actor) {
            Some(Some(p)) => (p.form, p.template),
            _ => (0, 0),
        }
    }
    fn detection_level(&self, observer: u32, target: u32) -> Option<i32> {
        if target == PLAYER_REF {
            self.detection_of_player.get(&observer).copied()
        } else {
            None
        }
    }
    fn arrested(&self, actor: u32) -> Option<bool> {
        // the player's is its game's report; an NPC's arrest is not modelled (refused)
        if actor == PLAYER_REF {
            self.facts()?.arrested
        } else {
            None
        }
    }
    fn open_state(&self, r: u32) -> Option<u8> {
        // (round 522) the model's one answer (`Model::open_state_known`): a door's or two-state activator's state, else its placed one
        let m = self.m.borrow();
        m.open_state_known(r).ok()
    }
    fn loaded_3d(&self, r: u32) -> Option<bool> {
        // the player's character has its 3D whenever its game runs the story (the server plays it for joined games only)
        if r == PLAYER_REF {
            return Some(true);
        }
        if !npc_3d_on() {
            return None; // (SK_STORY_NPC_3D=0: an NPC's 3D is its owner game's, not known here: refused, as before round 84)
        }
        self.m.borrow().npc_loaded_3d(r)
    }
    fn is_flying(&self, actor: u32) -> Option<bool> {
        self.m.borrow().grounded(actor).then_some(false)
    }
    fn flying_state(&self, actor: u32) -> Option<i32> {
        // (mq-run round 213) the server's own flight (what Actor.GetFlyingState answers), else a dragon grounded on the server: 0
        let m = self.m.borrow();
        if m.flight_on && (m.flying.contains_key(&actor) || m.fight_flights.contains_key(&actor)) {
            return Some(m.flying_state(actor));
        }
        m.grounded(actor).then_some(0)
    }
    fn location_cleared(&self, location: u32) -> Option<bool> {
        // (mq-run round 213) only a known clear (a script's Location.SetCleared, what Location.IsCleared reads)
        self.m.borrow().refs.get(&location).is_some_and(|r| r.cleared).then_some(true)
    }
    fn is_bleeding_out(&self, actor: u32) -> Option<bool> {
        self.m.borrow().bleeding_out(actor).then_some(true)
    }
    fn equipped_item_type(&self, actor: u32, hand: i32) -> Option<i32> {
        // (mq-run round 270) the hands the server holds (the games' equip reports with the hand, main.rs `hands`); an actor not listed
        // holds nothing (0), as Actor.GetEquippedItemType answers (natives.rs)
        let m = self.m.borrow();
        let item = (hand == 0 || hand == 1).then(|| m.hand_items.get(&actor).map(|h| h[hand as usize])).flatten();
        Some(item.map_or(0, |i| crate::natives::equipped_item_type(&i)))
    }
    fn equipped_shout(&self, actor: u32) -> Option<u32> {
        // an NPC's: what a script equipped on the server (0 none); the player's is its game's (not known here: refused)
        let m = self.m.borrow();
        let shouts = m.equipped_shouts.as_ref()?;
        (actor != PLAYER_REF).then(|| shouts.get(&actor).copied().unwrap_or(0))
    }
    fn has_disease(&self, actor: u32) -> Option<bool> {
        if actor == PLAYER_REF {
            self.facts()?.disease
        } else {
            None
        }
    }
    fn weapon_state(&self, actor: u32) -> Option<u8> {
        if actor == PLAYER_REF {
            self.facts()?.weapon_state
        } else {
            None
        }
    }
    fn gold(&self, r: u32) -> Option<i32> {
        // the player's is its game's report; an NPC's real inventory is its game's (the model has only what scripts gave it): refused
        if r == PLAYER_REF {
            self.facts()?.gold
        } else {
            None
        }
    }
    fn player_crime_gold(&self, faction: u32) -> Option<[u32; 3]> {
        Some(self.facts()?.crime_gold.as_ref()?.get(&faction).copied().unwrap_or([0; 3]))
    }
    fn crime_gold(&self, faction: u32) -> i32 {
        // GetCrimeGold (459): the report's total, as before none known: 0
        self.player_crime_gold(faction).map_or(0, |c| c[0] as i32)
    }
    fn bribed(&self, actor: u32) -> Option<bool> {
        // every bribe runs in the server's scripts (Actor.SetBribed): one never made is none; one made has an expiry not decompiled
        if self.m.borrow().persuaded.contains(&actor) {
            None
        } else {
            Some(false)
        }
    }
    fn has_magic_effect(&self, r: u32, effect: u32) -> Option<bool> {
        if r == PLAYER_REF {
            Some(self.facts()?.effects.as_ref()?.contains(&effect))
        } else {
            None
        }
    }
    fn hands(&self, actor: u32) -> Option<(bool, bool)> {
        if actor == PLAYER_REF {
            self.facts()?.hands
        } else {
            None
        }
    }
    fn days_in_jail(&self) -> Option<u32> {
        self.facts()?.days_in_jail
    }
    fn current_location(&self, r: u32) -> Option<u32> {
        if r == PLAYER_REF {
            self.facts()?.location
        } else {
            None
        }
    }
    fn form_has_keyword(&self, form: u32, keyword: u32) -> Option<bool> {
        // the catalogue's KWDA lists (world.txt `K`): a form with none has no keywords
        Some(self.m.borrow().world.keywords.get(&form).is_some_and(|k| k.contains(&keyword)))
    }
    fn map_marker_flags(&self, r: u32) -> Option<u8> {
        // the asking player's game's map (`mk=`), with what the server's own scripts showed (AddToMap: visible, and travel with its
        // argument) before that game reported it
        let reported = self.facts()?.map_markers.as_ref()?.get(&r).copied().unwrap_or(0);
        let m = self.m.borrow();
        let ours = m.refs.get(&r).map_or(0, |st| st.on_map as u8 | if st.on_map && st.fast_travel { 2 } else { 0 });
        Some(reported | ours)
    }
    fn sky(&self) -> Option<sk_sim::ai::conditions::SkyState> {
        self.m.borrow().sky.map(|s| s.0).or_else(|| self.facts()?.sky)
    }
    fn actor_value_and_permanent(&self, actor: u32, av: u32) -> Option<(f32, f32)> {
        // Health (24) of an NPC whose pool the server's combat holds; the rest lives in the games
        if av == 24 && actor != PLAYER_REF {
            self.health.get(&actor).copied()
        } else {
            None
        }
    }
    fn race_flags(&self, race: u32) -> Option<u32> {
        let m = self.m.borrow();
        if m.world.race_flags.is_empty() {
            None
        } else {
            m.world.race_flags.get(&race).copied()
        }
    }
    fn has_perk(&self, actor: u32, perk: u32) -> Option<bool> {
        if actor == PLAYER_REF {
            Some(self.facts()?.perks.as_ref()?.contains(&perk))
        } else {
            None
        }
    }
    fn bribed_or_intimidated(&self, actor: u32) -> Option<bool> {
        // every bribe and intimidation runs in the server's scripts: one never made is none; one made has an expiry (the
        // actor's +0x17C date) that is not decompiled, so it is not known
        if self.m.borrow().persuaded.contains(&actor) {
            None
        } else {
            Some(false)
        }
    }
    fn is_unique(&self, actor: u32) -> Option<bool> {
        let m = self.m.borrow();
        m.world.npcs.get(&m.base_of(actor)).map(|n| n.flags & 0x20 != 0)
    }
    fn worn_has_keyword(&self, r: u32, keyword: u32) -> Option<bool> {
        if r == PLAYER_REF {
            Some(self.facts()?.worn_keywords.as_ref()?.contains(&keyword))
        } else {
            None
        }
    }
    fn spell_has_keyword(&self, r: u32, source: u32, keyword: u32) -> Option<bool> {
        if r == PLAYER_REF {
            Some(self.facts()?.spell_keywords.as_ref()?.get(source as usize)?.contains(&keyword))
        } else {
            None
        }
    }
    fn has_effect_keyword(&self, r: u32, keyword: u32) -> Option<bool> {
        if r == PLAYER_REF {
            Some(self.facts()?.effect_keywords.as_ref()?.contains(&keyword))
        } else {
            None
        }
    }
    fn form_type(&self, f: u32) -> Option<u8> {
        if f == PLAYER_REF {
            return Some(0x3E);
        }
        let m = self.m.borrow();
        if let Some(t) = m.world.types.get(&f) {
            return type_byte(t);
        }
        if m.bindings.contains_key(&f) || m.quests.contains_key(&f) {
            return Some(0x4D);
        }
        if m.globals.contains_key(&f) || m.world.globals.contains_key(&f) {
            return Some(0x09);
        }
        None
    }
    fn base_object(&self, r: u32) -> u32 {
        self.m.borrow().base_of(r)
    }
    fn quest_stage(&self, q: u32) -> u16 {
        self.m.borrow().quests.get(&q).map_or(0, |s| s.stage.max(0) as u16)
    }
    fn quest_stage_done(&self, q: u32, stage: u16) -> bool {
        self.m.borrow().quests.get(&q).is_some_and(|s| s.done.contains(&(stage as i32)))
    }
    fn quest_running(&self, q: u32) -> bool {
        self.m.borrow().quests.get(&q).is_some_and(|s| s.running)
    }
    fn quest_completed(&self, q: u32) -> bool {
        self.m.borrow().quests.get(&q).is_some_and(|s| s.completed)
    }
    fn global(&self, g: u32) -> Option<f32> {
        self.m.borrow().global_value(g)
    }
    fn in_faction(&self, a: u32, f: u32) -> bool {
        let m = self.m.borrow();
        if let Some(r) = m.refs.get(&a).and_then(|st| st.factions.get(&f)) {
            return *r >= 0;
        }
        let base = m.base_of(a);
        m.world.npc_factions.get(&base).is_some_and(|fs| fs.iter().any(|&(fa, rank)| fa == f && rank >= 0)) || m.in_alias_faction(a, f)
    }
    fn faction_rank(&self, a: u32, f: u32) -> i32 {
        let m = self.m.borrow();
        if let Some(r) = m.refs.get(&a).and_then(|st| st.factions.get(&f)) {
            return *r;
        }
        let base = m.base_of(a);
        let r = m.world.npc_factions.get(&base).and_then(|fs| fs.iter().find(|&&(fa, _)| fa == f)).map_or(-1, |&(_, r)| r);
        if r < 0 && m.in_alias_faction(a, f) {
            return 0; // an alias faction (ALFC): rank 0
        }
        r
    }
    fn distance(&self, a: u32, b: u32) -> f32 {
        self.distance_sq(a, b).sqrt()
    }
    fn distance_sq(&self, a: u32, b: u32) -> f32 {
        // the player is the party: the nearest of them in the other reference's space (none there: the engine's "another space", MAX)
        if (a == PLAYER_REF) != (b == PLAYER_REF) && !self.positions.contains_key(&PLAYER_REF) {
            let m = self.m.borrow();
            if !m.party.is_empty() {
                let other = if a == PLAYER_REF { b } else { a };
                let Some((space, q)) = self.positions.get(&other).map(|p| (0, *p)).or_else(|| m.ref_place(other)) else { return f32::MAX };
                return m.party.iter().filter(|(s, _)| space == 0 || *s == space).map(|(_, p)| (p[0] - q[0]).powi(2) + (p[1] - q[1]).powi(2) + (p[2] - q[2]).powi(2)).fold(f32::MAX, f32::min);
            }
        }
        match (self.pos(a), self.pos(b)) {
            (Some(p), Some(q)) => (p[0] - q[0]) * (p[0] - q[0]) + (p[1] - q[1]) * (p[1] - q[1]) + (p[2] - q[2]) * (p[2] - q[2]),
            _ => self.unknown("where a reference is", f32::MAX),
        }
    }
    fn is_dead(&self, a: u32) -> bool {
        self.m.borrow().refs.get(&a).is_some_and(|st| st.dead)
    }
    fn sit_state(&self, r: u32) -> u8 {
        // (r851) the player is the party: a member in furniture is sitting (3); an NPC's seat is not known here
        let m = self.m.borrow();
        if r == PLAYER_REF {
            return if m.player_seats_on && m.player_seats.values().any(|&f| f != 0) { 3 } else { 0 };
        }
        drop(m);
        self.unknown("an NPC's seat", 0)
    }
    fn is_disabled(&self, r: u32) -> bool {
        self.m.borrow().refs.get(&r).is_some_and(|st| !st.enabled)
    }
    fn linked_ref(&self, r: u32) -> u32 {
        self.m.borrow().world.refs.get(&r).and_then(|x| x.links.iter().find(|&&(kw, _)| kw == 0)).map_or(0, |&(_, t)| t)
    }
    fn is_current_furniture(&self, actor: u32, furn: u32) -> Option<bool> {
        let m = self.m.borrow();
        if actor == PLAYER_REF {
            // the story's player is the party: any member in that furniture (furn 0, "in none": a member in none)
            if !m.player_seats_on {
                return None;
            }
            return Some(if furn == 0 { m.player_seats.len() < m.party.len().max(1) } else { m.player_seats.values().any(|&f| f == furn) });
        }
        None // (an NPC's furniture is not known here)
    }
    fn in_location(&self, location: u32, r: u32) -> bool {
        // (r669) the player is the party: any member's location (each member's place, `party_locations`); before, the location the
        // last member to change one moved to (`player_location`). SK_COND_PARTY_PLACE=0: the old reading.
        if r == PLAYER_REF {
            let m = self.m.borrow();
            if !m.party.is_empty() && m.party_place {
                let ls = m.party_locations();
                return ls.into_iter().any(|l| m.in_location(l, location));
            }
        }
        // (BGSLocation::IsInLocation on the subject's current location: GetInCurrentLoc and GetInCurrentLocAlias, `current_location`)
        if let Hold::Read(m) = self.m {
            return m.in_location(m.current_location_read(r), location);
        }
        let mut m = self.model_mut();
        let l = m.current_location(r);
        m.in_location(l, location)
    }
    fn race(&self, r: u32) -> u32 {
        // the player's is its game's (pstate's race), the player record's only when no game said
        if r == PLAYER_REF {
            if let Some((race, _)) = self.facts().and_then(|f| f.body) {
                return race;
            }
        }
        let m = self.m.borrow();
        let base = m.base_of(r);
        m.traits(base).map_or(0, |t| t.race)
    }
    fn party_places(&self) -> Vec<(u32, bool)> {
        // (r669) every member's cell's worldspace (0: an interior) and interior flag: GetInWorldspace and IsInInterior on the player
        // read the party, as GetInCell reads `party_cells`. SK_COND_PARTY_PLACE=0 (or no party): empty, the old reading (the cell a
        // place was last set for: the last member to cross a cell or a 4096-unit square)
        let m = self.m.borrow();
        if m.party.is_empty() || !m.party_place {
            return Vec::new();
        }
        m.party
            .iter()
            .map(|&(sp, p)| {
                let c = m.cell_at(sp, p).unwrap_or(sp);
                match m.world.cells.get(&c).or_else(|| m.world.cells.get(&sp)) {
                    Some(x) if x.interior || x.world == 0 => (0, true),
                    Some(x) => (x.world, false),
                    None => (sp, false), // (a worldspace the export has no cell of: the space itself)
                }
            })
            .collect()
    }
    fn party_cells(&self) -> Vec<u32> {
        // (mq-run round 176) every member's cell and the player's set place (`Model::player_cells`, which the quest conditions read
        // too). Before, a place set for the player hid the party: since main.rs's `player_place` (round 96) sets one live, GetInCell
        // on the player was the last mover's cell only. No party (the dialogue lab): empty, and the player's set place is read.
        let m = self.m.borrow();
        if m.party.is_empty() {
            return Vec::new();
        }
        m.player_cells()
    }
    fn cell(&self, r: u32) -> u32 {
        let m = self.m.borrow();
        m.ref_cell.get(&r).copied().unwrap_or_else(|| m.world.refs.get(&r).map_or(0, |x| x.cell))
    }
    fn in_interior(&self, r: u32) -> bool {
        let c = self.cell(r);
        self.m.borrow().world.cells.get(&c).is_some_and(|c| c.interior)
    }
    fn worldspace(&self, r: u32) -> u32 {
        let c = self.cell(r);
        self.m.borrow().world.cells.get(&c).map_or(0, |c| c.world)
    }
    fn list_contains(&self, list: u32, f: u32) -> bool {
        self.m.borrow().world.lists.get(&list).is_some_and(|l| l.contains(&f))
    }
    fn actor_value(&self, r: u32, av: u32) -> f32 {
        // the model keeps script-set values by name; the condition's index is not mapped. Morality (3) is the base's AIDT byte.
        if av == 3 {
            let m = self.m.borrow();
            return m.traits(m.base_of(r)).and_then(|n| n.ai).map_or(0.0, |a| a[3] as f32);
        }
        // (round 217) the player's skills (6..=23): the asking game's reported current values (pstate `s=`, GetActorValue)
        if r == PLAYER_REF && (6..=23).contains(&av) && asker_stats_on() {
            if let Some(k) = self.facts().and_then(|f| f.skills) {
                return k[(av - 6) as usize];
            }
        }
        // Speechcraft (0x11, the exe's index): the base skill (see base_actor_value); 0 where it is not known
        if av == 0x11 {
            return self.base_actor_value(r, av).unwrap_or(0.0);
        }
        // (r851) the AI values (0 Aggression, 1 Confidence, 2 Energy: the record's AIDT) and the values no record carries (68..77
        // Variable01..10, 79 FavorActive, 90 / 91 the bribe's and flattery's, 95 WaitingForPlayer: 0), a script's change first
        let m = self.m.borrow();
        let name = match av {
            0 => "aggression".to_string(),
            1 => "confidence".to_string(),
            2 => "energy".to_string(),
            68..=77 => format!("variable{:02}", av - 67),
            79 => "favoractive".to_string(),
            90 => "lastbribedintimidated".to_string(),
            91 => "lastflattered".to_string(),
            95 => "waitingforplayer".to_string(),
            _ => return self.unknown("an actor value", 0.0),
        };
        if let Some(&v) = m.refs.get(&r).and_then(|st| st.av.get(&name)) {
            return v;
        }
        if av > 2 {
            return 0.0;
        }
        match m.ai_data(m.rolled_base(r)) {
            Some(a) => a[av as usize] as f32,
            None => self.unknown("an NPC's AI data", 0.0),
        }
    }
    fn base_actor_value(&self, r: u32, av: u32) -> Option<f32> {
        // the skills' actor values 6..=23 are the 18 DNAM skills in order (one-handed 6 .. enchanting 23: Lockpicking 14 and
        // Speechcraft 17 are the two decompiled points). An NPC's is its record's base; the player's is what their game reported.
        let i = av.checked_sub(6).filter(|i| *i < 18)? as usize;
        let m = self.m.borrow();
        if r == PLAYER_REF {
            m.player_skills.map(|k| k[i] as f32)
        } else {
            m.traits(m.base_of(r)).and_then(|n| n.skills).map(|k| k[i] as f32)
        }
    }
    fn factions_of(&self, a: u32) -> Vec<u32> {
        let m = self.m.borrow();
        let mut out: Vec<u32> = m.refs.get(&a).map(|st| st.factions.iter().filter(|(_, r)| **r >= 0).map(|(f, _)| *f).collect()).unwrap_or_default();
        let base = m.base_of(a);
        let st = m.refs.get(&a);
        for (f, rank) in m.world.npc_factions.get(&base).into_iter().flatten() {
            if *rank >= 0 && !out.contains(f) && !st.and_then(|st| st.factions.get(f)).is_some_and(|&x| x < 0) {
                out.push(*f);
            }
        }
        for f in m.alias_factions_of(a) {
            if !out.contains(&f) && !st.and_then(|st| st.factions.get(&f)).is_some_and(|&x| x < 0) {
                out.push(f);
            }
        }
        out
    }
    fn vendor(&self, f: u32) -> Option<sk_sim::ai::conditions::Vendor> {
        self.m.borrow().world.vendors.get(&f).cloned()
    }
    fn has_spell(&self, a: u32, spell: u32) -> bool {
        let m = self.m.borrow();
        if let Some(st) = m.refs.get(&a) {
            if st.spells_added.contains(&spell) {
                return true;
            }
            if st.spells_removed.contains(&spell) {
                return false;
            }
        }
        let base = m.base_of(a);
        m.world.spells.get(&base).is_some_and(|l| l.contains(&spell)) || m.traits(base).is_some_and(|n| m.world.race_spells.get(&n.race).is_some_and(|l| l.contains(&spell)))
    }
    fn confidence(&self, r: u32) -> Option<u8> {
        let m = self.m.borrow();
        m.traits(m.base_of(r)).and_then(|n| n.ai).map(|a| a[1])
    }
    fn game_hour(&self) -> f32 {
        (self.m.borrow().game_days().rem_euclid(1.0) * 24.0) as f32
    }
    fn day_of_week(&self) -> i32 {
        (self.m.borrow().game_days().floor() as i64).rem_euclid(7) as i32
    }
    fn raining(&self) -> bool {
        let s = self.m.borrow().sky;
        s.map_or_else(|| self.unknown("the weather", false), |s| s.1)
    }
    fn snowing(&self) -> bool {
        let s = self.m.borrow().sky;
        s.map_or_else(|| self.unknown("the weather", false), |s| s.2)
    }
    fn linked_ref_by(&self, r: u32, keyword: u32) -> u32 {
        self.m.borrow().world.refs.get(&r).and_then(|x| x.links.iter().find(|&&(kw, _)| kw == keyword)).map_or(0, |&(_, t)| t)
    }
    fn is_destroyed(&self, r: u32) -> Option<bool> {
        Some(self.m.borrow().refs.get(&r).is_some_and(|st| st.destroyed))
    }
    fn editor_in_location(&self, location: u32, r: u32) -> Option<bool> {
        let m = self.m.borrow();
        let l = match m.persistent_location.get(&r) {
            Some(&l) => l,
            None => {
                let cell = m.world.refs.get(&r)?.cell;
                m.cell_location(cell)
            }
        };
        Some(m.in_location(l, location))
    }
    fn health(&self, actor: u32) -> Option<(f32, f32)> {
        // the server's pool where its combat holds one; an NPC in no fight and with no pool is unhurt on the server; one in a fight whose
        // pool was not handed here is not known
        let h = self.health.get(&actor).copied().or_else(|| self.m.borrow().healths.get(&actor).copied());
        h.or((actor != PLAYER_REF && !self.m.borrow().combat.contains(&actor)).then_some((1.0, 1.0)))
    }
    fn location_loaded(&self, location: u32) -> Option<bool> {
        // (a cell of the location is loaded where a player stands in it; the loaded cells around it are not counted)
        Some(self.in_location(location, PLAYER_REF))
    }
    fn worn_keyword_count(&self, r: u32, keyword: u32) -> Option<u32> {
        if r != PLAYER_REF {
            return None;
        }
        let m = self.m.borrow();
        Some(self.facts()?.worn.as_ref()?.iter().filter(|w| m.world.keywords.get(w).is_some_and(|k| k.contains(&keyword))).count() as u32)
    }
    fn owner(&self, r: u32) -> Option<u32> {
        // what a script set (the stables' SetActorOwner when a horse is bought); the placed owner (XOWN) is not in the export: none
        Some(self.m.borrow().refs.get(&r).and_then(|st| st.owner).unwrap_or(0))
    }
    fn is_locked(&self, r: u32) -> Option<bool> {
        // (a lock only a placement shut and no script or ledger fact touched is not in the model)
        self.m.borrow().refs.get(&r).map(|st| st.locked)
    }
    fn position(&self, r: u32) -> Option<[f32; 3]> {
        self.pos(r)
    }
    fn graph_int(&self, _: u32, name: &str) -> Option<i32> {
        // the answer for an actor that carries nothing, and only that: the story starts no carry idle. The carriers (CarryAndDropItem
        // 00079ABF, whose node 3 drops the thing when it reads 1) are answered by the runner's own live value first (r850)
        (name == "isCarryItem" || name.is_empty()).then_some(0)
    }
    fn combat_target(&self, _: u32) -> u32 {
        0
    }
    fn alias_ref(&self, quest: u32, alias: u32) -> u32 {
        if let Hold::Read(m) = self.m {
            return m.quests.get(&quest).and_then(|q| q.fills.get(&(alias as i32))).copied().unwrap_or_else(|| self.unknown("an alias not filled", 0));
        }
        self.model_mut().fill(quest, alias as i32)
    }
    fn package_input(&self, package: u32, id: u8) -> Option<sk_sim::ai::conditions::PackageValue> {
        self.package_inputs.get(&(package, id)).copied()
    }
    fn within_package_location(&self, package: u32, id: u8, r: u32) -> bool {
        match (self.package_locations.get(&(package, id)), self.pos(r)) {
            (Some((c, radius)), Some(p)) => {
                let d = [p[0] - c[0], p[1] - c[1], p[2] - c[2]];
                d[0] * d[0] + d[1] * d[1] + d[2] * d[2] <= radius * radius
            }
            _ => false,
        }
    }
    fn player_moving_into_new_space(&self) -> Option<bool> {
        self.moving_into_new_space
    }
    fn player_riding_mount(&self) -> Option<bool> {
        self.riding_mount
    }
    fn vm_variable(&self, form: u32, name: &str) -> Option<f32> {
        let m = self.m.borrow();
        let key = (form, lower(name));
        // (round 237) a two-state activator the server has not moved: its placed isOpen (the script's start)
        m.quest_vars.get(&key).copied().or_else(|| (key.1 == "::isopen_var").then(|| m.two_state_start(form)).flatten().map(|o| o as i32 as f32))
    }
    fn has_keyword(&self, r: u32, kw: u32) -> bool {
        let m = self.m.borrow();
        let base = m.base_of(r);
        m.world.keywords.get(&r).is_some_and(|k| k.contains(&kw)) || m.world.keywords.get(&base).is_some_and(|k| k.contains(&kw))
    }
    fn in_combat(&self, actor: u32) -> bool {
        self.m.borrow().combat.contains(&actor)
    }
    fn ignoring_combat(&self, _: u32) -> bool {
        false
    }
    fn scene_playing(&self, scene: u32) -> bool {
        self.m.borrow().scenes_playing.contains(&scene)
    }
    fn scene_action_complete(&self, scene: u32, id: u32) -> Option<bool> {
        Some(self.m.borrow().scene_actions.get(&(scene, id)).copied().unwrap_or(false))
    }
    fn player(&self) -> u32 {
        PLAYER_REF
    }
    fn has_inventory(&self, r: u32) -> bool {
        // (round 415) the player character always has its container changes (GetEquipped's gate), whatever the server's own ledger of
        // its items holds
        r == PLAYER_REF || self.m.borrow().refs.get(&r).is_some_and(|st| !st.items.is_empty())
    }
    /// (mq-run round 415) GetEquipped on the player: the asking game's player's own worn and held items (its `pfighter` report:
    /// PlayerFacts `worn`). The player a line's conditions read is the one talking (`asker`): in a party of three, the speaker's
    /// clothes count, nobody else's. No report: not worn (the engine's answer for an item it does not find worn). An NPC's worn items
    /// are not tracked: not worn, as before.
    fn is_worn(&self, actor: u32, item: u32) -> bool {
        actor == PLAYER_REF && self.facts().and_then(|f| f.worn.as_ref()).is_some_and(|w| w.contains(&item))
    }
    fn item_count(&self, r: u32, item: u32) -> i16 {
        self.m.borrow().refs.get(&r).and_then(|st| st.items.get(&item)).map_or(0, |&n| n.clamp(i16::MIN as i32, i16::MAX as i32) as i16)
    }
    fn is_bound_object(&self, f: u32) -> bool {
        matches!(self.form_type(f), Some(0x1A | 0x1B | 0x1E | 0x20 | 0x29 | 0x2D | 0x2E))
    }
    fn list_forms(&self, list: u32) -> Vec<u32> {
        self.m.borrow().world.lists.get(&list).cloned().unwrap_or_default()
    }
    fn talked_to_pc(&self, r: u32) -> bool {
        // (r621) the campaign's talked-to set (the server's conversations: talk.rs, kept in dialogue_state.txt)
        self.m.borrow().talked.contains(&r)
    }
    fn sex(&self, r: u32) -> Option<i32> {
        if r == PLAYER_REF {
            if let Some((_, female)) = self.facts().and_then(|f| f.body) {
                return Some(female as i32);
            }
        }
        let m = self.m.borrow();
        let base = m.base_of(r);
        m.traits(base).map(|t| (t.flags & 0x1) as i32)
    }
    fn voice_type(&self, r: u32) -> u32 {
        let m = self.m.borrow();
        let base = m.base_of(r);
        m.traits(base).map_or(0, |t| t.voice)
    }
    fn is_commanded(&self, _: u32) -> bool {
        false
    }
    fn in_dialogue_with_player(&self, r: u32) -> bool {
        self.talking.contains(&r)
    }
    /// (mq-run round 428) the flag is up from a talk's start on the actor to its end, the target the player: the server's talks with a
    /// player (`talking`). MS13ArvelCutStage3 00053119 phase 0 ends on `IsGreetingPlayer == 0` on Arvel; unserved, the list was false
    /// for good, the scene kept him and MS13ArvelRunsScene 0003A1E4 (MS13 35) never began.
    fn greeting_player(&self, r: u32) -> bool {
        self.talking.contains(&r)
    }
    fn relationship_rank(&self, a: u32, b: u32) -> i32 {
        let m = self.m.borrow();
        // (mq-run round 137) a rank a script set (Actor.SetRelationshipRank: the engine changes the pair's record, so the condition
        // reads it, either way round): MQ102A 10's fragment sets Hadvar's to the player at 2, which his Hello 0002C654's
        // `GetRelationshipRank > 0` reads
        if let Some(&v) = m.refs.get(&a).and_then(|s| s.relationships.get(&b)).or_else(|| m.refs.get(&b).and_then(|s| s.relationships.get(&a))) {
            return v;
        }
        let (ba, bb) = (m.base_of(a), m.base_of(b));
        // the pair's record (either order); the last loaded one wins, as the engine's map keeps the last it inserted
        m.world.relationships.iter().rev().find(|r| (r.a == ba && r.b == bb) || (r.a == bb && r.b == ba)).map_or(0, |r| r.rank)
    }
    fn dead_count(&self, base: u32) -> i32 {
        // (mq-run round 171) one walk counts every base's dead references, kept until the model changes (`dead_counts`,
        // `model_mut`): the count of `base` is the old walk's (`refs` with `dead` whose `base_of` is `base`)
        let mut kept = self.dead_counts.borrow_mut();
        let counts = kept.get_or_insert_with(|| self.m.borrow().dead_counts());
        counts.get(&base).copied().unwrap_or(0)
    }
    fn level(&self, r: u32) -> u16 {
        let m = self.m.borrow();
        match m.traits(m.base_of(r)) {
            // the base's level, or (ACBS flag 0x80, "PC level mult") the player's level times the multiplier in 0.001 steps
            Some(n) if n.flags & 0x80 != 0 => {
                // FUN_14019c480: held to the calc minimum, and capped at the calc maximum, when they are set
                let v = (self.player_level as f32 * n.level as f32 * 0.001) as u16;
                if n.calc_min != 0 && v < n.calc_min {
                    n.calc_min
                } else if n.calc_max != 0 && n.calc_max < v {
                    n.calc_max
                } else {
                    v
                }
            }
            Some(n) => n.level as u16,
            None => 1,
        }
    }
    fn player_level(&self) -> u16 {
        match self.facts().and_then(|f| f.level).filter(|_| asker_stats_on()) {
            Some(l) => l,
            None => self.player_level,
        }
    }
    fn crime_faction(&self, r: u32) -> u32 {
        let m = self.m.borrow();
        m.traits(m.base_of(r)).map_or(0, |n| n.crime_faction)
    }
    fn location_keyword_data(&self, location: u32, keyword: u32) -> i32 {
        self.m.borrow().keyword_data.get(&(location, keyword)).copied().unwrap_or(0)
    }
    fn location_has_keyword(&self, r: u32, keyword: u32) -> bool {
        if let Hold::Read(m) = self.m {
            let l = m.current_location_read(r);
            return l != 0 && m.world.keywords.get(&l).is_some_and(|k| k.contains(&keyword));
        }
        let mut m = self.model_mut();
        let l = m.editor_location(r);
        l != 0 && m.world.keywords.get(&l).is_some_and(|k| k.contains(&keyword))
    }
}

#[cfg(test)]
mod location_tests {
    use super::*;
    use sk_sim::ai::conditions::CondEnv;

    /// mq-run round 28: GetInCurrentLoc on the player read the player record's editor location (where the record is placed: nowhere a
    /// party is), where the engine reads the player's current location (PlayerCharacter +0x11C8, `TESObjectREFR::GetCurrentLocation`
    /// 0x1402AABF0). GetIsEditorLocation (565) still reads the editor location.
    #[test]
    fn get_in_current_loc_on_the_player_reads_where_the_party_is_not_the_player_records_editor_location() {
        const RIVERWOOD: u32 = 0x13163;
        const WHITERUN_HOLD: u32 = 0x16772;
        let mut m = Model::default();
        m.world.parent_location.insert(RIVERWOOD, WHITERUN_HOLD);
        let cond = |func: u16| Condition { func, op: 0, value: 1.0, p1: WHITERUN_HOLD, p3: -1, ..Default::default() };
        assert!(!m.evaluate(0, &[cond(359)], PLAYER_REF), "no location known yet: the record's editor location (none)");
        m.player_location = Some(RIVERWOOD);
        assert!(m.evaluate(0, &[cond(359)], PLAYER_REF), "the party is in Riverwood, in Whiterun Hold");
        assert!(!m.evaluate(0, &[cond(565)], PLAYER_REF), "GetIsEditorLocation reads the editor location");
        let env = ModelEnv::new(&mut m);
        assert!(env.in_location(WHITERUN_HOLD, PLAYER_REF), "the sim's conditions (359, 360) read it too");
    }

    /// (r768, SK_TRIG_LOADED_ONLY) The story's trigger volumes test a body the server moves only in a cell a player's game has loaded
    /// (`trig_tests_body` on `place_attached`, HasLoaded3D's rule): an interior a member is in, an exterior cell within two grid cells of a
    /// member in the same worldspace. Leg 12: the party in Dragonsreach (000165A3), Morthal's walkers at (-38596, 63463) in Tamriel.
    #[test]
    fn r768_a_body_is_tested_by_the_triggers_only_in_a_cell_a_players_game_has_loaded() {
        const DRAGONSREACH: u32 = 0x0001_65A3;
        const TAMRIEL: u32 = 0x3C;
        let mut m = Model::default();
        Rc::make_mut(&mut m.world.cells).insert(DRAGONSREACH, CellData { interior: true, ..Default::default() });
        let morthal = [-38596.4, 63463.2, -13822.2];
        assert!(m.trig_loaded_only, "on by default");
        assert!(!m.trig_tests_body(TAMRIEL, morthal), "no party: nothing is loaded");
        m.party = vec![(DRAGONSREACH, [60.0, 0.0, 0.0]), (DRAGONSREACH, [120.0, 0.0, 0.0])];
        assert!(!m.trig_tests_body(TAMRIEL, morthal), "the party in Dragonsreach: no game has Morthal loaded");
        assert!(m.trig_tests_body(DRAGONSREACH, [900.0, -2000.0, 0.0]), "a body in the members' interior is");
        assert!(!m.trig_tests_body(0x0001_38CF, [0.0; 3]), "another interior is not");
        // (its grid cell (-10, 15); a member in (-8, 13) has it in the 5 x 5 square, one in (-7, 15) does not)
        m.party.push((TAMRIEL, [morthal[0] + 2.0 * 4096.0, morthal[1] - 1.5 * 4096.0, -13000.0]));
        assert!(m.trig_tests_body(TAMRIEL, morthal), "one member two cells from it in Tamriel: its cell is loaded there");
        m.party.pop();
        m.party.push((TAMRIEL, [morthal[0] + 3.0 * 4096.0, morthal[1], -13000.0]));
        assert!(!m.trig_tests_body(TAMRIEL, morthal), "three cells off: not loaded");
        m.party.push((0x0001_0000, morthal));
        assert!(!m.trig_tests_body(TAMRIEL, morthal), "the same coordinates in another worldspace: not loaded");
        m.trig_loaded_only = false;
        assert!(m.trig_tests_body(TAMRIEL, morthal), "switch off: tested everywhere, as before");
    }
}

#[cfg(test)]
mod enable_parent_tests {
    //! mq-run round 100: enable parents (XESP). Skuldafn's Nahkriin 00013B66 has MQ303SetStage160 000EA5C6 as his enable parent with
    //! the "opposite" flag: the trigger's disableWhenDone enables him, and MQ303PortalScene's phase 0 waits on his 3D.
    use super::*;

    fn pairs(m: &mut Model, p: &[(u32, u32, bool)]) {
        for &(kid, parent, opp) in p {
            m.world.add_enable_parent(kid, parent, opp);
        }
    }

    fn cmds(m: &Model) -> Vec<(String, u32)> {
        m.commands.iter().map(|c| (c.native.clone(), c.target)).collect()
    }

    #[test]
    fn a_child_follows_its_parent_the_same_or_the_opposite_with_a_command_for_each_change() {
        let mut m = Model::default();
        pairs(&mut m, &[(0xB1, 0xA, false), (0xB2, 0xA, true)]);
        m.start_disabled(0xB2); // (enabled parent, opposite child: off at the start)
        let changed = m.follow_enable_parent(0xA, false, true);
        assert!(!m.is_enabled(0xB1), "the same as its parent: off");
        assert!(m.is_enabled(0xB2), "the opposite of its parent: on (Nahkriin's)");
        assert_eq!(changed.len(), 2);
        let c = cmds(&m);
        assert!(c.contains(&("ObjectReference.Disable".into(), 0xB1)) && c.contains(&("ObjectReference.Enable".into(), 0xB2)), "{c:?}");
        // (again: nothing changes, no command)
        m.commands.clear();
        assert!(m.follow_enable_parent(0xA, false, true).is_empty());
        assert!(m.commands.is_empty());
        // (and back)
        m.follow_enable_parent(0xA, true, true);
        assert!(m.is_enabled(0xB1) && !m.is_enabled(0xB2));
    }

    #[test]
    fn a_chain_follows_to_its_end_and_a_cycle_is_walked_once() {
        let mut m = Model::default();
        pairs(&mut m, &[(0xB, 0xA, false), (0xC, 0xB, true), (0xD, 0xC, false)]);
        m.follow_enable_parent(0xA, false, true);
        assert!(!m.is_enabled(0xB) && m.is_enabled(0xC) && m.is_enabled(0xD), "B off, C opposite of B (on), D as C (on)");
        let mut m = Model::default();
        m.start_disabled(0xD);
        pairs(&mut m, &[(0xB, 0xA, false), (0xA, 0xB, false), (0xC, 0xC, false)]);
        assert!(!m.world.enable_parent.contains_key(&0xC), "its own parent: ignored");
        let changed = m.follow_enable_parent(0xA, false, true);
        assert_eq!(changed, vec![(0xB, false)], "the cycle back to A stops there: A is the one that changed");
        assert_eq!(m.settle_enable_parents(), 0, "a pure cycle has no root: settling leaves it");
    }

    fn native(m: &mut Model, vm: &mut crate::vm::Vm, method: &str, f: u32) {
        let run = m.natives.get(&format!("objectreference.{method}")).expect("bound").clone();
        run(m, vm, &mut crate::vm::NativeCall { cls: "ObjectReference".into(), method: method.into(), self_: Value::obj(Handle::form(f), "ObjectReference"), args: Vec::new() });
    }

    /// (r1051, docs/re/ENABLE.md 2) both ways of the switch: what a script's four natives do to a child, and to its parent.
    #[test]
    fn r1051_a_scripts_enable_or_disable_of_a_child_is_refused_with_the_engines_error() {
        let run = |refuses: bool| {
            let mut vm = crate::vm::Vm::new(Box::new(|_| None));
            let mut m = Model { enable_parent_refuses: refuses, ..Default::default() };
            m.bind_natives(&mut vm);
            m.start_disabled(0xA);
            pairs(&mut m, &[(0xB, 0xA, false)]);
            m.settle_enable_parents();
            let mut seen = Vec::new();
            for (method, f) in [("enable", 0xB), ("disable", 0xB), ("enablenowait", 0xA), ("disablenowait", 0xB)] {
                native(&mut m, &mut vm, method, f);
                seen.push((m.is_enabled(0xB), m.native_errors.len()));
            }
            (seen, m.native_errors.clone(), cmds(&m), m.is_enabled(0xA))
        };
        let (seen, errors, told, _) = run(true);
        assert_eq!(seen, vec![(false, 1), (false, 1), (true, 1), (true, 2)], "refused; off already: silent; with its parent; refused");
        assert_eq!(errors, vec!["(0000000B): cannot enable an object with an enable state parent.", "(0000000B): cannot disable an object with an enable state parent."]);
        assert_eq!(told.len(), 2, "the parent's call and the one it carries: {told:?}");
        let (seen, errors, told, parent) = run(false);
        assert_eq!(seen, vec![(true, 0), (false, 0), (true, 0), (false, 0)], "SK_ENABLE_PARENT_REFUSES=0: a child off under a parent that is on");
        assert!(parent && errors.is_empty() && told.len() == 5, "{told:?}");
    }

    /// (r1051, docs/re/ENABLE.md 4) a child flagged off by the plugin under a parent that has it on
    #[test]
    fn r1051_at_load_a_childs_own_flag_does_not_count() {
        let run = |alone: bool| {
            let mut m = Model { enable_child_starts: alone, ..Default::default() };
            [0xB, 0xC, 0xD].into_iter().for_each(|f| m.start_disabled(f));
            pairs(&mut m, &[(0xB, 0xA, false), (0xC, 0xA, true), (0xD, 0xB, false)]);
            let n = m.settle_enable_parents();
            assert_eq!(m.settle_enable_parents(), 0, "settled");
            (n, [0xB, 0xC, 0xD].map(|f| m.is_enabled(f)), m.world.initially_disabled.len())
        };
        assert_eq!(run(true), (2, [true, false, true], 1), "B and D as A; C the opposite; only C starts off");
        assert_eq!(run(false), (0, [false; 3], 3), "SK_ENABLE_CHILD_STARTS=0: as their own flags say");
    }

    /// (r1057) what a record's reader does with the children it is silent on
    #[test]
    fn r1057_a_records_silent_children_follow_a_switched_parent() {
        // P and Q start off. A (opposite of P) and B (as A) start on; C (opposite of P) is named by the record; D (as C); E is Q's.
        let (p, q, a, b, c, d, e) = (0x1, 0x2, 0xA, 0xB, 0xC, 0xD, 0xE);
        let run = |follows: bool, c_on: bool| {
            let mut m = Model { record_child_follows: follows, ..Default::default() };
            [p, q, a].into_iter().for_each(|f| m.start_disabled(f)); // (A flagged off itself: the class of the 99)
            pairs(&mut m, &[(a, p, true), (b, a, false), (c, p, true), (d, c, false), (e, q, false)]);
            m.enable_child_starts = true;
            m.settle_enable_parents();
            assert_eq!([a, b, c, d, e].map(|f| m.is_enabled(f)), [true, true, true, true, false], "the start");
            for (f, on) in [(p, true), (c, c_on)] {
                m.set_enabled_state(f, on); // the record's lines
            }
            let mut n = m.settle_record_children(&[p, c].into());
            n.sort_unstable();
            assert!(m.settle_record_children(&[p, c].into()).is_empty() && m.commands.is_empty(), "settled; state only");
            (n, [a, b, c, d, e].map(|f| m.is_enabled(f)), m.unlike_their_parents())
        };
        assert_eq!(run(true, false), (vec![(a, false), (b, false), (d, false)], [false; 5], vec![]), "A as P says, B as A, D as C's line; E's parent is at its start");
        assert_eq!(run(true, true), (vec![(a, false), (b, false)], [false, false, true, true, false], vec![(c, true)]), "C's own line wins, and the writer says it again");
        assert_eq!(run(false, false), (vec![], [true, true, false, true, false], vec![]), "SK_RECORD_CHILD_FOLLOWS=0: at their start states, A on under a P that has it off");
    }

    #[test]
    fn a_later_plugins_parent_replaces_the_earlier_one() {
        let mut m = Model::default();
        pairs(&mut m, &[(0xB, 0xA, false), (0xB, 0xE, true)]);
        assert_eq!(m.world.enable_parent.get(&0xB), Some(&(0xE, true)));
        assert!(m.world.enable_children.get(&0xA).is_none_or(|v| v.is_empty()));
        assert!(m.follow_enable_parent(0xA, false, true).is_empty(), "the old parent no longer carries it");
    }

    #[test]
    fn at_load_a_child_of_a_parent_that_starts_off_starts_off_and_a_restored_change_carries_its_children() {
        let mut m = Model::default();
        // A starts off; B (as A) is not flagged off itself; C (opposite of A) is on; D (as B) chained.
        m.start_disabled(0xA);
        pairs(&mut m, &[(0xB, 0xA, false), (0xC, 0xA, true), (0xD, 0xB, false)]);
        assert_eq!(m.settle_enable_parents(), 2);
        assert!(!m.is_enabled(0xB) && m.is_enabled(0xC) && !m.is_enabled(0xD), "B and D under the disabled A start off; C stays on");
        assert_eq!(m.settle_enable_parents(), 0, "settled: a second pass changes nothing");
        assert!(m.commands.is_empty(), "load is state only");
        // A restored stage enabled P (it starts off) before the pairs came: its children follow it.
        let mut m = Model::default();
        m.start_disabled(0x1);
        m.start_disabled(0x3);
        m.refs.get_mut(&0x1).unwrap().enabled = true;
        pairs(&mut m, &[(0x2, 0x1, true), (0x3, 0x1, false)]);
        m.settle_enable_parents();
        assert!(!m.is_enabled(0x2) && m.is_enabled(0x3), "the opposite child goes off, the same child comes on");
    }

    #[test]
    fn the_world_txt_xe_line_loads_a_pair() {
        let dir = std::env::temp_dir().join(format!("sk-xe-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let p = dir.join("world.txt");
        std::fs::write(&p, "R 000EA5C6 00033F50 00027953 0 0 0 0 0 0\nR 00013B66 000F849B 0002794E 0 0 0 0 0 0\nD 00013B66\nXE 00013B66 000EA5C6 1\n").unwrap();
        let mut m = Model::default();
        m.load_world(p.to_str().unwrap()).unwrap();
        let _ = std::fs::remove_file(&p);
        assert_eq!(m.world.enable_parent.get(&0x13B66), Some(&(0xEA5C6, true)));
        assert!(!m.is_enabled(0x13B66), "Nahkriin starts off");
        m.follow_enable_parent(0xEA5C6, false, true);
        assert!(m.is_enabled(0x13B66), "the trigger's disable enables him");
    }
}

#[cfg(test)]
mod equipped_shout_tests {
    //! mq-run round 147: MQ105 127. Stage 125's fragment (QF_MQ105 Fragment_92) runs `Alias_Wulfgar.GetActorRef().EquipShout(
    //! WhirlwindSprint)` and MQ105BorriTeachScene 0002F7AF phase 26 ends on `Wulfgar.GetEquippedShout(0002F7BA) == 1`; its phase 28
    //! end fragment sets 127. The server had no equipped shout for an NPC: the condition was refused, the scene held, 127 never came.
    use super::*;
    use sk_sim::ai::conditions::{list_true, Item, Solution};
    use sk_sim::rng::{stream, Rolls};

    const WULFGAR: u32 = 0x2C6C7;
    const SPRINT: u32 = 0x2F7BA;

    fn hex_bytes(h: &str) -> Vec<u8> {
        (0..h.len()).step_by(2).map(|i| u8::from_str_radix(&h[i..i + 2], 16).unwrap()).collect()
    }

    fn phase26(m: &mut Model) -> Option<bool> {
        // the scene's SPE 26 condition, run on a reference (Wulfgar) rather than the quest alias
        let mut b = hex_bytes("000000000000803f43020000baf7020000000000020000000000000000000000");
        b[24..28].copy_from_slice(&WULFGAR.to_le_bytes());
        let it = Item::parse(&b).expect("the CTDA");
        let env = ModelEnv::new(m);
        let sol = Solution { subject: PLAYER_REF, target: 0, quest: 0, package: 0 };
        let mut rolls = Rolls { seed: 1, entity: 1, stream: stream::AI, tick: 0, n: 0 };
        list_true(&[it], &sol, &env, &mut rolls).ok()
    }

    #[test]
    fn a_scripts_equip_shout_on_an_npc_is_its_get_equipped_shout() {
        let mut m = Model::default();
        m.equipped_shouts = Some(BTreeMap::new());
        assert_eq!(phase26(&mut m), Some(false), "nothing equipped yet: the phase waits");
        m.equipped_shouts.as_mut().unwrap().insert(WULFGAR, SPRINT);
        assert_eq!(phase26(&mut m), Some(true), "stage 125's EquipShout: the phase ends");
        m.equipped_shouts.as_mut().unwrap().insert(WULFGAR, 0x13E08);
        assert_eq!(phase26(&mut m), Some(false), "another shout");
        m.equipped_shouts = None;
        assert_eq!(phase26(&mut m), None, "SK_STORY_EQUIPPED_SHOUT=0: refused, as before");
    }
}

/// (mq-run round 157, `SK_PARTWAY_DOORS`, default on; 0: off) a walk through load doors cut short leaves the actor along its route
/// (`Model::partway_to`), not where it started.
pub fn partway_doors() -> bool {
    std::env::var("SK_PARTWAY_DOORS").map_or(true, |v| v != "0")
}

#[cfg(test)]
mod round213_condition_tests {
    //! mq-run round 213: GetFlyingState (633) and GetLocationCleared (250), from what the server holds, else refused.
    use super::*;
    use sk_sim::ai::conditions::{item_true, Item, Solution};
    use sk_sim::rng::{stream, Rolls};

    const ALDUIN: u32 = 0x32B94;
    const MOUND: u32 = 0x19158;

    fn eval(m: &mut Model, func: u16, subject: u32, p1: u32, want: f32) -> Result<bool, u16> {
        let mut b = vec![0u8; 32];
        b[4..8].copy_from_slice(&want.to_le_bytes());
        b[8..10].copy_from_slice(&func.to_le_bytes());
        b[12..16].copy_from_slice(&p1.to_le_bytes());
        let it = Item::parse(&b).expect("the CTDA");
        let env = ModelEnv::new(m);
        let sol = Solution { subject, target: 0, quest: 0, package: 0 };
        let mut rolls = Rolls { seed: 1, entity: 1, stream: stream::AI, tick: 0, n: 0 };
        item_true(&it, &sol, &env, &mut rolls).map_err(|u| u.func)
    }

    #[test]
    fn get_flying_state_reads_the_servers_flight_or_its_grounding_else_is_refused() {
        let mut m = Model::default();
        let clock = std::rc::Rc::new(std::cell::Cell::new(100.0));
        m.clock = Some(clock.clone());
        assert_eq!(eval(&mut m, 633, ALDUIN, 0, 0.0), Err(633), "a dragon the server neither flies nor grounded: the games' state, refused");
        m.flight_on = true;
        m.flying.insert(ALDUIN, Flight { state: 2, ..Default::default() });
        assert_eq!(eval(&mut m, 633, ALDUIN, 0, 0.0), Ok(false), "cruising on the server's flight: not 0");
        assert_eq!(eval(&mut m, 633, ALDUIN, 0, 2.0), Ok(true));
        m.flight_on = false;
        assert_eq!(eval(&mut m, 633, ALDUIN, 0, 0.0), Err(633), "SK_STORY_FLIGHT=0: the flight is not the server's");
        m.flying.remove(&ALDUIN);
        m.landing.insert(ALDUIN, 100.0);
        clock.set(100.0 + LANDING_S + 0.1);
        assert_eq!(eval(&mut m, 633, ALDUIN, 0, 0.0), Ok(true), "grounded by a script or Dragonrend, landed: 0");
    }

    #[test]
    fn get_location_cleared_is_served_only_for_a_known_clear() {
        let mut m = Model::default();
        assert_eq!(eval(&mut m, 250, PLAYER_REF, MOUND, 1.0), Err(250), "not set by a script: the engine may have cleared it, refused");
        m.refs.entry(MOUND).or_default().cleared = true;
        assert_eq!(eval(&mut m, 250, PLAYER_REF, MOUND, 1.0), Ok(true), "a script's SetCleared");
        assert_eq!(eval(&mut m, 250, PLAYER_REF, MOUND, 0.0), Ok(false));
    }
}

#[cfg(test)]
mod door_motion_tests {
    //! mq-run round 159: MQ105's Sprint trial. SprintTrialScene 0002F7B7 opens the gate 0003FAFB (SetOpen(true)), enables the
    //! success box 0003FB02 behind it, then shuts the gate (SetOpen(false)); its next phase waits for GetOpenState == 3 and its
    //! fragment disables the box. The server's GetOpenState read the ledger's door alone, which a script's SetOpen never reached
    //! headless: ~17 s after the SetOpen(false) the box was still enabled and a party walking in set MQ105 140 without the dash.
    use super::*;
    use sk_sim::ai::conditions::{list_true, Item, Solution};
    use sk_sim::rng::{stream, Rolls};

    const GATE: u32 = 0x3FAFB;

    /// GetOpenState (157) of the gate == `want` (the CTDA run on the reference)
    fn state_is(m: &mut Model, want: f32) -> Option<bool> {
        let mut b = vec![0u8; 32];
        b[4..8].copy_from_slice(&want.to_le_bytes());
        b[8..10].copy_from_slice(&157u16.to_le_bytes());
        b[20..24].copy_from_slice(&2u32.to_le_bytes());
        b[24..28].copy_from_slice(&GATE.to_le_bytes());
        let it = Item::parse(&b).expect("the CTDA");
        let env = ModelEnv::new(m);
        let sol = Solution { subject: PLAYER_REF, target: 0, quest: 0, package: 0 };
        let mut rolls = Rolls { seed: 1, entity: 1, stream: stream::AI, tick: 0, n: 0 };
        list_true(&[it], &sol, &env, &mut rolls).ok()
    }

    #[test]
    fn a_scripts_set_open_false_shuts_the_gate_over_its_animation_then_get_open_state_reads_closed() {
        let mut m = Model::default();
        let clock = std::rc::Rc::new(std::cell::Cell::new(100.0));
        m.clock = Some(clock.clone());
        assert_eq!(m.door_state(GATE), None, "no ledger, no SetOpen: not known");
        m.set_open(GATE, true);
        assert_eq!(m.door_state(GATE), Some(2), "opening");
        clock.set(100.0 + DOOR_MOVE_S + 0.01);
        assert_eq!(m.door_state(GATE), Some(1), "open");
        clock.set(110.0);
        m.set_open(GATE, false);
        assert_eq!(m.door_state(GATE), Some(4), "closing");
        assert_eq!(state_is(&mut m, 3.0), Some(false), "the scene's phase still waits while it swings");
        // a game's report of the door it still shows open, sent before the server's SetOpen reached it: the close goes on
        clock.set(110.5);
        m.ledger_door(GATE, Some(true));
        assert_eq!(m.door_state(GATE), Some(4));
        clock.set(110.0 + DOOR_MOVE_S + 0.01);
        assert_eq!(m.door_state(GATE), Some(3), "shut one animation after the SetOpen(false), not ~17 s or never");
        assert_eq!(state_is(&mut m, 3.0), Some(true), "GetOpenState == 3: the phase ends (its fragment disables the box)");
        m.set_open(GATE, false);
        assert_eq!(m.door_state(GATE), Some(3), "SetOpen(false) on a shut door: no new swing");
        // after the motion, a player's own later open (the ledger's) is the door's state
        m.ledger_door(GATE, Some(true));
        assert_eq!(m.door_state(GATE), Some(1));
        m.door_secs.insert(GATE, 2.5);
        clock.set(200.0);
        m.set_open(GATE, false);
        clock.set(201.5);
        assert_eq!(m.door_state(GATE), Some(4), "a door's own animation length, where the server knows it");
    }

    /// The scene's fragment Fragment_3 is `SprintTrialGate.SetOpen(false)` on SF_MQ105SprintTrialScene_0002F7B7's own property, which
    /// the export lacks: it resolves to the quest's same-named property (MQ105QuestScript's and QF_MQ105's agree: 0003FAFB).
    #[test]
    fn a_scene_fragments_property_is_its_quests_same_named_one() {
        use crate::vm::{Handle, Value, World};
        const SCENE: u32 = 0x2F7B7;
        const MQ105: u32 = 0x242BA;
        let mut m = Model::default();
        m.world.scene_quests.insert(SCENE, MQ105);
        let b = m.bindings.entry(MQ105).or_default();
        for sc in ["mq105questscript", "qf_mq105_000242ba"] {
            b.props.entry(sc.into()).or_default().insert("sprinttrialgate".into(), Value::obj(Handle::form(GATE), "ObjectReference"));
        }
        b.props.entry("mq105questscript".into()).or_default().insert("sprinttrialsuccesstrigger".into(), Value::obj(Handle::form(0x3FB02), "ObjectReference"));
        let v = m.property_value(Handle::form(SCENE), "SF_MQ105SprintTrialScene_0002F7B7", "SprintTrialGate");
        assert_eq!(v.map(|v| v.h.form), Some(GATE));
        let v = m.property_value(Handle::form(SCENE), "SF_MQ105SprintTrialScene_0002F7B7", "SprintTrialSuccessTrigger");
        assert_eq!(v.map(|v| v.h.form), Some(0x3FB02));
        assert!(m.property_value(Handle::form(SCENE), "SF_MQ105SprintTrialScene_0002F7B7", "Nothing").is_none());
        // two of the quest's scripts disagree: not a guess
        m.bindings.get_mut(&MQ105).unwrap().props.get_mut("qf_mq105_000242ba").unwrap().insert("sprinttrialsuccesstrigger".into(), Value::obj(Handle::form(0x1), "ObjectReference"));
        assert!(m.property_value(Handle::form(SCENE), "SF_MQ105SprintTrialScene_0002F7B7", "SprintTrialSuccessTrigger").is_none());
    }

    /// (round 161) scene_export.py's `FP` lines: the SCEN/PACK record's own VMAD properties win; with them the stand-ins are off for
    /// that fragment script (a property the record lacks is None, as in the game, even when the quest has a same-named one).
    #[test]
    fn a_fragments_exported_property_is_the_records_own_and_beats_the_stand_in() {
        use crate::vm::{Handle, Value, World};
        const SCENE: u32 = 0x2F7B7;
        const MQ105: u32 = 0x242BA;
        const PKG: u32 = 0x3581D;
        let mut m = Model::default();
        let n = m.load_package_fragments(
            "FP 0002F7B7 SF_MQ105SprintTrialScene_0002F7B7 SprintTrialGate obj 0003FAFB -1\n\
             FP 0002F7B7 SF_MQ105SprintTrialScene_0002F7B7 Count int 3\n\
             PF 0003581D end PF_MQ106AlduinEscape_0003581D Fragment_0 quest=00032926\n\
             FP 0003581D PF_MQ106AlduinEscape_0003581D MQ106 obj 00032926 -1\n",
        );
        assert_eq!((n, m.world.fragment_props), (1, 3));
        // a quest whose same-named property disagrees with the record: the record wins
        m.world.scene_quests.insert(SCENE, MQ105);
        let b = m.bindings.entry(MQ105).or_default();
        b.props.entry("mq105questscript".into()).or_default().insert("sprinttrialgate".into(), Value::obj(Handle::form(0x1), "ObjectReference"));
        b.props.entry("mq105questscript".into()).or_default().insert("sprinttrialsuccesstrigger".into(), Value::obj(Handle::form(0x3FB02), "ObjectReference"));
        let sf = "SF_MQ105SprintTrialScene_0002F7B7";
        assert_eq!(m.property_value(Handle::form(SCENE), sf, "SprintTrialGate").map(|v| v.h.form), Some(GATE));
        assert_eq!(m.property_value(Handle::form(SCENE), sf, "count").map(|v| v.i), Some(3));
        assert!(m.property_value(Handle::form(SCENE), sf, "SprintTrialSuccessTrigger").is_none(), "the record has no such property: no guess");
        assert!(m.frag_stand_ins.is_empty());
        assert_eq!(m.property_value(Handle::form(PKG), "PF_MQ106AlduinEscape_0003581D", "MQ106").map(|v| v.h.form), Some(0x32926));
    }
}

#[cfg(test)]
mod act2_vm_tests {
    //! mq-run round 324 (`SK_ACT2_VM_OWNS`): a script's Activate on a two-state activator flips it in the model, and GetOpenState reads
    //! it (docs/re/INTERACTION.md section 14: the pillar puzzle's lever sets `doorOpened` from the gate's GetOpenState right after its
    //! own Activate; a pillar leaving its solve face activates the gate again).
    use super::*;

    const GATE: u32 = 0x3B9F1;
    const DOOR: u32 = 0xD00;

    #[test]
    fn a_scripts_activate_flips_a_two_state_activator_and_get_open_state_reads_it() {
        let mut m = Model::default();
        let clock = std::rc::Rc::new(std::cell::Cell::new(10.0));
        m.clock = Some(clock.clone());
        m.world.scripts.insert(GATE, vec!["default2StateActivator".into()]);
        assert_eq!(m.script_activates_two_state(0x123, 0x9), None, "not a two-state activator: the games' command, as before");
        assert_eq!(m.open_state(0x123), 0, "not known: 0, the unbound native's answer before");
        assert_eq!(m.open_state(GATE), 3, "placed shut");
        assert_eq!(m.script_activates_two_state(GATE, 0x3E728), Some(true));
        assert_eq!(m.open_state(GATE), 2, "opening: what the lever's GetOpenState reads right after its Activate");
        assert_eq!(m.act2_flips, vec![(GATE, true, 0x3E728)], "queued for the server's act2 fact");
        assert!(m.act2_vm_driven.contains(&GATE));
        assert_eq!(m.quest_vars.get(&(GATE, "::isopen_var".to_string())), Some(&1.0), "the conditions' isOpen");
        clock.set(10.0 + DOOR_MOVE_S + 0.01);
        assert_eq!(m.open_state(GATE), 1, "open");
        assert_eq!(m.script_activates_two_state(GATE, 0x3E728), Some(false), "activated again: it shuts");
        assert_eq!(m.open_state(GATE), 4, "closing");
        clock.set(20.0);
        assert_eq!(m.open_state(GATE), 3, "shut");
        assert_eq!(m.act2_flips.len(), 2);
        // a ledgered fact since (a player's own use, taken by the server) is read as it stands, not as the Activate's motion
        m.script_activates_two_state(GATE, 0);
        m.quest_vars.insert((GATE, "::isopen_var".to_string()), 0.0);
        assert_eq!(m.open_state(GATE), 3);
        // a door reads its own state (the ledger's, a script's SetOpen), as the conditions' GetOpenState does
        m.ledger_door(DOOR, Some(true));
        assert_eq!(m.open_state(DOOR), 1);
    }

    #[test]
    fn placed_two_state_beats_inherited_script_even_when_listed_second() {
        // Helgen 01e6d426: the inherited default script precedes the placed one.
        // The bridge starts raised. Its single use must LOWER it on every screen.
        let mut m = Model::default();
        let lines = "R 000945B8 00042EC6 0005DE24 -3954 -5684 -1238 0 0 2.65
R 000A1CB3 00042EC6 00016BE0 0 0 0 0 0 0
S 00042EC6 default2StateActivator
P 00042EC6 default2StateActivator isOpen bool 0
S 000945B8 default2StateActivator
S 000945B8 dunCGdefault2StateActivator
P 000945B8 dunCGdefault2StateActivator doOnce bool 1
P 000945B8 dunCGdefault2StateActivator isOpen bool 1";
        Model::parse_world_lines(&mut m.world, &lines.lines().map(str::to_owned).collect::<Vec<_>>());
        assert_eq!(m.two_state_start(0xA1CB3), Some(false), "same base, no override");
        assert_eq!(m.two_state_source_with(0x945B8, false).map(|(_, open)| open), Some(false), "old script order");
        assert_eq!(m.two_state_start(0x945B8), Some(true));
        assert_eq!(m.script_activates_two_state(0x945B8, 0x945B9), Some(false));
        assert_eq!(m.script_activates_two_state(0x945B8, 0x945B9), Some(false));
        assert_eq!(m.act2_flips, vec![(0x945B8, false, 0x945B9)]);
    }

    #[test]
    fn a_do_once_two_state_activator_flips_once() {
        let mut m = Model::default();
        m.world.scripts.insert(GATE, vec!["default2StateActivator".into()]);
        let mut props = BTreeMap::new();
        props.insert("doonce".to_string(), crate::vm::Value::boolean(true));
        m.world.props.entry(GATE).or_default().insert("default2stateactivator".into(), props);
        assert_eq!(m.script_activates_two_state(GATE, 1), Some(true));
        assert_eq!(m.script_activates_two_state(GATE, 1), Some(true), "state \"done\": no more");
        assert_eq!(m.act2_flips.len(), 1);
    }
}

#[cfg(test)]
mod door_children_tests {
    //! (r737, `SK_DOOR_CHILDREN`) A DOOR among the activate children of the server's own activation moves on the server, as the
    //! engine's TESObjectDOOR::Activate (0x14023DEA0) moves it when the activator is its parent, no actor: the lock is not looked at,
    //! the open/close animation (FUN_140198ad0) toggles it, and nothing moves while its open or close sequence plays. Leg 03 (MQ103
    //! 180): pull bar 000460CA, its hidden door 00045F3C (base 0006F703 DOOR, no script). Before, only the presser's engine moved it.
    //! (r760: SK_DOOR_CHILDREN productionized; its off case, the child hearing OnActivate only, went with the off path.)
    use super::*;

    const CELL: u32 = 0xC1;
    const BAR: u32 = 0x460CA;
    const DOOR: u32 = 0x45F3C;
    const BAR_BASE: u32 = 0x98668;
    const DOOR_BASE: u32 = 0x6F703;

    fn rig() -> (Model, Vm, std::rc::Rc<std::cell::Cell<f64>>) {
        let mut m = Model::default();
        let clock = std::rc::Rc::new(std::cell::Cell::new(10.0));
        m.clock = Some(clock.clone());
        m.activate_children = true;
        Rc::make_mut(&mut m.world.cells).insert(CELL, CellData { interior: true, ..Default::default() });
        for (r, base) in [(BAR, BAR_BASE), (DOOR, DOOR_BASE)] {
            Rc::make_mut(&mut m.world.refs).insert(r, Ref { base, cell: CELL, ..Default::default() });
        }
        let types = Rc::make_mut(&mut m.world.types);
        types.insert(BAR_BASE, "ACTI".into());
        types.insert(DOOR_BASE, "DOOR".into());
        m.world.activate_parents.insert(DOOR, vec![BAR]);
        m.placed_doors.insert(DOOR, 0); // (the catalogue's doors file: no open-by-default flag: placed shut)
        (m, Vm::new(Box::new(|_: &str| None)), clock)
    }

    /// The `ObjectReference.SetOpen` commands made on `r` since the last call (their argument), taken.
    fn set_opens(m: &mut Model, r: u32) -> Vec<bool> {
        std::mem::take(&mut m.commands).iter().filter(|c| c.native == "ObjectReference.SetOpen" && c.target == r).map(|c| c.args.first().is_some_and(|v| v.b)).collect()
    }

    #[test]
    fn r737_a_door_child_toggles_on_the_server_as_the_engine_toggles_it() {
        let (mut m, mut vm, clock) = rig();
        assert!(m.server_activates(BAR), "an activator with an activate child: the server runs its activation whole");
        crate::host::activate_ref(&mut m, &mut vm, BAR, PLAYER_REF);
        assert_eq!(set_opens(&mut m, DOOR), vec![true], "the pull opens it: the server's SetOpen (every game's command, the door fact)");
        assert_eq!(m.door_state(DOOR), Some(2), "opening on the server: GetOpenState reads it");
        assert!(m.events.iter().any(|e| e.starts_with(&format!("door {DOOR:08X} opens"))), "{:?}", m.events);
        // pulled again while it swings: the engine's open sequence is playing, nothing moves
        clock.set(10.5);
        crate::host::activate_ref(&mut m, &mut vm, BAR, PLAYER_REF);
        assert!(set_opens(&mut m, DOOR).is_empty(), "nothing while it swings");
        clock.set(10.0 + DOOR_MOVE_S + 0.01);
        assert_eq!(m.door_state(DOOR), Some(1), "open");
        crate::host::activate_ref(&mut m, &mut vm, BAR, PLAYER_REF);
        assert_eq!(set_opens(&mut m, DOOR), vec![false], "pulled again once open: it shuts (a toggle, never only an open)");
        assert_eq!(m.door_state(DOOR), Some(4), "closing");
    }

    #[test]
    fn r737_a_locked_door_child_still_moves_a_blocked_or_disabled_one_does_not() {
        // locked: the engine does not look at the lock when the activator is no actor; the lock is left as it is
        let (mut m, mut vm, _) = rig();
        m.refs.entry(DOOR).or_default().locked = true;
        crate::host::activate_ref(&mut m, &mut vm, BAR, PLAYER_REF);
        assert_eq!(set_opens(&mut m, DOOR), vec![true], "a locked door child opens");
        assert!(m.refs[&DOOR].locked, "still locked");
        // blocked (a script's BlockActivation(true)): the default activation is not done
        let (mut m, mut vm, _) = rig();
        m.activation_blocked.insert(DOOR);
        crate::host::activate_ref(&mut m, &mut vm, BAR, PLAYER_REF);
        assert!(set_opens(&mut m, DOOR).is_empty(), "a blocked door child hears OnActivate only");
        // disabled
        let (mut m, mut vm, _) = rig();
        m.world.initially_disabled.insert(DOOR);
        crate::host::activate_ref(&mut m, &mut vm, BAR, PLAYER_REF);
        assert!(set_opens(&mut m, DOOR).is_empty(), "a disabled door child: nothing");
        // no placed state and no fact: a named miss, never a guess
        let (mut m, mut vm, _) = rig();
        m.placed_doors.clear();
        crate::host::activate_ref(&mut m, &mut vm, BAR, PLAYER_REF);
        assert!(set_opens(&mut m, DOOR).is_empty(), "its state is not known: not moved");
        assert!(m.events.iter().any(|e| e.starts_with(&format!("door {DOOR:08X} not moved"))), "{:?}", m.events);
        // the ledger's door (what every game was told): the toggle starts from it
        let (mut m, mut vm, _) = rig();
        m.ledger_door(DOOR, Some(true));
        crate::host::activate_ref(&mut m, &mut vm, BAR, PLAYER_REF);
        assert_eq!(set_opens(&mut m, DOOR), vec![false], "open in the ledger: the pull shuts it");
    }

}

#[cfg(test)]
mod open_state_condition_tests {
    //! (round 522) GetOpenState (157) in the story's conditions reads the model's one open state (`Model::open_state_known`): the
    //! leg-06 replay held MQ106IntroScene 00032927's phase 6 end ("condition function 157 (GetOpenState) is not served") until a
    //! game reported the inn room's door 000E3A79, which the cell data places shut.
    use super::*;
    use sk_sim::ai::conditions::{list_true, Item, Solution};
    use sk_sim::rng::{stream, Rolls};

    const OPEN_DOOR: u32 = 0xE3A7A;
    const SHUT_DOOR: u32 = 0xE3A79;
    const GATE: u32 = 0x90A05;
    const UNKNOWN: u32 = 0x12345;

    /// GetOpenState (157) of `r` == `want` (the CTDA run on the reference); None: refused (not served)
    fn state_is(m: &mut Model, r: u32, want: f32) -> Option<bool> {
        let mut b = vec![0u8; 32];
        b[4..8].copy_from_slice(&want.to_le_bytes());
        b[8..10].copy_from_slice(&157u16.to_le_bytes());
        b[20..24].copy_from_slice(&2u32.to_le_bytes());
        b[24..28].copy_from_slice(&r.to_le_bytes());
        let it = Item::parse(&b).expect("the CTDA");
        let env = ModelEnv::new(m);
        let sol = Solution { subject: PLAYER_REF, target: 0, quest: 0, package: 0 };
        let mut rolls = Rolls { seed: 1, entity: 1, stream: stream::AI, tick: 0, n: 0 };
        list_true(&[it], &sol, &env, &mut rolls).ok()
    }

    #[test]
    fn get_open_state_serves_open_and_shut_doors_a_story_gate_and_names_an_unknown_ref() {
        let mut m = Model::default();
        m.clock = Some(std::rc::Rc::new(std::cell::Cell::new(10.0)));
        // the cell data's doors (i-*-doors.json): REFR record flags, persistent only (no open-by-default candidate bit)
        m.placed_doors.insert(OPEN_DOOR, 0x400);
        m.placed_doors.insert(SHUT_DOOR, 0x400);
        m.world.scripts.insert(GATE, vec!["default2StateActivator".into()]);
        // an open door: the ledger's fact
        m.ledger_door(OPEN_DOOR, Some(true));
        assert_eq!(m.open_state_known(OPEN_DOOR), Ok(1));
        assert_eq!(state_is(&mut m, OPEN_DOOR, 1.0), Some(true));
        // a shut door no game or script touched: its placed state
        assert_eq!(m.open_state_known(SHUT_DOOR), Ok(3));
        assert_eq!(state_is(&mut m, SHUT_DOOR, 3.0), Some(true), "served from the placed state, not refused");
        // a two-state gate the story opened (its act2 fact / a script's Activate)
        assert_eq!(state_is(&mut m, GATE, 3.0), Some(true), "placed shut");
        m.quest_vars.insert((GATE, "::isopen_var".to_string()), 1.0);
        assert_eq!(state_is(&mut m, GATE, 1.0), Some(true), "opened by the story");
        // a reference the server has no state for: a named miss, refused, never a guess
        assert_eq!(m.open_state_known(UNKNOWN), Err(format!("GetOpenState {UNKNOWN:08X}: no placed state")));
        assert_eq!(state_is(&mut m, UNKNOWN, 3.0), None);
        // the catalogue's text: the door's own flags (after its scale), not its lock's
        let text = r#"{"doors": {"00093BCD": {"locked": true, "lock": {"level": 255, "key": "000990DF", "flags": 0}, "load": false, "scale": 1.0, "flags": 67109888, "story": []}, "000E3A79": {"locked": false, "lock": null, "load": false, "scale": 1.0, "flags": 1024, "story": []}}}"#;
        let mut p = Model::default();
        assert_eq!(p.load_placed_doors(text), 2);
        assert_eq!(p.placed_doors.get(&0x93BCD), Some(&0x0400_0400));
        assert_eq!(p.open_state_known(0xE3A79), Ok(3));
        // (r1121) a door the plugin places open (ONAM): Helgen's tower entrance, flags 0x400 as any persistent reference; the ledger's word first
        assert!(open_by_default(0x10757B) && open_by_default(0x938F9) && !open_by_default(0xAA79F) && !open_by_default(0xA9D96));
        m.placed_doors.insert(0x10757B, 0x400);
        assert_eq!(m.open_state_known(0x10757B), Ok(1));
        m.ledger_door(0x10757B, Some(false));
        assert_eq!(m.open_state_known(0x10757B), Ok(3));
        // a door whose record carries an open-by-default candidate bit: not decoded, so a named miss too
        m.placed_doors.insert(0xD0D, 0x0400_0400);
        assert!(m.open_state_known(0xD0D).is_err());
    }
}

#[cfg(test)]
mod arrive_editor_tests {
    //! r588: a story-moved actor's own package walk that ends at its editor location (a "near editor location" package, no reference
    //! to MoveTo; leg 07's MQ201Party guests after the party's stop) is told to every game with MoveToMyEditorLocation.
    use super::*;

    #[test]
    fn a_walk_home_to_the_editor_location_is_told_to_every_game() {
        let mut m = Model::default();
        let mut cells = BTreeMap::new();
        cells.insert(0x16A07, CellData { location: 0, world: 0, interior: true, grid: None, persistent: false });
        m.world.cells = std::rc::Rc::new(cells);
        assert!(!m.arrive_editor(0x198B6, 0x0BAD, [1.0, 2.0, 3.0]), "an unknown space: nothing changes");
        assert!(m.commands.is_empty(), "and nothing is sent");
        assert!(m.arrive_editor(0x198B6, 0x16A07, [-7.0, -384.0, 4.0]));
        assert_eq!(m.ref_place(0x198B6), Some((0x16A07, [-7.0, -384.0, 4.0])), "the server has it at home");
        assert_eq!(m.commands.len(), 1);
        let c = &m.commands[0];
        assert_eq!((c.native.as_str(), c.target, c.args.len()), ("ObjectReference.MoveToMyEditorLocation", 0x198B6, 0), "every game runs the story's own command");
    }
}

#[cfg(test)]
mod alias_factions_by_ref_tests {
    use super::*;

    /// (r711) `alias_factions_by_ref` is `alias_factions_of` for every reference: the same factions, in the same (ascending) order, none
    /// for a reference no running alias holds, none at all with the alias factions off. Factions with several aliases, one reference in
    /// two factions and twice in one, a quest that is not running, an alias nothing fills.
    #[test]
    fn r711_alias_factions_by_ref_is_alias_factions_of_for_every_reference() {
        let mut m = Model::default();
        m.alias_factions_on = true;
        let n = m.load_alias_factions(
            "AF 00000A01 1 0000F003\nAF 00000A01 2 0000F001\nAF 00000A02 1 0000F001\nAF 00000A02 3 0000F002\nAF 00000A03 1 0000F002\n\
             AF 00000A01 4 0000F003\nAF 00000A02 5 0000F004\n",
        );
        assert_eq!(n, 7);
        for (q, running, fills) in [
            (0xA01u32, true, vec![(1, 0x100u32), (2, 0x100), (4, 0x100)]),
            (0xA02, true, vec![(1, 0x200), (3, 0x100)]),
            (0xA03, false, vec![(1, 0x300)]),
        ] {
            let s = m.quests.entry(q).or_default();
            s.running = running;
            s.fills.extend(fills);
        }
        let by_ref = m.alias_factions_by_ref();
        for r in [0u32, 0x100, 0x200, 0x300, 0x400] {
            assert_eq!(by_ref.get(&r).cloned().unwrap_or_default(), m.alias_factions_of(r), "reference {r:08X}");
        }
        assert_eq!(by_ref.get(&0x100), Some(&vec![0xF001, 0xF002, 0xF003]), "two factions' aliases and one faction's two: each once, ascending");
        assert_eq!(by_ref.get(&0x200), Some(&vec![0xF001]));
        assert!(!by_ref.contains_key(&0x300) && !by_ref.contains_key(&0), "a stopped quest's alias, and no reference, give none");
        m.alias_factions_on = false;
        assert!(m.alias_factions_by_ref().is_empty() && m.alias_factions_of(0x100).is_empty(), "off: none");
    }
}

#[cfg(test)]
mod created_marker_tests {
    use super::*;

    #[test]
    fn created_marker_is_known_before_its_first_read() {
        let mut m = Model::default();
        m.created_place = true;
        let (q, actor) = (0xA01, 0xFD00_0001);
        m.quests.entry(q).or_default().running = true;
        m.created.insert(actor, Created { base: 7, at: 0, quest: q, at_alias: 2 });
        for r in [10, 11] {
            m.ref_cell.insert(r, r);
            m.ref_pos.insert(r, [r as f32; 3]);
        }
        assert_eq!(m.ref_place(actor), None, "an unknown marker stays unknown");
        m.bindings.entry(q).or_default().forced_refs.insert(2, 10);
        m.created_place = false;
        assert_eq!(m.created_place(actor), None);
        m.created_place = true;
        assert_eq!(m.ref_place(actor), Some((10, [10.; 3])));
        let b = m.bindings.get_mut(&q).unwrap();
        b.forced_refs.remove(&2);
        b.unique_actors.insert(2, 6);
        m.placed_by_base.insert(6, 11);
        assert_eq!(m.ref_place(actor), Some((11, [11.; 3])));
        assert!(m.quests[&q].fills.is_empty(), "looking up a place never fills an alias");
        m.quests.get_mut(&q).unwrap().fills.insert(2, 0);
        assert_eq!(m.ref_place(actor), None, "a cleared marker stays clear");
        m.quests.get_mut(&q).unwrap().fills.insert(2, 10);
        assert_eq!(m.ref_place(actor), Some((10, [10.; 3])));
        m.ref_pos.insert(actor, [15.; 3]);
        m.ref_cell.insert(actor, 19);
        assert_eq!(m.ref_place(actor), Some((19, [15.; 3])));
    }
}
