//! The server's deterministic world sim for a region (docs/design/replication.md; the first region is the Sleeping
//! Giant Inn, cell 0x133C6). The server is the only authority: it runs sk-sim, the same crate the plugin links for
//! local prediction, and every game renders what it says.
//!
//! Per entity, the server decides "server-driven" or "legacy" (replication.md §6). An NPC is server-driven when the
//! sim can decide its active package from the game's data (packages.rs: the export, the schedule; an NPC whose choice
//! hangs on package conditions stays legacy until the condition engine is wired in). What a package's procedure does
//! (sandbox, sleep, eat) is the engine's code, decompiled in docs/re/AI.md; until each procedure lands, the NPC HOLDS
//! its placed position and heading (the user's rule, 2026-11-02: static where not decompiled, never invented).
//! `--sim-drive FORM,..` forces entities to server-driven (headless tests, and the room door in its gym scene).
//!
//! For a server-driven NPC: the server is its owner (`SERVER_OWNER`), client reports of it are dropped, every game is
//! told it is a puppet (`shieldkin.npc server`, on join, on entering the region, and to a game still reporting it),
//! and the server sends its kNpcBatch.
//!
//! The sim protocol rides ModEvents in `shieldkin.sim` (no protocol bump):
//! - game -> server `hello <SIM_HASH hex>`: answered `refused <server hash> <why>` (and the game disconnected) on a
//!   mismatch, else `ok <entity> <tick> <world id> <player id>`, `snap <state hex>` (the region's state) and
//!   `driven <form>..` (the entities the server drives: the only ones a game predicts and shows through the sim);
//! - game -> server `in <input hex>`: one of its own player's inputs (Activate, Swing), stamped with the tick it was
//!   sampled for. The server re-stamps it (Sequencer: that tick if still ahead, else now; a global seq), forces the
//!   client and entity to the sender's, and relays it;
//! - server -> games `relay <input hex> <from player id> <client local id>`: every stamped input of the region, the
//!   server's own `Place` inputs (players' poses from their pose stream, 18 Hz) included, so each game's predictor
//!   converges on the server's state exactly;
//! - server -> games `hash <tick> <hash>`: the region's state hash, 3 times a second (the desync detector).
//!
//! The body stream rides ModEvents in `shieldkin.body` (sk-sim bodies.rs has the format and the delivery kinds): the
//! region's ragdolls and moving loose items, `pose` 18 times a second on the unreliable world channel, `rest`, `end`,
//! and on hello and on entering the region `skel` and `sync`, reliable. Every game renders those poses (BRAWL's
//! driven bodies, client/src/BrawlBodies.cpp); `--sim-body-log` prints what was sent (the simbody suite's reference).

use sk_sim::features::players;
use sk_sim::features::zones;
use sk_sim::features::ragdoll;
use sk_sim::features::combat;
use sk_sim::bodies::{self, Streamer};
use sk_sim::input::{EventKind, Input, InputKind, SERVER};
use sk_sim::ragdoll::Skeletons;
use sk_sim::brain::{self as aibrain, Brain as AiBrain, Clock};
use sk_sim::packages::Packages;
use sk_sim::worlddata::{CondWorld, WorldData};
use sk_sim::npz::{find_cell, CellCollision, INN_SITE};
use sk_sim::phys::CellWorld;
use sk_sim::replay::Sequencer;
use sk_sim::sim::step;
use sk_sim::state::{flag, Entity, EntityId, Kind, State, Tick, Vec3};
use sk_sim::{Brain, NoBrain, Open, World, TICK_HZ};
use std::collections::BTreeMap;

pub const NS: &str = "shieldkin.sim";
/// The owner id of a server-driven NPC in the server's ownership table (no game has this id).
pub const SERVER_OWNER: u16 = 0xFFFE;
pub const INN_CELL: u32 = 0x0001_33C6;

/// (mq-run round 278) The thread-safe parts of an interior region (`Region::interior_parts`): built off the tick thread.
pub struct InteriorParts {
    pub cell: u32,
    pub world_data: WorldData,
    pub region: aibrain::Region,
    pub collision: Option<CellCollision>,
    pub nav: Option<sk_sim::nav::sknav::NavData>,
    pub notes: Vec<String>,
    /// (mq-run round 369c) the NPCs placed in the cell: (reference, base, placed position, disabled as placed), ascending
    pub residents: Vec<(u32, u32, [f32; 3], bool)>,
    /// (round 369c) the residents' bases' package lists and packages, parsed here (off the tick thread) from the same packages.txt:
    /// exactly what `prepare_procedure` would parse for each base when first asked (a whole pass of the text a base, on the tick)
    pub packages: Option<Packages>,
    /// (r763, `SK_BACKGROUND_BUILDS`) the cell's collision world, built here (`interior_parts_world`) as `from_interior_parts` builds it
    /// from `collision` (the cell's statics, the navmesh floor): None, the tick's half builds it
    pub world: Option<CellWorld>,
}
/// The doors a story run's inn sim drives (main.rs --inn-npc-doors, and the leg replay since mq-run round 154): the room Delphine
/// leads the party to in MQ106 (000E3A79, round 50) and the wardrobe's secret door pair (00093BCD locked with key 000990DF, its twin
/// 00093BDB; round 64).
pub const INN_DELPHINE_DOORS: [u32; 3] = [0x000E_3A79, 0x0009_3BCD, 0x0009_3BDB];
pub const ORGNAR: u32 = 0x0001_3486;
/// round 37: --sim-strike's `rDEG` bearing (relative to the NPC's heading at the blow) is kept as DEG + this
pub const REL_BEARING: f32 = 10000.0;
pub const DELPHINE: u32 = 0x0001_3485;
/// the room door beside the front (the front door 0x13419 is a load door: activating it loads Riverwood)
pub const ROOM_DOOR: u32 = 0x000E_3A7B;
/// kNpcBatch's flag bits (net/include/sk/net/Protocol.h)
const NPC_DEAD: u8 = 1;
/// kNpcBatch message id (Protocol.h MsgType::kNpcBatch)
const MSG_NPC_BATCH: u16 = 12;

const PLAYER_ENTITY_BASE: EntityId = 1000;

/// Messages for the server to send.
#[derive(Debug, Clone)]
pub enum Out {
    /// a ModEvent payload (`shieldkin.sim <name> <payload>`) to every sim-joined game in the region
    Relay(String, String),
    /// a ModEvent to one game
    ToGame(u16, String, String),
    /// a kNpcBatch to every game in the region (unreliable world channel)
    Batch(Vec<u8>),
    /// refuse a game's sim (SIM_HASH mismatch): tell it and disconnect it
    Refuse(u16, String),
    /// a body-stream message (kBody, sk-sim bodies.rs) to every game in the region; `reliable` false = the unreliable
    /// world channel (the pose stream)
    Body(Vec<u8>, bool),
    /// a body-stream message to one game (reliable)
    BodyTo(u16, Vec<u8>),
    /// a server-driven NPC's own state changed in the sim: a state-pipeline fact the server writes with the authority's cause
    /// (statepipe.rs `set_authority`; the existing classes, no new wire): (class, NPC form, value). `furn`: the furniture
    /// it uses (0: none); `equip`: its right hand (0: empty)
    Fact(&'static str, u32, i32),
    /// (r871) a visible effect of the region's AI (sk-sim present.rs): every game in the region (present.rs, `ShieldKin.Show`)
    Show(sk_sim::present::Show),
}

pub struct Region {
    /// (r611) this region is the story actors' index (storyactors `Procedures`: the world index with no positions, no cell of its own):
    /// a Patrol's route is judged by the export's records (`patrol_route_in_export`), not placed here (`SK_PROC_PATROL_INDEX`)
    pub route_index: bool,
    /// (main.rs, the slow vote hold: pause.rs) a player's Activate, Swing, Attack, Cast and Shout are refused, not queued; Move and
    /// Block go on
    pub refuse_actions: bool,
    pub cell: u32,
    pub state: State,
    pub(crate) world: Box<dyn World>,
    brain: Box<dyn Brain>,
    seq: Sequencer,
    pending: BTreeMap<(Tick, u64), Input>,
    /// server-driven forms (NPCs and doors) and their entity ids
    pub(crate) driven: BTreeMap<u32, EntityId>,
    /// why each known NPC is not server-driven (coverage report)
    pub legacy: BTreeMap<u32, String>,
    /// (r534) the actors the world held over a void (a hole in the collision data), once each, in order: the census reads it
    pub void_holds: Vec<u32>,
    /// games that said hello with a matching SIM_HASH: player id -> sim entity
    players: BTreeMap<u16, EntityId>,
    /// latest pose from each game's pose stream (space, position)
    poses: BTreeMap<u16, (u32, [f32; 3])>,
    /// the reported position each player was last placed at (a report that has not moved is not placed again)
    placed: BTreeMap<EntityId, [f32; 3]>,
    ticks: Tick,
    /// (r817, 12-17) its clock was started at the server's present (`start_clock_at`, interiors.rs `SK_REGION_CLOCK_NOW`)
    clock_set: bool,
    pub batches_sent: u64,
    /// (r1086, SK_PLACE_AT_STAMP) its NPCs a tick before the next batch: the batch carries their places at its stamp's own instant
    pub at_stamp: crate::stampplace::AtStamp,
    pub inputs_relayed: u64,
    pub refused: u64,
    packages: Packages,
    /// every package's PKDT interrupt flags (packages.txt's `iflags=`): what GetAllowWorldInteractions reads of the package
    /// an NPC runs
    package_flags: BTreeMap<u32, sk_sim::ai::conditions::RunningPackage>,
    /// NPC reference -> its base (the package lists are on the base)
    bases: BTreeMap<u32, u32>,
    /// the game hour (the world clock, --world-clock), when the server has one
    pub hour: Option<f64>,
    active: BTreeMap<EntityId, u32>,
    /// the decompiled package procedures (sk-sim brain.rs over ai/): decisions become server inputs
    ai: AiBrain,
    pub(crate) region: aibrain::Region,
    /// the body stream: what moved, rested and ended since the last tick
    streamer: Streamer,
    skels: std::sync::Arc<Skeletons>,
    /// headless tests (--sim-knock SECS:FORM, --sim-toss SECS[:FORM]): server inputs at a time
    /// (seconds, form, games, from, force): knock the NPC down that many seconds after this many games have said hello (0: after
    /// the server started), PushActorAway with `force` from 100 units away at bearing `from` (degrees, 0 north, 90 east)
    pub knocks: Vec<(f64, u32, usize, f32, f32)>,
    /// --sim-strike: (seconds, form, games, gauntlet case id, the push's bearing in degrees)
    pub strikes: Vec<(f64, u32, usize, u32, Option<f32>)>,
    /// --sim-roll-ref REF:BASE: the real placed refs a gauntlet roll case rolls, in order (each case takes the next):
    /// the ref's own id is the rolled body's entity, so every game moves and draws that very barrel
    pub roll_refs: Vec<(u32, u32)>,
    /// --sim-scale FORM:S: a reference's scale as a game's `setscale` sets it (a scene's scaled NPC); the actor's scale is
    /// its race's height x its NPC's height x this (set with `set_ref_scales`)
    pub ref_scales: BTreeMap<u32, f32>,
    /// (seconds, form, games): an NPC held by --sim-hold goes about its package then (--sim-release: a scene's NPC acts where every game can see it, not before they are in the cell)
    pub releases: Vec<(f64, u32, usize)>,
    /// when the region first had n sim-joined games (seconds of sim time)
    reached: BTreeMap<usize, f64>,
    pub tosses: Vec<(f64, u32)>,
    /// headless tests (--sim-fighter WHO:PRESET): a combat loadout (sk_sim::combat::presets) the server gives a
    /// server-driven NPC (WHO = its form, hex) or every player that joins (WHO = player), once per entity
    pub fighters: Vec<(String, String)>,
    armed: std::collections::BTreeSet<EntityId>,
    /// A protected story NPC with no loadout is kept too (`sync_kept`, mq-run round 122). SK_KEEP_UNARMED=0: off.
    kept_unarmed: bool,
    /// (round 451, the tenet) The NPCs' combat decisions are stamped the games' reaction lead ahead (`react_lead`) and relayed at
    /// once, so a striker's prediction already has the guard its target raised inside the wind-up. SK_NPC_REACT_LEAD=0: off (the
    /// next tick, as before; the striker's blow is then played unblocked and corrected by its settled line).
    pub react_lead_on: bool,
    /// each game's round trip in ms (the transport's, `set_rtt`; the host caps it at its lag threshold)
    rtts: BTreeMap<u16, u32>,
    /// (mq-run round 125, `SK_BLOW_SEEN`, default on) a player's Attack/Swing at a server-driven NPC that is no foe of the party
    /// waits for that player's game to report its own engine struck it (`blow_seen`): held here by (player, target) with the tick
    /// it came, its input and its local id; and the engine strikes reported before their swing, by (player, target) and tick.
    pub blow_seen_rule: bool,
    /// (r1138, doorpress.rs, SK_DOOR_ONE_USE) one use of a driven door is one change
    pub door_press: crate::doorpress::DoorPress,
    held_blows: BTreeMap<(u16, EntityId), (Tick, Tick, InputKind, u64)>,
    seen_blows: BTreeMap<(u16, EntityId), Tick>,
    /// each game's reported player gear (`pfighter`) and skills (pstate's `s=`), and the loadout catalog
    gear: BTreeMap<u16, sk_sim::combat::loadout::PlayerGear>,
    skills: BTreeMap<u16, [f32; 18]>,
    /// each game's player's race and sex, as pstate reports them
    body_of: BTreeMap<u16, (u32, bool)>,
    loadout: Option<&'static sk_sim::combat::loadout::Catalog<'static>>,
    /// the NPCs' combat (sk_sim::ai::fight): every server-driven NPC with a loadout is enlisted; hit, it fights back, and
    /// its decisions (Move, Attack, Block, Cast) are server inputs every game applies
    combat: sk_sim::ai::fight::Runtime,
    /// what each enlisted NPC was last doing in combat (target, fleeing), for the log
    combat_seen: BTreeMap<EntityId, (Option<EntityId>, bool)>,
    /// --sim-body-log: print every body sent (entity, tick, digest)
    pub body_log: bool,
    /// --sim-body-log: a body's place logged every half second from its stream's end until this tick (the get-up's place on
    /// the server against each game's hand-back, docs/design/ragdoll.md "Blend and sync, round 8")
    place_watch: BTreeMap<EntityId, Tick>,
    /// round 39: the bodies recovering last tick (a lost recovery is logged: the caption's outcome, not the strike's forecast)
    recovering: std::collections::BTreeSet<EntityId>,
    pub bodies_sent: u64,
    tossed: u32,
    /// the facts last given out per (class, NPC form) (`Out::Fact`): only a change is news
    told_facts: BTreeMap<(&'static str, u32), i32>,
    /// world.txt's facts the package conditions read, and the quest stages (the server's ledger)
    world_data: WorldData,
    /// detection.txt's data for the inn (auto-calc stats, the cell's lighting, its imagespace)
    detect_data: DetectData,
    /// the navmesh (riverwood.sknav: the inn's and Riverwood's), for Travel's paths
    nav: Option<sk_sim::nav::sknav::NavData>,
    pub stages: BTreeMap<u32, u16>,
    /// each driven NPC's quest-alias packages (form -> the stacks of the running quests' aliases that hold it, in order:
    /// story.rs `alias_packages`), set by the server from its story; the selection takes the first valid one before the NPC's
    /// own lists (sk-sim packages.rs `select_engine_alias`, SE 36404)
    pub alias_packages: BTreeMap<u32, Vec<u32>>,
    /// the server flag (--no-alias-packages turns it off): alias packages in the selection
    pub alias_packages_on: bool,
    /// (r628b) a placed reference's space when it is not the region's (`place_ref`: a package's Location through a load door)
    ref_space: BTreeMap<u32, u32>,
    /// (r852) the game's load doors and the navmesh's names of the worldspaces (`set_load_doors`), for a Location in another cell
    load_doors: std::sync::Arc<(BTreeMap<u32, sk_sim::nav::sknav::LoadDoor>, BTreeMap<u32, u32>)>,
    /// (r849) the references `load_exterior_objects` put in `region.objects`
    ext_loaded: Vec<u32>,
    /// (r628b) the driven actors whose Travel reached a load door this tick: (form, door) (`take_door_crossings`)
    door_crossings: Vec<(u32, u32)>,
    /// (r964, `SK_SERVER_DOORS`) the swinging doors of its cells (regiondoors.rs)
    pub doors: crate::regiondoors::Doors,
    /// (r970, SK_SERVER_GATES) its portcullises, bridges and script-disabled references (regiongates.rs)
    pub(crate) gates: crate::regiongates::Gates,
    /// (r850) the actors with a seat their packages name placed here (`place_seat`)
    placed_seats: std::collections::BTreeSet<u32>,
    /// (r915, `takeover_state_on`) the server's seat of each actor about to be taken (form -> furniture; the caller's, from the
    /// server's ledger): `adopt` starts it there. `takeover_state`: the switch, read once (a test turns it off on its own region).
    pub takeover_seats: BTreeMap<u32, u32>,
    pub takeover_state: bool,
    /// (r915) actors `adopt` started in their furniture, until their first package is put on (`put_on` keeps them in it)
    seated_start: BTreeMap<EntityId, (u32, Vec3)>,
    /// (r1028) the actors its load put in their furniture (actor, furniture): no walk's arrival (story.rs `SeatBy::Loaded`)
    pub seats_loaded: Vec<(u32, u32)>,
    /// (r983, `load_pose_on`) A driven actor in furniture that hangs over the navmesh: (the furniture, the floor under its marker), where
    /// it stands once it gets out (`land_the_woken`)
    hung: BTreeMap<EntityId, (u32, Vec3)>,
    /// alias packages already looked up in packages.txt (each once)
    alias_parsed: std::collections::BTreeSet<u32>,
    /// NPCs a scene's package action holds (form -> the scene's package): their own package selection waits
    scene_held: BTreeMap<u32, u32>,
    /// packages.txt (a scene's package actions name packages outside the NPCs' own lists: parsed on demand)
    packages_text: Option<std::rc::Rc<String>>,
    /// this advance's script-facing sim events (activations, trigger volumes) in event order, for the story
    /// (main.rs: Story::deliver); taken with `take_events`
    script_events: Vec<sk_sim::input::Event>,
    /// the sim's NPCs' package begins, completions and changes (form, package, when) in order, for the packages' fragments
    /// (main.rs: Story::package_event); taken with `take_package_events`
    package_events: Vec<(u32, u32, crate::papyrus::model::PackageWhen)>,
    /// NPCs whose current package has completed (its End told once); cleared when the NPC is put on a package
    package_ended: std::collections::BTreeSet<EntityId>,
    /// the sim tick the story's script variables were last handed over (`set_vm_vars`)
    vm_vars_tick: Tick,
    /// (r851) the packages' conditions (`package_items`) and how many packages they were read from
    cond_items: Vec<(u32, sk_sim::ai::conditions::Item)>,
    cond_items_of: usize,
    /// (r1136, storyactors.rs `SK_PROC_OWN_FACTS`) the packages the next decision may pick: the facts are asked for theirs alone (None: for every
    /// package this region has read)
    facts_for: Option<std::collections::BTreeSet<u32>>,
    /// (r851) the forms the packages' object-id targets name
    find_ids: std::collections::BTreeSet<u32>,
    /// story NPCs the sim does not drive: (their alias package now, whether its End was told) (`note_away_package`); and the tick
    /// they were last looked at
    away_runs: BTreeMap<u32, (u32, bool)>,
    /// (`alias_walks`) the story actors no game reports and the sim does not run, on their alias's Travel: actor -> the walk
    alias_walks: BTreeMap<u32, AliasWalk>,
    /// (bench irileth-walk-end, walkbody.rs `SK_WALK_BY_BODY`) the bodies the interiors' regions have of those actors, told before each
    /// `alias_walks` (interiors.rs `walk_bodies`); the walks that are their bodies'; and the actors those regions must let go (`take_let_go`)
    pub walk_bodies: BTreeMap<u32, crate::walkbody::Body>,
    /// (r1137, SK_ESCORT_BY_BODY) where the interiors' regions have the bodies of the escorts they run (interiors.rs `escorting`), told with them
    pub escort_bodies: BTreeMap<u32, (u32, [f32; 3])>,
    by_body: BTreeMap<u32, crate::walkbody::ByBody>,
    body_let_go: std::collections::BTreeSet<u32>,
    /// (server `--no-far-walks` turns it off) an actor no game reports walks its own list's Travel / Sandbox package when no alias
    /// package applies, and a party trip's clock jump moves every such walk on (`far_walks_jump`)
    pub far_walks: bool,
    /// (`away_packages`' log, once each) the reasons no package was followed for an owner-reported actor
    away_why: std::collections::BTreeSet<(u32, String)>,
    /// (mq-run round 150) the NPCs this region drives that the story has in another space (`alias_walks`' `away`: a far walk, a leaving
    /// walk, the story's own MoveTo): their place is the story's, never this region's entity (`server_places`)
    away_driven: std::collections::BTreeSet<u32>,
    /// (mq-run round 151, `SK_AWAY_HANDOVER`) the NPCs this region drove that the story took to another space: out of the region's sim
    /// (`release`: not stepped, not in its batches, not its scene packages' actor) with their full state, until the story has them back
    /// in the region's cell (`adopt` at the story's place). One of each actor: never removed from the game, only from this sim's books.
    handed: BTreeMap<u32, (Entity, u32, u32)>,
    /// (mq-run round 158) where the story had each handed NPC when it was handed over: a take-back with the story's place unchanged
    /// since (the story never moved it) resumes at the entity's own spot, not at a stale story place (her editor spot)
    handed_from: BTreeMap<u32, (u32, [f32; 3])>,
    /// (mq-run round 158) hand-overs so far, per NPC (`handovers`): leg 6 flapped once a second
    handed_count: BTreeMap<u32, u32>,
    /// (mq-run round 158) handed NPCs no running quest's alias holds any more, walked home by their own packages (said once each)
    handed_orphans: std::collections::BTreeSet<u32>,
    /// (r584) `alias_walks`' moved set at its last run (`moved_away`): story-moved actors its own packages walk (said once each)
    moved_walkers: std::collections::BTreeSet<u32>,
    /// (r584) the bases `ensure_own_list` has looked up
    own_lists_tried: std::collections::BTreeSet<u32>,
    /// (mq-run round 169) the actors a playing scene held at the last `alias_walks` (`held_by_scenes`): no alias rule moves them,
    /// and a party trip's clock jump does not move their alias walks on (`far_walks_jump`)
    scene_hold: std::collections::BTreeSet<u32>,
    /// (round 464, `SK_SEAT_KEEP`, default on; 0 off) a re-put on the Sandbox the brain already runs keeps the NPC's activity (its
    /// seat): no out-of-activity, no furn X -> 0 -> X blip (`put_on`)
    pub(crate) seat_keep: bool,
    /// (round 526) actors whose package conditions are about to be decided beyond the region's own (`driven`, `bases`): storyactors'
    /// `Procedures` names the actor it asks about, so GetInFaction / GetFactionRank on the subject has its rank wanted (`vm_var_wants`)
    pub cond_subjects: std::collections::BTreeSet<u32>,
    away_tick: Tick,
    /// the tick each game was last sent the region again on its own `resync` (at most one a second per game)
    resynced: BTreeMap<u16, Tick>,
    /// a scene package whose Place to Travel is a reference alias (PLDT type 8: MQ203DelphineRiverwoodSceneHoldPosition 00037BE0, loc=8,34):
    /// the reference the scene's quest has in that alias when the scene put the actor on it (SceneHost::start; `travel_location`)
    pub alias_dest: BTreeMap<u32, (u32, [f32; 3])>,
    /// (mq-run round 196) the playing scene's decision of its package conditions that read a quest alias (package -> they hold),
    /// made in the scene's quest on the story's model (scenes.rs `decide_conds`) for the action being started; `scene_package` reads
    /// it in place of its own check (which has no quest: a run-on-alias subject read as none). Cleared when the action has started.
    pub scene_decided: BTreeMap<u32, bool>,
    /// (mq-run round 67, leg 9's MQ203 30; server `--no-travel-retry` turns it off) a scene's Travel to a reference alias is resolved
    /// again whenever the scene's quest's fill changes: one that did not resolve when the NPC was put on it starts once it does (the
    /// engine's Travel leaf re-starts while its Location is not valid, docs/re/AI.md 7.4 Func12), and one walking to an actor re-paths
    /// when that actor is more than fAIMoveDistanceToRecalcTravelToActor (100) from where it walks (AI.md 7)
    pub travel_retry: bool,
    /// (mq-run round 90) a scene package whose Place to Travel is a reference alias: the reference the quest has in it, in whatever space
    /// (`alias_dest` keeps only the sim's own space): the away walk of `travel` goes to it
    pub alias_ref: BTreeMap<u32, u32>,
    /// (r716) a package's quest alias (a Location input of PLDT type 8, a SingleRef input of target type 4) -> the reference the
    /// package's quest has in it (`Interiors::hand_story`, from the story's fills): `package_spec` resolves those inputs with it
    pub pkg_alias_refs: BTreeMap<(u32, i32), u32>,
    /// (mq-run round 90; server `--no-alias-walks-away` turns it off) a scene's Travel to a reference alias by an actor away from the sim
    /// walks to the alias's reference and arrives there (scenes.rs `Away`), as a Travel to a reference (PLDT 0) does. Before, it was
    /// `hold`'s 6 s stand-in with the actor left where it was: MQ203RiverwoodScene's Esbern (MQ203EsbernRiverwoodSceneTravelToDelphine
    /// 00037BE1, alias 44 Delphine) stayed outside in Tamriel where the probe's seed had him (batch-1129-0132/897471de), so Delphine's
    /// Travel to him (00037BE0, alias 52) never resolved in the inn and phase 0's IsSceneActionComplete(1) never held: MQ203 30 for good
    pub alias_walks_away: bool,
    /// (r757, `SK_ALIAS_COND_FORMS`) the whole world index (world.txt's every form: storyactors `Procedures`' / the interiors'), from
    /// which the packages parsed after the region was built (alias packages, own lists) get their conditions' forms (`add_cond_forms`),
    /// and the packages already given them
    cond_index: Option<std::sync::Arc<WorldData>>,
    cond_formed: std::collections::BTreeSet<u32>,
    /// NPCs that hold their placed pose whatever their package (--sim-hold: headless tests of other systems)
    pub hold: std::collections::BTreeSet<u32>,
    /// NPCs enlisted in combat even when held (--sim-fight: held on their spot until a fight)
    pub fight: std::collections::BTreeSet<u32>,
    /// per NPC: the last reason its package couldn't be decided (logged once)
    undecided: BTreeMap<u32, String>,
    /// each game's player's state the condition functions read (pstate's ar= / ws= / ek=)
    facts: BTreeMap<u16, crate::papyrus::model::PlayerFacts>,
    clock: bool,
    /// each NPC's own cell (an exterior region's NPCs stand in many: GetInCell reads it); absent: the region's cell
    npc_cell: BTreeMap<u32, u32>,
    /// story NPCs and physical play (storyragdoll.rs): grabbed, knocked and dragged like anyone, never lost or killed by it
    story_guard: crate::storyragdoll::Guard,
    /// (r792, 12-17, `SK_CROSS_WORLD_NPCS`) NPCs whose ForceGreet procedures' sequences the server's forced greets decide (forcegreet.rs:
    /// the tree with every node's conditions, its branches' too, one player at a time; the greeting through talk.rs): this region runs
    /// the rest of their package (`greet_sequence_nodes`: the generic ForceGreet's wait at its NPC Wait Location). streamnpcs.rs puts the
    /// cross-world NPCs it queues here.
    pub greet_decided: std::collections::BTreeSet<u32>,
}

/// (r792, 12-17) The nodes of `tree` that belong to a greeting: each Sequence one of whose children is a `ForceGreet` procedure (the
/// generic ForceGreet 0003C1C4's two sequences, nodes 1 and 4: [Travel to within 4B of the player, ForceGreet]) with its procedure
/// children, and every `ForceGreet` procedure itself (a Stacked parent's other children are the package's own fallbacks:
/// ForceGreetFromSitting's Sit). The region's runner judges a node by its own conditions only, and sk-sim's tree carries none for a branch
/// node: 0003C1C4's Sequence 4 (the player in the trigger location 3E, ...) applied always there, and its Travel 5 [to the player while not
/// within 4B] has no 3E of its own, so run there it would walk the NPC to the player wherever the player is. For an NPC in
/// `Region::greet_decided` these nodes never apply in its region (`node_verdicts`): its Stacked root takes the package's own fallback,
/// 0003C1C4's Travel to the NPC Wait Location 08 (Sandbox there with input 28 on), as the engine's does while no greeting applies; the
/// greeting is the forced greets' (forcegreet.rs: every node's conditions, its branches' too, one player at a time).
pub fn greet_sequence_nodes(tree: &sk_sim::ai::tree::Tree) -> std::collections::BTreeSet<usize> {
    use sk_sim::ai::tree::Node;
    let greets = |i: usize| matches!(tree.nodes.get(i), Some(Node::Procedure { name, .. }) if name == "ForceGreet");
    let mut out = std::collections::BTreeSet::new();
    for (n, node) in tree.nodes.iter().enumerate() {
        let Node::Sequence { children, .. } = node else { continue };
        if children.iter().any(|&c| greets(c)) {
            out.insert(n);
            out.extend(children.iter().copied().filter(|&c| matches!(tree.nodes.get(c), Some(Node::Procedure { .. }))));
        }
    }
    out.extend((0..tree.nodes.len()).filter(|&i| greets(i)));
    out
}

fn hex(b: &[u8]) -> String {
    let mut s = String::with_capacity(b.len() * 2);
    for x in b {
        s.push_str(&format!("{x:02x}"));
    }
    s
}

/// (mq-run round 125) How long a player's swing at a non-foe waits for its game's report of the engine's strike, and how long a
/// strike reported first waits for its swing: one second (a stand-in: the engine's hit comes a hit frame after the swing's start,
/// 0.1-0.5 s, and HitSync tells it the frame after, within its 0.6 s pending window; Coop.cpp).
pub const BLOW_SEEN_TICKS: Tick = TICK_HZ as Tick;

pub fn unhex(s: &str) -> Option<Vec<u8>> {
    if s.len() % 2 != 0 {
        return None;
    }
    (0..s.len()).step_by(2).map(|i| u8::from_str_radix(s.get(i..i + 2)?, 16).ok()).collect()
}

/// kNpcBatch's yaw packing (Protocol.h PackYaw): remainder by 2 pi, scaled to i16.
pub(crate) fn pack_yaw(yaw: f32) -> i16 {
    let tau = 6.283_185_3f32;
    let r = yaw - tau * (yaw / tau).round_ties_even(); // C remainder(): the quotient rounds half to even
    (r / 3.141_592_65 * 32767.0).round() as i16
}

/// Encode a kNpcBatch exactly as Protocol.h's Encode(NpcBatch) does.
pub fn encode_npc_batch(tick45: u32, space: u32, npcs: &[(u32, [f32; 3], f32, u8, u32)]) -> Vec<u8> {
    let mut v = Vec::with_capacity(12 + npcs.len() * 23);
    v.extend(MSG_NPC_BATCH.to_le_bytes());
    v.extend(tick45.to_le_bytes());
    v.extend(space.to_le_bytes());
    v.extend((npcs.len() as u16).to_le_bytes());
    for (form, pos, yaw, flags, furniture) in npcs {
        v.extend(form.to_le_bytes());
        for c in pos {
            v.extend(c.to_le_bytes());
        }
        v.extend(pack_yaw(*yaw).to_le_bytes());
        v.push(*flags);
        v.extend(furniture.to_le_bytes());
    }
    v
}

/// (r1167, 12-30) `SK_LOADOUT_ONCE` (default on; 0: off, as before): the loadout catalog is read once a process whatever `SK_BACKGROUND_BUILDS`
/// says. Off, with the background builds off too, every ask reads both files again and leaks them (`read_loadout_catalog` gives a `'static`), and
/// a story's facts ask for it at each GetItemCount of an NPC, many a tick: r852_a_day (its builds are on the tick) was killed at 30.96 GiB.
pub fn loadout_once_on() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var("SK_LOADOUT_ONCE").map_or(true, |v| v.trim() != "0")) // (r1167, 12-30) default on; 0: off
}

/// The loadout catalog (loadout.txt with detection.txt's records), loaded once for the server's life: players' Stats are
/// built from it. None where this machine has no export (players then fight with what --sim-fighter gives them).
pub fn loadout_catalog() -> Option<&'static sk_sim::combat::loadout::Catalog<'static>> {
    // (r763, SK_BACKGROUND_BUILDS) read and parsed once a process: every region's `inn_full` (each interior, exterior and streamed
    // region) read loadout.txt and detection.txt again on the tick thread (~20 ms on the Mac) and leaked both
    // (r1167, SK_LOADOUT_ONCE) and with the builds on the tick too: it is asked at every GetItemCount question of an NPC (`Story::vm_vars`)
    if loadout_once_on() || crate::interiors::background_builds_on() {
        static ONCE: std::sync::OnceLock<Option<&'static sk_sim::combat::loadout::Catalog<'static>>> = std::sync::OnceLock::new();
        return *ONCE.get_or_init(read_loadout_catalog);
    }
    read_loadout_catalog()
}

/// (r1167) How many times this process has read the loadout catalog: each read is kept for good.
static LOADOUT_READS: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
pub fn loadout_reads() -> u64 {
    LOADOUT_READS.load(std::sync::atomic::Ordering::Relaxed)
}

fn read_loadout_catalog() -> Option<&'static sk_sim::combat::loadout::Catalog<'static>> {
    let lo = std::fs::read_to_string(find_catalog("loadout.txt")?).ok()?;
    let det: &'static str = Box::leak(std::fs::read_to_string(find_catalog("detection.txt")?).ok()?.into_boxed_str());
    LOADOUT_READS.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    match sk_sim::combat::loadout::Catalog::new(&lo, det) {
        Ok(c) => Some(Box::leak(Box::new(c))),
        Err(e) => {
            println!("sim: loadout.txt didn't load ({e}): players' loadouts can't be built");
            None
        }
    }
}

/// (r891) SK_WEAPON_CRIT (default on; =0 off): a player's blow rolls its weapon's critical (WEAP CRDT, loadout v4, and the player's
/// reported CriticalChance); off: no critical, as before r891.
pub fn weapon_crit_on() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var("SK_WEAPON_CRIT").map_or(true, |v| v != "0"))
}

/// `pfighter v1 right=<weapon> left=<weapon or shield> armor=<worn ARMO,..> spells=<SPEL,..> shouts=<SHOU:words,..>
/// hp=<max health> mp=<max magicka> sp=<max stamina> ammo=<AMMO> perks=<PERK,..> srm=<ShoutRecoveryMult>
/// diff=<difficulty 0..5> scale=<the player reference's scale> crit=<CriticalChance AV, r891>` (`r`/`l` and `rs`/`ls`, the hands' spells, are accepted
/// too): forms in hex in the server's load order, 0 for none, `-` for an empty list. Fields may come in any order;
/// unknown ones are skipped (a newer game's); a missing one is 0 / empty (scale 1, srm 1, difficulty 2). Without `hp`
/// the loadout isn't built (the maxima are the player's own level-ups).
pub fn parse_gear(payload: &str) -> Option<sk_sim::combat::loadout::PlayerGear> {
    let mut it = payload.split_whitespace();
    if it.next()? != "pfighter" || it.next()? != "v1" {
        return None;
    }
    let hexf = |v: &str| u32::from_str_radix(v.trim_start_matches("0x"), 16).ok();
    let list = |v: &str| -> Option<Vec<u32>> { if v == "-" { Some(Vec::new()) } else { v.split(',').map(hexf).collect() } };
    let mut g = sk_sim::combat::loadout::PlayerGear { shout_recovery_mult: 1.0, difficulty: 2, scale: 1.0, ..Default::default() };
    for f in it {
        let (k, v) = f.split_once('=')?;
        match k {
            "hp" => g.health = v.parse().ok()?,
            "mp" => g.magicka = v.parse().ok()?,
            "sp" => g.stamina = v.parse().ok()?,
            "r" | "right" => g.right = hexf(v)?,
            "l" | "left" => g.left = hexf(v)?,
            // the known or equipped spells: the hands take the first two the sim ports (an explicit rs / ls wins)
            "spells" => g.spells = list(v)?,
            "rs" => g.right_spell = hexf(v)?,
            "ls" => g.left_spell = hexf(v)?,
            "armor" => g.armor = list(v)?,
            "ammo" => g.ammo = hexf(v)?,
            "perks" => g.perks = list(v)?,
            "shouts" => {
                g.shouts = if v == "-" {
                    Vec::new()
                } else {
                    v.split(',').map(|x| x.split_once(':').and_then(|(f, n)| Some((hexf(f)?, n.parse().ok()?)))).collect::<Option<_>>()?
                }
            }
            "srm" => g.shout_recovery_mult = v.parse().ok()?,
            "diff" => g.difficulty = v.parse().ok()?,
            "scale" => g.scale = v.parse().ok()?,
            // (r891) the player's CriticalChance actor value: the critical's chance with its weapon's CRDT
            "crit" => g.crit_av = v.parse::<f32>().ok().filter(|c| c.is_finite() && (0.0..=1000.0).contains(c))?,
            _ => {}
        }
    }
    Some(g)
}

/// (mq-run round 415) What a player's reported loadout has worn or in hand (GetEquipped's "worn" entries): `armor=` (every worn
/// ARMO), `right=`, `left=`, `ammo=`; an empty hand (0) is nothing.
pub fn worn_of(g: &sk_sim::combat::loadout::PlayerGear) -> Vec<u32> {
    let mut w: Vec<u32> = g.armor.iter().copied().chain([g.right, g.left, g.ammo]).filter(|&f| f != 0).collect();
    w.sort_unstable();
    w.dedup();
    w
}

/// The NPC combat runtime, with the assault rules' data (assault.txt: who reacts, who helps, who flees) where this
/// machine has the export (without it every enlisted NPC hit fights back).
fn fight_runtime() -> sk_sim::ai::fight::Runtime {
    let rt = sk_sim::ai::fight::Runtime::new(0x5eed_f167);
    match assault_catalog() {
        Some(c) => rt.with_assault(c),
        None => rt,
    }
}

/// `Packages::parse(text, bases)`: (r763, `SK_BACKGROUND_BUILDS`) from packages.txt's one parse (sk-sim `ParsedText::packages_for`, the
/// same packages), not three passes of the whole export on the tick for each new base (`prepare_procedure`, `adopt`).
fn base_packages(text: &std::rc::Rc<String>, bases: &[u32]) -> Packages {
    if crate::interiors::background_builds_on() {
        sk_sim::packages::parsed(text).packages_for(bases)
    } else {
        Packages::parse(text, bases)
    }
}

/// (r763, `SK_BACKGROUND_BUILDS`) The regions' per-process constants read now (main.rs: a thread during the server's start), so the first
/// region built in a pass finds them (`loadout_catalog`, `assault_catalog`). Nothing with the switch off.
pub fn warm_region_constants() {
    if crate::interiors::background_builds_on() {
        let _ = loadout_catalog();
        let _ = assault_catalog();
    }
}

/// assault.txt's catalogue (the fights' factions and reactions: read only, shared by every region's combat runtime).
fn assault_catalog() -> Option<std::sync::Arc<sk_sim::ai::assault::Catalog>> {
    let read = || find_catalog("assault.txt").and_then(|p| std::fs::read_to_string(p).ok()).map(|t| std::sync::Arc::new(sk_sim::ai::assault::Catalog::parse(&t)));
    // (r763, SK_BACKGROUND_BUILDS) once a process, not twice a region (`for_space` made two runtimes, each reading and parsing the file)
    if crate::interiors::background_builds_on() {
        static ONCE: std::sync::OnceLock<Option<std::sync::Arc<sk_sim::ai::assault::Catalog>>> = std::sync::OnceLock::new();
        return ONCE.get_or_init(read).clone();
    }
    read()
}

/// (r763, `SK_BACKGROUND_BUILDS`) `sk_sim::packages::running_flags(text)` for packages.txt's text, made once a text on this thread (every
/// region's `for_space` made it again: a pass of the 3.6 MB export, ~13 ms on the Mac). The same map whichever way.
fn running_flags_of(text: &std::rc::Rc<String>) -> BTreeMap<u32, sk_sim::ai::conditions::RunningPackage> {
    if !crate::interiors::background_builds_on() {
        return sk_sim::packages::running_flags(text);
    }
    thread_local! {
        static FLAGS: std::cell::RefCell<Vec<(std::rc::Weak<String>, std::rc::Rc<BTreeMap<u32, sk_sim::ai::conditions::RunningPackage>>)>> = const { std::cell::RefCell::new(Vec::new()) };
    }
    FLAGS.with(|c| {
        let mut c = c.borrow_mut();
        c.retain(|(w, _)| w.strong_count() > 0);
        // (by the text's allocation, as sk-sim `parsed` keys its parse; then an equal text: another copy of the same file)
        if let Some((_, m)) = c.iter().find(|(w, _)| std::ptr::eq(w.as_ptr(), std::rc::Rc::as_ptr(text))) {
            return (**m).clone();
        }
        if let Some(m) = c.iter().find(|(w, _)| w.upgrade().is_some_and(|t| *t == **text)).map(|(_, m)| m.clone()) {
            c.push((std::rc::Rc::downgrade(text), m.clone()));
            return (*m).clone();
        }
        let m = std::rc::Rc::new(sk_sim::packages::running_flags(text));
        c.push((std::rc::Rc::downgrade(text), m.clone()));
        (*m).clone()
    })
}


/// A `-` or comma-separated hex form list (None when one doesn't parse).
fn hex_list(s: &str) -> Option<Vec<u32>> {
    if s == "-" {
        Some(Vec::new())
    } else {
        s.split(',').map(|h| u32::from_str_radix(h, 16).ok()).collect()
    }
}

/// pstate's `cg=<faction>:<total>:<violent>:<non-violent>,..` (`-`: none). None: malformed (not reported).
fn crime_gold(s: &str) -> Option<BTreeMap<u32, [u32; 3]>> {
    if s == "-" {
        return Some(BTreeMap::new());
    }
    s.split(',')
        .map(|e| {
            let v: Vec<&str> = e.split(':').collect();
            match v.as_slice() {
                [f, t, a, b] => Some((u32::from_str_radix(f, 16).ok()?, [t.parse().ok()?, a.parse().ok()?, b.parse().ok()?])),
                _ => None,
            }
        })
        .collect()
}

/// pstate's `mk=<marker>:<flags>,..` (`-`: none shown). None: malformed (not reported).
fn map_markers(s: &str) -> Option<BTreeMap<u32, u8>> {
    if s == "-" {
        return Some(BTreeMap::new());
    }
    s.split(',')
        .map(|e| {
            let (r, f) = e.split_once(':')?;
            Some((u32::from_str_radix(r, 16).ok()?, f.parse().ok()?))
        })
        .collect()
}

/// pstate's `wx=<current>:<flags>:<last>:<flags>:<share>` (forms hex, flags decimal). None: malformed (not reported).
fn sky_state(s: &str) -> Option<sk_sim::ai::conditions::SkyState> {
    let v: Vec<&str> = s.split(':').collect();
    let [c, cf, l, lf, p] = v.as_slice() else { return None };
    let pct: f32 = p.parse().ok().filter(|x: &f32| x.is_finite())?;
    Some(sk_sim::ai::conditions::SkyState { current: u32::from_str_radix(c, 16).ok()?, current_flags: cf.parse().ok()?, last: u32::from_str_radix(l, 16).ok()?, last_flags: lf.parse().ok()?, pct })
}


/// The story facts one package condition names (GetVMQuestVariable / GetVMScriptVariable, GetOpenState, GetInFaction / GetFactionRank,
/// GetActorValue, GetGlobalValue, a global comparison value), as (form, variable) for the story to answer (`Story::vm_vars`).
/// `subjects`: the NPCs a subject-run item asks about. (r618) Shared by the regions' package decisions and the schedule (schedule.rs).
/// (r716) The nodes of `tree` whose conditions are all GetWithinPackageLocation (325): the runner judges them as it runs, from where the
/// actor and the Location's reference are then (runner.rs `Ctx::live_true`); the hand-over walks them as either way (tree.rs `reach_live`).
/// (r757, `SK_ESCORT_LEAF`) and in an escort's tree (one with an Escort procedure: EscortPlayerWhenNear 00069665's Stacked [Escort while
/// GetWithinDistance(input 0B the player, input 0F) == 1, Travel]) GetWithinDistance (639) with its parameters from the package data: the
/// runner judges it from where the party is (every member is the player; the nearest decides). Other templates' 639 nodes (UseWeapon*,
/// KeepDistanceFrom, FollowAndKeepDistance ...) are not judged live: unchanged.
pub fn live_nodes(tree: &sk_sim::ai::tree::Tree) -> BTreeMap<usize, Vec<sk_sim::ai::conditions::Item>> {
    let escort = crate::interiors::escort_leaf_on() && tree.nodes.iter().any(|n| matches!(n, sk_sim::ai::tree::Node::Procedure { name, .. } if name == "Escort"));
    // (r851) a Find's list (an ObjectList input) is the runner's: IsNullPackageData on it, and GetDead on its first object beside one
    let null = |it: &sk_sim::ai::conditions::Item| it.func == 611 && sk_sim::worlddata::story_conditions_on();
    // (r850) and the runner's own carrying state, GetGraphVariableInt (675) "isCarryItem": CarryAndDropItem 00079ABF picks up while it is 0 and
    // puts down while it is 1 (runner.rs `Run::carrying`)
    let carry = |it: &sk_sim::ai::conditions::Item| crate::interiors::story_leaves_on() && it.func == 675 && it.text.as_str().contains("isCarryItem");
    let live = |it: &sk_sim::ai::conditions::Item, all: &[sk_sim::ai::conditions::Item]| {
        carry(it)
            || it.func == 325
            || null(it)
            || (it.func == 46 && it.run_on == 6 && all.iter().any(|o| null(o) && o.p1 as i32 == it.p3 as i32))
            || (escort && it.func == 639 && it.op_flags & sk_sim::ai::conditions::flag::PACKAGE_DATA != 0)
    };
    let mut out = BTreeMap::new();
    for i in 0..tree.nodes.len() {
        let (conditions, items) = (tree.conditions(i), tree.items(i)); // (r852: a branch's too)
        if conditions.is_empty() {
            continue;
        }
        if items.len() == conditions.len() && items.iter().all(|it| live(it, &items)) {
            out.insert(i, items);
        }
    }
    out
}

/// (r851) The nodes whose conditions read a Find's list (611) beside others the server decides at the hand-over (`judge`: each of the given
/// conditions' verdict): live, the others fixed. One that cannot be decided: the node is not live, and its verdict refuses the package.
pub fn mixed_nodes(tree: &sk_sim::ai::tree::Tree, judge: impl Fn(&[String]) -> Vec<Result<bool, String>>) -> BTreeMap<usize, Vec<sk_sim::ai::conditions::Item>> {
    use sk_sim::ai::conditions::{Item, FIXED};
    let mut out = BTreeMap::new();
    for i in 0..tree.nodes.len() {
        let conditions = tree.conditions(i); // (r855: a branch's too, r852: the predator's Stacked of Patrol and Sandbox, 00095F46 node 6)
        let mut items: Vec<Item> = conditions.iter().filter_map(|c| Item::from_export(&[c.as_str()])).collect();
        if items.len() != conditions.len() || !items.iter().any(|it| it.func == 611) || !sk_sim::worlddata::story_conditions_on() {
            continue;
        }
        let lists: Vec<u32> = items.iter().filter(|it| it.func == 611).map(|it| it.p1).collect();
        let fixed: Vec<usize> = (0..items.len()).filter(|&k| items[k].func != 611 && !(items[k].func == 46 && items[k].run_on == 6 && lists.contains(&(items[k].p3 as u32)))).collect();
        if fixed.is_empty() {
            continue; // `live_nodes` has it
        }
        let verdicts = judge(&fixed.iter().map(|&k| conditions[k].clone()).collect::<Vec<_>>());
        if verdicts.len() != fixed.len() || verdicts.iter().any(|v| v.is_err()) {
            continue;
        }
        for (&k, v) in fixed.iter().zip(&verdicts) {
            // (the item's AND / OR flag stays: the list is combined as the engine's)
            items[k] = Item { func: FIXED, p1: (*v == Ok(true)) as u32, ..items[k] };
        }
        out.insert(i, items);
    }
    out
}

/// (r851) `SK_COND_PACKAGE_DATA` (default on; 0: off, only a greeting NPC's nodes read it, r792): a tree node's GetNumericPackageData (612)
/// reads the running package's data for every NPC (`Region::node_verdicts`).
pub fn package_data_on() -> bool {
    match PACKAGE_DATA.load(std::sync::atomic::Ordering::Relaxed) {
        1 => false,
        2 => true,
        _ => std::env::var("SK_COND_PACKAGE_DATA").map_or(true, |v| v != "0"),
    }
}
static PACKAGE_DATA: std::sync::atomic::AtomicU8 = std::sync::atomic::AtomicU8::new(0);
/// (tests) force `package_data_on` (None: the environment's).
pub fn set_package_data(v: Option<bool>) {
    PACKAGE_DATA.store(match v { None => 0, Some(false) => 1, Some(true) => 2 }, std::sync::atomic::Ordering::Relaxed);
}

/// (r851) The condition functions' values `items` (each with its package) read that the story's model answers (worlddata.rs
/// `STORY_FUNCTIONS`), on the references the engine would run them on: the subject (each of `subjects`), a named reference, the
/// subject's linked reference, a package input's reference; with their parameters from the package data where flagged.
pub fn fn_wants(items: &[(u32, sk_sim::ai::conditions::Item)], subjects: &[u32], wd: &WorldData) -> Vec<(u32, String)> {
    use sk_sim::ai::conditions::{flag, PackageValue};
    use sk_sim::worlddata::{fn_var, STORY_FUNCTIONS, STORY_PLAYER_FUNCTIONS, STORY_REFERENCE_FUNCTIONS};
    if !sk_sim::worlddata::story_conditions_on() {
        return Vec::new();
    }
    let mut out = Vec::new();
    for (pkg, c) in items.iter().filter(|(_, c)| (STORY_FUNCTIONS.contains(&c.func) || matches!(c.run_on, 4 | 5 | 6) && STORY_REFERENCE_FUNCTIONS.contains(&c.func) || subject_ref_fn(c, subjects, wd) || c.run_on == 2 && c.reference == 0x14 && STORY_PLAYER_FUNCTIONS.contains(&c.func)) && c.op_flags & (flag::ALIASES | flag::SWAP) == 0) {
        let data = |p: u32, s: u32| match wd.package_links.get(&(*pkg, p as u8)) {
            Some(&kw) => wd.linked_by(s, kw).unwrap_or(0) as u64,
            None => match wd.package_value(*pkg, p as u8) {
                Some(PackageValue::Ref(r)) => r as u64,
                Some(PackageValue::Actor) => s as u64,
                Some(PackageValue::Int(i)) => i as i64 as u64,
                Some(PackageValue::Float(f)) => f as i64 as u64,
                Some(PackageValue::Bool(b)) => b as u64,
                _ => 0,
            },
        };
        let flagged = c.op_flags & flag::PACKAGE_DATA != 0;
        let named = !flagged && c.run_on == 2;
        for &s in if named { &subjects[..subjects.len().min(1)] } else { subjects } {
            let (p1, p2) = if flagged { (data(c.p1, s), if c.func == 650 { 0 } else { data(c.p2, s) }) } else { (c.p1 as u64, c.p2 as u64) };
            let on = match c.run_on {
                0 => s,
                2 => c.reference,
                4 => wd.ref_link.get(&s).copied().unwrap_or(0),
                5 if sk_sim::worlddata::package_alias_conds_on() => wd.alias_fills.get(&(*pkg, c.p3 as i32)).copied().unwrap_or(0), // (r989)
                6 => data(c.p3 as u32, s) as u32,
                _ => continue,
            };
            out.push((on, fn_var(c.func, p1, p2, *pkg)));
        }
    }
    out.retain(|w| w.0 != 0 || w.1.starts_with("fn:56:") || w.1.starts_with("fn:543:"));
    out
}

/// (r859, `SK_SUBJECT_REF_FN`, default on; 0: off) a `STORY_REFERENCE_FUNCTIONS` condition on the subject (run on 0) is the story's to answer
/// for a subject the region's data has no base for (a created actor: the story knows its base, `Model::created`). Before, only a linked
/// or a package's reference asked the story, so MQ201's created escape guards FD00009D / FD00009E (base 000683A5) were refused on
/// GetIsID (a reference's base object) and no server driver ran them on leg 07. `CondWorld::answer` reads the answer only for such a
/// subject, so one with its own base is never asked.
fn subject_ref_fn(c: &sk_sim::ai::conditions::Item, subjects: &[u32], wd: &WorldData) -> bool {
    c.run_on == 0 && sk_sim::worlddata::STORY_REFERENCE_FUNCTIONS.contains(&c.func) && subjects.iter().any(|s| !wd.ref_base.contains_key(s)) && subject_ref_fn_on()
}
/// (r859, 12-19) `SK_SUBJECT_REF_FN` (default on; 0: off): see `subject_ref_fn`.
pub fn subject_ref_fn_on() -> bool {
    std::env::var("SK_SUBJECT_REF_FN").map_or(true, |v| v != "0")
}

/// (r851) `package`'s conditions with its template's and its tree's nodes', each with the package they are read for.
pub fn package_items(pk: &Packages, package: u32) -> Vec<(u32, sk_sim::ai::conditions::Item)> {
    let Some(p) = pk.by_form.get(&package) else { return Vec::new() };
    let mut v: Vec<_> = p.conds.iter().chain(pk.by_form.get(&p.template).into_iter().flat_map(|t| t.conds.iter())).map(|c| (package, *c)).collect();
    if let Some(t) = pk.tree(package) {
        // (r852: a branch's own conditions too, or the story is never asked for the variables they name)
        for i in 0..t.nodes.len() {
            v.extend(t.items(i).into_iter().map(|c| (package, c)));
        }
    }
    v
}

/// (r851) `package`'s target inputs that are the running actor's linked reference (PTDA type 3: `tgt=3,<keyword>,..`), by keyword.
pub fn package_links(pk: &Packages, package: u32) -> Vec<((u32, u8), u32)> {
    let Some(p) = pk.by_form.get(&package) else { return Vec::new() };
    let mut out: BTreeMap<(u32, u8), Option<u32>> = BTreeMap::new();
    for (id, _, val) in p.inputs.iter().chain(pk.by_form.get(&p.template).into_iter().flat_map(|t| t.inputs.iter())) {
        // (the package's own input wins over its template's, whatever its type)
        out.entry((package, *id)).or_insert_with(|| val.strip_prefix("tgt=3,").and_then(|v| u32::from_str_radix(v.split(',').next()?, 16).ok()));
    }
    out.into_iter().filter_map(|(k, v)| Some((k, v?))).collect()
}

/// (r851) The forms `package`'s TargetSelector inputs name by object id (PTDA type 1), its own inputs first, then its template's.
pub fn target_ids(pk: &Packages, package: u32) -> Vec<u32> {
    let Some(p) = pk.by_form.get(&package) else { return Vec::new() };
    let mut seen = std::collections::BTreeSet::new();
    let t = pk.by_form.get(&p.template);
    let inputs = p.inputs.iter().chain(t.into_iter().flat_map(|t| t.inputs.iter()));
    inputs.filter(|(id, ty, _)| ty == "TargetSelector" && seen.insert(*id)).filter_map(|(_, _, v)| u32::from_str_radix(v.strip_prefix("tgt=1,")?.split(',').next()?, 16).ok()).collect()
}

/// (r861) `package`'s target inputs that name the package quest's alias (PTDA type 4: `tgt=4,<alias>,..`), its own first, then its
/// template's (as `package_refs`): read through the story's fill of that alias (`WorldData::package_value`).
pub fn package_alias_targets(pk: &Packages, package: u32) -> Vec<((u32, u8), i32)> {
    let Some(p) = pk.by_form.get(&package) else { return Vec::new() };
    let mut out: BTreeMap<(u32, u8), Option<i32>> = BTreeMap::new();
    for (id, _, val) in p.inputs.iter().chain(pk.by_form.get(&p.template).into_iter().flat_map(|t| t.inputs.iter())) {
        out.entry((package, *id)).or_insert_with(|| val.strip_prefix("tgt=4,").and_then(|v| u32::from_str_radix(v.split(',').next()?, 16).ok()).map(|a| a as i32));
    }
    out.into_iter().filter_map(|(k, v)| Some((k, v?))).collect()
}

/// (r851) `package`'s data the conditions read: a target that is one placed reference (PTDA type 0), a Bool, an Int, a Float.
pub fn package_refs(pk: &Packages, package: u32) -> Vec<((u32, u8), sk_sim::ai::conditions::PackageValue)> {
    use sk_sim::ai::conditions::PackageValue as V;
    let Some(p) = pk.by_form.get(&package) else { return Vec::new() };
    let t = pk.by_form.get(&p.template);
    let mut out: BTreeMap<(u32, u8), Option<V>> = BTreeMap::new();
    for (id, ty, val) in p.inputs.iter().chain(t.into_iter().flat_map(|t| t.inputs.iter())) {
        let v = match ty.as_str() {
            "Bool" => Some(V::Bool(val == "b1")),
            "Int" => val.trim_start_matches('i').parse().ok().map(V::Int),
            "Float" => val.trim_start_matches('f').parse().ok().map(V::Float),
            // (0x140453040: types 5 and 6 the actor itself, 1 and 2 (an object, a type of object) no reference)
            "SingleRef" if val.starts_with("tgt=5,") || val.starts_with("tgt=6,") => Some(V::Actor),
            "SingleRef" if val.starts_with("tgt=1,") || val.starts_with("tgt=2,") => Some(V::Ref(0)),
            _ => val.strip_prefix("tgt=0,").and_then(|v| u32::from_str_radix(v.split(',').next()?, 16).ok()).map(V::Ref),
        };
        out.entry((package, *id)).or_insert(v);
    }
    out.into_iter().filter_map(|(k, v)| Some((k, v?))).collect()
}

pub fn cond_wants(c: &sk_sim::ai::conditions::Item, subjects: &[u32]) -> Vec<(u32, String)> {
    let first: Vec<(u32, String)> = if matches!(c.func, 629 | 630) && c.p1 != 0 && !c.text.as_str().is_empty() {
        vec![(c.p1, c.text.as_str().to_lowercase())]
    } else if c.func == 157 && c.run_on == 2 && c.reference != 0 {
        // (round 522) GetOpenState on a reference: the story's one open state (`Story::vm_vars`, OPEN_STATE_VAR)
        vec![(c.reference, sk_sim::worlddata::OPEN_STATE_VAR.to_string())]
    } else if matches!(c.func, 71 | 73) && c.p1 != 0 {
        // (round 526) GetInFaction / GetFactionRank: the actor's rank in the faction (`Story::vm_vars`, FACTION_RANK_VAR), for
        // the subject (every NPC the region decides for) or a named reference; another run-on (the target, ...) stays a miss
        let var = sk_sim::worlddata::faction_rank_var(c.p1);
        match c.run_on {
            0 => subjects.iter().map(|&s| (s, var.clone())).collect(),
            2 if c.reference != 0 => vec![(c.reference, var)],
            _ => Vec::new(),
        }
    } else if c.func == 14 && crate::story::story_actor_values() {
        // (r588) GetActorValue: the actor's value (`Story::vm_vars`, ACTOR_VALUE_VAR; only those the server holds honestly),
        // for the subject or a named reference, as GetInFaction's
        let var = sk_sim::worlddata::actor_value_var(c.p1);
        match c.run_on {
            0 => subjects.iter().map(|&s| (s, var.clone())).collect(),
            2 if c.reference != 0 => vec![(c.reference, var)],
            _ => Vec::new(),
        }
    } else if c.func == 74 && c.p1 != 0 && crate::story::story_globals() {
        // (r611) GetGlobalValue: the global's value (`Story::vm_vars`, GLOBAL_VAR)
        vec![(c.p1, sk_sim::worlddata::GLOBAL_VAR.to_string())]
    } else if c.func == 47 && c.p1 != 0 && c.run_on == 2 && c.reference == 0x14 {
        // (r716) GetItemCount on the player: the server's record of the party's quest items (`Story::vm_vars`, ITEM_COUNT_VAR)
        vec![(0x14, sk_sim::worlddata::item_count_var(c.p1))]
    } else {
        Vec::new()
    };
    first
    .into_iter()
    // (r611) an item whose comparison value is a global (CTDA flag 0x04), whatever its function
    .chain((c.op_flags & 0x04 != 0 && c.value_bits != 0 && crate::story::story_globals()).then(|| (c.value_bits, sk_sim::worlddata::GLOBAL_VAR.to_string())))
    .collect::<Vec<_>>()
}

#[cfg(test)]
mod pstate_mk_wx_tests {
    #[test]
    fn pstate_mk_and_wx_parse() {
        let m = super::map_markers("162CE:3,1623E:1").unwrap();
        assert_eq!(m[&0x162CE], 3);
        assert_eq!(m[&0x1623E], 1);
        assert_eq!(super::map_markers("-"), Some(Default::default()));
        assert_eq!(super::map_markers("162CE"), None);
        let s = super::sky_state("81A:1:12F89:4:0.25").unwrap();
        assert_eq!((s.current, s.current_flags, s.last, s.last_flags, s.pct), (0x81A, 1, 0x12F89, 4, 0.25));
        assert!(super::sky_state("81A:1").is_none());
    }
}

#[cfg(test)]
mod crime_gold_tests {
    #[test]
    fn pstate_cg_is_faction_total_violent_nonviolent() {
        let m = super::crime_gold("29DB0:1040:1000:40,28170:5:0:5").unwrap();
        assert_eq!(m[&0x29DB0], [1040, 1000, 40]);
        assert_eq!(m[&0x28170], [5, 0, 5]);
        assert_eq!(super::crime_gold("-"), Some(Default::default()));
        assert_eq!(super::crime_gold("29DB0:1:2"), None, "three numbers: malformed");
    }
}

/// pstate's `sk=<left>/<right>/<voice>/<instant>`: four keyword lists (`hex_list` each). None: malformed (not reported).
fn spell_keywords(s: &str) -> Option<[Vec<u32>; 4]> {
    let v: Vec<Vec<u32>> = s.split('/').map(hex_list).collect::<Option<_>>()?;
    v.try_into().ok()
}

#[cfg(test)]
mod spell_keyword_tests {
    #[test]
    fn pstate_sk_is_four_casting_sources() {
        assert_eq!(super::spell_keywords("-/0001CEAD,0001CEAE/-/-"), Some([vec![], vec![0x1CEAD, 0x1CEAE], vec![], vec![]]));
        assert_eq!(super::spell_keywords("-/-/-"), None, "three sources: malformed");
        assert_eq!(super::spell_keywords("-/zz/-/-"), None);
    }
}

/// The game's data the sim reads, wherever this machine keeps it (SK_CELL_CACHE overrides): the training sim's catalog.
pub fn find_catalog(name: &str) -> Option<std::path::PathBuf> {
    let mut dirs: Vec<std::path::PathBuf> = Vec::new();
    if let Ok(d) = std::env::var("SK_CELL_CACHE") {
        dirs.push(d.into());
    }
    if let Some(h) = sk_sim::devdirs::home() {
        dirs.push(std::path::Path::new(&h).join(".cache/sk-allq/catalog"));
        dirs.push(std::path::Path::new(&h).join("sk-allq/catalog"));
        dirs.push(std::path::Path::new(&h).join("skyrimvr/agent/catalog"));
    }
    dirs.into_iter().map(|d| d.join(name)).find(|p| p.exists())
}

/// How long a scene's package action lasts when its actor is away from the sim and the package is not a Travel (server rule,
/// not decompiled: the engine's completion is the procedure's own, an idle, a shout, a flight; none of it is modelled here). 6 s
/// is longer than any script fade the main quest starts (MQ101 140's 3 s) and shorter than a scene line's usual gap; before, the
/// action ended at once and scene 000AA7DF sent MQ101 140, 150 and 160 in one burst (leg 0's black screen).
pub const SCENE_PACKAGE_HOLD: f32 = 6.0;

/// The Travel template (PKCU 00016FAA): the one procedure whose completion the server decides away from the sim (scenes.rs `Away`).
const TRAVEL_TEMPLATE: u32 = 0x16FAA;

/// The GroupMovement template (PKCU 0006DE44: Actor1..5 SingleRefs, Destination1..5 Locations at inputs 00, 04, 05, 06, 03, "Leader
/// Patrol Instead?" 08). (mq-run round 144) Away from the sim the server walks each actor on it to its last Destination that is set,
/// as a Travel: the group's formation, its leader and its intermediate destinations are not modelled (an APPROXIMATION, the
/// procedure is not decompiled; each member walks at the package's pace and its End runs on its own arrival, as the engine runs a
/// package's End per actor). MQ103SoldiersToRiverwood (000D5328): its End fragment sets MQ103 100 (round 140: by a game's report only).
const GROUP_MOVEMENT_TEMPLATE: u32 = 0x6DE44;

/// GroupMovement's Destination inputs, last first (Destination5 03, 4 06, 3 05, 2 04, 1 00).
const GROUP_DESTINATIONS: [u8; 5] = [0x03, 0x06, 0x05, 0x04, 0x00];

/// (mq-run round 144, `SK_GROUP_MOVEMENT_WALKS`, default on; 0: off, a GroupMovement package is no walk the server runs, as before)
/// (round 369, r576) A Patrol package's start for `form` (the Patrol procedure's input 0, AI.md 17.4), its radius and whether it repeats:
/// a start reference (PTDA type 0) as the package names it; with `SK_PATROL_LINKED_START` a start that is the actor's linked reference
/// (type 3) is the link of `form`'s own placed reference by the package's keyword (0: the default one; world.txt's R line). None: not a
/// Patrol package, or a start that cannot be resolved for this actor (an alias's, type 4; an actor with no such link).
pub fn patrol_start(packages: &Packages, w: &WorldData, pkg: u32, form: u32) -> Option<(u32, f32, bool)> {
    if let Some(x) = packages.patrol_inputs(pkg) {
        return Some(x);
    }
    if !crate::interiors::patrol_linked_start_on() {
        return None;
    }
    let (kw, radius, repeat) = packages.patrol_linked_inputs(pkg)?;
    let start = if kw == 0 { w.ref_link.get(&form) } else { w.ref_link_kw.get(&(form, kw)) };
    Some((*start?, radius, repeat))
}

/// (r850) One Patrol leaf of a package with its start resolved for an actor: the input it is (the leaf's parameter 0), the start
/// reference, the radius, "Repeatable?", "Start At Nearest?".
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct PatrolStart {
    pub input: u8,
    pub start: u32,
    pub radius: f32,
    pub repeat: bool,
    pub nearest: bool,
}

/// (r850, SK_PATROL_LEAF_INPUTS) `pkg`'s Patrol leaves whose start the server has for `form`, in the tree's order: a reference, the
/// actor's linked one (`w`'s links), its quest's alias (`alias`: its fill). Off, or a package without its tree: `patrol_start`'s.
pub fn patrol_starts(packages: &Packages, w: &WorldData, pkg: u32, form: u32, alias: &dyn Fn(i32) -> Option<u32>) -> Vec<PatrolStart> {
    let leaves = if crate::interiors::patrol_leaf_inputs_on() { packages.patrol_leaves(pkg) } else { Vec::new() };
    if leaves.is_empty() {
        return patrol_start(packages, w, pkg, form).map(|(start, radius, repeat)| PatrolStart { input: 0, start, radius, repeat, nearest: false }).into_iter().collect();
    }
    let mut out: Vec<PatrolStart> = Vec::new();
    for l in leaves {
        let start = match l.start {
            (0, r) => Some(r),
            (3, _) if !crate::interiors::patrol_linked_start_on() => None,
            (3, 0) => w.ref_link.get(&form).copied(),
            (3, kw) => w.ref_link_kw.get(&(form, kw)).copied(),
            (4, a) => alias(a as i32),
            _ => None,
        };
        let Some(start) = start.filter(|&r| r != 0) else { continue };
        if out.iter().all(|o| o.input != l.input) {
            out.push(PatrolStart { input: l.input, start, radius: l.radius, repeat: l.repeat, nearest: l.nearest });
        }
    }
    out
}

/// The FleeTo template (tree: Sequence[ Flee ]) and its "Flee To Location" input: the actor runs there and stays.
const FLEE_TO_TEMPLATE: u32 = 0xC7039;
const FLEE_TO_INPUT: u8 = 3;
/// (r1129, 12-29, `SK_FLEE_TO_WALKS`, default OFF, 1: on; off, an actor away from the sim on a FleeTo package stays where it was) the server
/// walks an alias's FleeTo to its Location. Leg 06: Iddra 0001B085 has MQ106InnkeeperHoldPosition 000C7037 from MQ106 50 (out of the inn to
/// 000C7036, where she calls to the party) and MQ106InnkeeperFlee 000C703A from 72 (north up the road to 000C7038); she stayed at her
/// counter. OFF until the regions judge packages by the quests' stages now (r1111's SK_REGION_STAGES_NOW, 098dbd171, not on this line): the
/// region of the road keeps the stages it was built with, puts her on her work package 0002E74A as she comes out, and she walks back in;
/// the inn's region, built later, would send her out again. The Flee's Goal Radius (input 04) is not read: the walk ends in the Location's own radius.
pub fn flee_to_walks() -> bool {
    FLEE_TO_WALKS.get().unwrap_or_else(|| std::env::var("SK_FLEE_TO_WALKS").is_ok_and(|v| v.trim() == "1")) // (r1129, 12-29) default off; 1: on
}
thread_local! {
    static FLEE_TO_WALKS: std::cell::Cell<Option<bool>> = const { std::cell::Cell::new(None) };
}
/// (r1129) Tests: `SK_FLEE_TO_WALKS` for this thread alone (None: the environment's).
pub fn set_flee_to_walks(v: Option<bool>) {
    FLEE_TO_WALKS.set(v);
}

/// (mq-run round 144, 87d2db92, `SK_GROUP_MOVEMENT_WALKS`, default on; 0: off) a GroupMovement package's walk (below)
pub fn group_movement_walks() -> bool {
    std::env::var("SK_GROUP_MOVEMENT_WALKS").map_or(true, |v| v != "0")
}

/// A GroupMovement package's walk: its last Destination that is set (type 2, none, skipped), as (type, value, radius).
fn group_destination(pk: &Packages, pkg: u32) -> Option<(i32, u32, f32)> {
    GROUP_DESTINATIONS.iter().find_map(|&id| pk.location_input(pkg, id).filter(|&(t, _, _)| t != 2).map(|(t, v, r)| (t, v, r as f32)))
}
/// The templates whose tree starts with a Travel to input 00 (docs/re/AI.md 1.1, 15): Sandbox, SandboxWorking, SandboxAndKeepEyeOn
/// (`Sequence[ Travel, UnlockDoors, <sandbox part> ]`), Eat 0x19714 (`Sequence[ Travel, UnlockDoors, ... ]`) and Sleep 0x19717
/// (`Sequence[ Travel, LockDoors, ... ]`)
const SANDBOX_TEMPLATES: [u32; 5] = [0x1C254, 0x604EE, 0x6C872, 0x19714, 0x19717];

/// (r662) `SK_ADOPT_RUNS` ("1" = on; DEFAULT OFF: a region takes an NPC whenever the engine's selection decides its package, as before):
/// `Region::adopt` takes an NPC only when the region runs the package chosen for it (`Region::runs_package`: what `put_on` would run,
/// and with SK_HANDOVER_TREE the r640 tree walk), else the NPC stays its games' with the reason. r660's template pass gave streamed
/// exteriors' creatures DefaultCreatureSandboxEditorLocation4000 (0010D485), a package with its own tree (PKCU template 0) and a Location
/// near the editor location: taken, they held their placed pose where a game's engine would have walked them. Off by default because
/// on it refuses every NPC the streamed exteriors drive at leg 09 (19 of 19: Guard / Patrol trees, Sandbox Locations of type 3, 0010D485)
/// and ten lib tests pin those adoptions (out/reports/r662/notes.md): turning it on is a decision with those tests rewritten.
pub fn adopt_runs_on() -> bool {
    ADOPT_RUNS_HERE.with(|c| c.get()).unwrap_or_else(|| std::env::var("SK_ADOPT_RUNS").is_ok_and(|v| v == "1"))
}
thread_local! {
    static ADOPT_RUNS_HERE: std::cell::Cell<Option<bool>> = const { std::cell::Cell::new(None) };
}
/// (r662) Tests: `SK_ADOPT_RUNS` on this thread (None: the environment's).
pub fn set_adopt_runs_here(v: Option<bool>) {
    ADOPT_RUNS_HERE.with(|c| c.set(v));
}

/// (r849) `SK_SANDBOX_ANYWHERE` (default on; 0: off, as before): a Sandbox runs wherever the engine runs it, not only near a reference of an
/// interior. (1) Its Location may be the actor's package start, editor location, linked reference, alias or itself (PLDT types 2, 3, 6, 8,
/// 12: AI.md 1.8), not only a reference (0) or the cell (1): 56 of Act 1's NPCs were put on such a package and held their placed pose.
/// (2) A Sandbox inside a package's tree runs (the default package 0003EAB8's last nodes, the animals' 0010D485, 00068B86): the brain runs it
/// while its leaf does. (3) The Wander activity walks (sk-sim roam.rs), and outdoors the way to a target is the navmesh's. (4) A streamed
/// exterior's region knows the furniture and the idle markers of its loaded cells (`set_exterior_objects`): it had none, so a townsperson
/// the server ran outdoors had nothing to use. (5) A tree is judged by the leaves it reaches, not by its first procedure's name, and its
/// nodes' GetNumericPackageData and "run on package data" conditions read the package's inputs.
pub fn sandbox_anywhere_on() -> bool {
    SANDBOX_ANYWHERE_HERE.with(|c| c.get()).unwrap_or_else(|| std::env::var("SK_SANDBOX_ANYWHERE").map_or(true, |v| v != "0"))
}
thread_local! {
    static SANDBOX_ANYWHERE_HERE: std::cell::Cell<Option<bool>> = const { std::cell::Cell::new(None) };
}
/// (r849) `SK_SANDBOX_DOOR` (default on; 0: off): an actor whose Sandbox's Location is in another space (Alvor's forge outdoors, Mila's
/// market stall) walks there through its load doors by r852's resolvers (the engine's Sandbox goes to its Location first: AI.md 1.1); the
/// region behind the door runs the Sandbox. Off: he sandboxes where he is.
pub fn sandbox_door_on() -> bool {
    sandbox_anywhere_on() && std::env::var("SK_SANDBOX_DOOR").map_or(true, |v| v != "0")
}
/// (r983, 12-23) `SK_SANDBOX_NODE_DOOR` (default on; 0: off): the same for a Sandbox that is a node of a package's own tree (Ivarstead's farmers
/// Jofthor, Boti and Fastred, SandboxMultiLocation 00068B86: their fields outdoors, they in Fellstar Farm). Off: he sandboxes in the house.
pub fn sandbox_node_door_on() -> bool {
    SANDBOX_NODE_DOOR_HERE.with(|c| c.get()).unwrap_or_else(|| std::env::var("SK_SANDBOX_NODE_DOOR").map_or(true, |v| v != "0")) && sandbox_door_on()
}
thread_local! {
    static SANDBOX_NODE_DOOR_HERE: std::cell::Cell<Option<bool>> = const { std::cell::Cell::new(None) };
}
/// (r983) Tests: `SK_SANDBOX_NODE_DOOR` on this thread (None: the environment's).
pub fn set_sandbox_node_door_here(v: Option<bool>) {
    SANDBOX_NODE_DOOR_HERE.with(|c| c.set(v));
}
/// (r849) Tests: `SK_SANDBOX_ANYWHERE` on this thread (None: the environment's).
pub fn set_sandbox_anywhere_here(v: Option<bool>) {
    SANDBOX_ANYWHERE_HERE.with(|c| c.set(v));
}
/// (r863) `SK_CREATED_APPLIES` (default on; 0: off): a Stacked child whose procedure starts at the actor's linked reference (a SingleRef
/// input of PTDA type 3, a Location of type 6) does not apply (`Region::procedure_applies`, AI.md 4.6's vfunc +0x50) for a reference the
/// story created at run time, as for a placed one with no such link: it has none (sk-sim `WorldData::created_unlinked`, r861). Before, only
/// a placed reference was judged, so MQ201's created escape guards FD00009D / 9E took DefaultMasterPackageTemplate 0003EAB8's node 9
/// (a Patrol from the linked reference, IsLinkedTo none == none: 1) once packages.txt carried its whole tree (0b671460), a Patrol with
/// no start the engine never starts (patrol.rs: no route, fail), and the region refused them ("its Patrol's route isn't placed").
pub fn created_applies_on() -> bool {
    CREATED_APPLIES_HERE.with(|c| c.get()).unwrap_or_else(|| std::env::var("SK_CREATED_APPLIES").map_or(true, |v| v != "0"))
}
thread_local! {
    static CREATED_APPLIES_HERE: std::cell::Cell<Option<bool>> = const { std::cell::Cell::new(None) };
}
/// (r863) Tests: `SK_CREATED_APPLIES` on this thread (None: the environment's).
pub fn set_created_applies_here(v: Option<bool>) {
    CREATED_APPLIES_HERE.with(|c| c.set(v));
}

/// (r640, r722) Does the region's tree runner (sk-sim runner.rs `run`) have a leaf for procedure `name`, with the server's switches?
/// Err: why not (the NPC would stand). A Patrol also needs its route placed (`Region::tree_leaf`).
pub fn runner_has_leaf(name: &str) -> Result<(), String> {
    match name {
        "Travel" | "Find" | "Sit" | "Sleep" => Ok(()),
        "Wait" if crate::interiors::wait_leaf_on() => Ok(()),
        "Eat" if crate::interiors::eat_leaf_on() => Ok(()), // (r849, AI.md 15.2)
        "Guard" if crate::interiors::guard_leaf_on() => Ok(()),
        "Flee" => Ok(()), // (r716, AI.md 25.3)
        "Sandbox" if sandbox_anywhere_on() => Ok(()), // (r849: the brain's, run by the leaf)
        "LockDoors" | "UnlockDoors" if crate::interiors::lock_leaf_on() => Ok(()), // (r852, AI.md 17.2)
        "HoldPosition" if crate::interiors::hold_leaf_on() => Ok(()), // (r852, AI.md 17.8)
        "UseWeapon" if crate::interiors::use_weapon_leaf_on() => Ok(()), // (r869, AI.md 17.9)
        "Escort" if crate::interiors::escort_leaf_on() => Ok(()), // (r757, AI.md 17.7 / 25.1)
        "Patrol" if crate::interiors::patrol_leaf_on() => Ok(()),
        _ if crate::interiors::STORY_PROCEDURES.contains(&name) && crate::interiors::story_leaves_on() => Ok(()), // (r850)
        _ => Err(format!("the runner has no {name} leaf: the NPC would stand")),
    }
}

/// (r722) The procedures the standalone template-less packages' own trees use (packages.txt: 120 packages with PKCU template 0 that no
/// package names as its template; docs/re/AI.md 4.3.1) that the region's tree runner has no leaf for with the default switches
/// (`runner_has_leaf`): (procedure, how many of those packages use it). An actor whose package's tree reaches one stays its game's, the
/// node named (`tree_runs`). 70 of the 120 use at least one of them; the other 50 the runner runs whole. The list only shrinks: a leaf
/// added to the runner takes its line out, and `r722_the_template_less_trees_missing_procedures_only_shrink` fails on a count that
/// rises. Pinned on stack420 a67157e8 + r722 against the export of 2026-12-04 (the proof inputs' story-data and the catalogue's agree).
pub const OWN_TREE_MISSING: &[(&str, usize)] = &[
    // (r863) 5 on the whole export (0b671460: 38 trees no longer cut short), none Act 1's: CWPrepareCityGuardPatrolAWarnCivilians 00054AAE,
    // CWPrepareCityGuardPatrolBWarnCivilians 0008BB93, CWPrepareCityTravelToMainGateWarnCivilians 0007D922 (the war's), WIGamesHideAndSeekPackage
    // 0004B86B, WIGamesTagPackage 000AE006 (the children's games)
    ("Say", 5),
    ("Hover", 1),         // MQ306PaarthurnaxTakeOff: a flyer (flyers.rs), not a region's
    ("KeepAnEyeOn", 1),   // MQ202PatrolOrShadowRiftenExterior
    ("Orbit", 1),         // DefaultDragonOrbitAndPerchTemplate: a flyer
    ("Shout", 1),         // dunCGAlduinDPatrolToTravelTemplate: a flyer
    ("UseMagic", 1),
    ("Wander", 1),
];
/// (r722) How many of the standalone template-less packages use at least one procedure of `OWN_TREE_MISSING` (only goes down).
pub const OWN_TREE_BLOCKED: usize = 11; // (r869: UseWeapon has its leaf; r863: 16, measured on the whole export, was 70)

/// The Activate template (PKCU 00019B2D: inputs 00 Target (SingleRef), 02 Number to Activate): the procedure walks its actor to the
/// target and activates it (mq-run round 128: MQ303GuardOpenGate 0004DE4F, the gatekeeper's pull of TrapLever 0004DE4D in
/// MQ303OpenGateScene's phase 4, whose defaultSetStageActSCRIPT sets MQ303 40).
pub const ACTIVATE_TEMPLATE: u32 = 0x19B2D;

/// An Activate package's target (`ScenePackages::activate`): its SingleRef input naming one placed reference (`tgt=0,<ref>,..`). None
/// for another template, or a target that is not one reference (a linked ref, an alias: type 3 / 4).
pub fn activate_target(packages: &Packages, pkg: u32) -> Option<u32> {
    let p = packages.by_form.get(&pkg).filter(|p| p.template == ACTIVATE_TEMPLATE)?;
    p.inputs.iter().find_map(|(id, ty, val)| {
        let v: Vec<&str> = val.trim_start_matches("tgt=").split(',').collect();
        (*id == 0 && ty == "SingleRef" && v.first() == Some(&"0")).then(|| v.get(1).and_then(|s| u32::from_str_radix(s, 16).ok())).flatten().filter(|&r| r != 0)
    })
}

/// (mq-run round 237) An Activate package's target when it is one of its quest's aliases (`tgt=4,<alias hex>,..`: SingleRef type 4):
/// the alias (the scene resolves its fill). MQ101HadvarOpenGate 000BAC0D (`tgt=4,38`: alias 56, the keep's gate chain 00090A06).
pub fn activate_alias_target(packages: &Packages, pkg: u32) -> Option<u32> {
    let p = packages.by_form.get(&pkg).filter(|p| p.template == ACTIVATE_TEMPLATE)?;
    p.inputs.iter().find_map(|(id, ty, val)| {
        let v: Vec<&str> = val.trim_start_matches("tgt=").split(',').collect();
        (*id == 0 && ty == "SingleRef" && v.first() == Some(&"4")).then(|| v.get(1).and_then(|s| u32::from_str_radix(s, 16).ok())).flatten()
    })
}

/// The first of a scene action's packages whose conditions hold (0x14035D120), for `actor`: the packages the scene names are
/// loaded when the NPC's own lists didn't bring them; an undecidable one is skipped, said so.
/// A scene's packages the region's export did not parse (they are no NPC's own): parsed now from the package text.
/// (mq-run round 171) From the text's one parse (`sk_sim::packages::parsed`), and only when the merge would add a key: a package the
/// text does not have (a miss) re-parsed the whole export on every call before, and merged back the templates and names already
/// here. Every `packages` entry comes from a parse of this one text (the region only extends it), so a merge that adds no key
/// changes nothing; debug builds check that on every skip.
fn parse_scene_packages(r: &mut Region, packages: &[u32]) {
    let missing: Vec<u32> = packages.iter().copied().filter(|p| !r.packages.by_form.contains_key(p)).collect();
    if let (false, Some(text)) = (missing.is_empty(), r.packages_text.as_ref()) {
        let parsed = sk_sim::packages::parsed(text);
        if !parsed.adds_to(&r.packages, &missing) {
            debug_assert!(parsed.merges_nothing(&r.packages, &missing), "a skipped scene package merge would change the region's packages");
            return;
        }
        let more = parsed.parse_with(&missing);
        r.packages.by_form.extend(more.by_form);
        r.packages.names.extend(more.names);
    }
}

fn scene_package(r: &mut Region, actor: u32, packages: &[u32]) -> Option<u32> {
    parse_scene_packages(r, packages);
    let hour = r.game_hour();
    let cells: BTreeMap<u32, u32> = [(actor, r.cell)].into_iter().collect();
    packages.iter().copied().find(|pkg| {
        if let Some(&b) = r.scene_decided.get(pkg) {
            return b; // (round 196) decided in the scene's quest
        }
        let Some(p) = r.packages.by_form.get(pkg) else { return false };
        let env = CondWorld { data: &r.world_data, stages: &r.stages, hour, day_of_week: weekday_now(), raining: None, snowing: None, cells: &cells, missing: Default::default(), facts: None };
        let mut rolls = sk_sim::rng::Rolls { seed: 0x5eed_5ce7e, entity: actor, stream: sk_sim::rng::stream::AI, tick: r.state.tick, n: 0 };
        let sol = sk_sim::ai::conditions::Solution { subject: actor, package: *pkg, ..Default::default() };
        match sk_sim::ai::conditions::list_true(&p.conds, &sol, &env, &mut rolls) {
            Ok(b) if env.missing().is_empty() => b,
            Ok(_) | Err(_) => {
                println!("sim: {actor:08X}: a scene's package {pkg:08X} can't be decided (its conditions read what the server doesn't know): skipped");
                false
            }
        }
    })
}

/// (mq-run round 98) A flight grab's route (`ScenePackages::fly`): the package's template is a Sequence whose leaves include a
/// FlightGrab procedure (dunCGAlduinFlightGrabNoCollisionCheckTemplate 000E5011: Patrol(0F) -> FlightGrab(05) -> Patrol(10)); each Patrol
/// or FlightGrab leaf's first input, in the tree's order, from the package's own inputs (else the template's): (0, a reference) or
/// (4, a reference alias of the scene's quest). None: not a flight grab, or no target known.
pub fn flight_grab_route(packages: &Packages, pkg: u32) -> Option<Vec<(u8, u32)>> {
    use sk_sim::ai::tree::Node;
    let tree = packages.tree(pkg)?;
    if !tree.nodes.iter().any(|n| matches!(n, Node::Procedure { name, .. } if name == "FlightGrab")) {
        return None;
    }
    let p = packages.by_form.get(&pkg)?;
    let t = packages.by_form.get(&p.template);
    let input = |id: u8| {
        let v = p.inputs.iter().chain(t.into_iter().flat_map(|t| t.inputs.iter())).find(|(i, ty, _)| *i == id && ty == "SingleRef").map(|(_, _, v)| v.clone())?;
        let f: Vec<&str> = v.trim_start_matches("tgt=").split(',').collect();
        let kind: u8 = f.first()?.parse().ok()?;
        let val = u32::from_str_radix(f.get(1)?, 16).ok()?;
        (matches!(kind, 0 | 4) && (kind == 4 || val != 0)).then_some((kind, val))
    };
    let route: Vec<(u8, u32)> = tree
        .nodes
        .iter()
        .filter_map(|n| match n {
            Node::Procedure { name, params, .. } if name == "Patrol" || name == "FlightGrab" => params.first().and_then(|&id| input(id)),
            _ => None,
        })
        .collect();
    (!route.is_empty()).then_some(route)
}

/// A scene's package actions run through the region's brain (sk-papyrus scenes: ScenePackages): the actor is put on
/// the first of the action's packages whose conditions hold, held there against its own schedule, and the action is done
/// when that package completes (a Travel arriving, a tree's completing leaf). Only server-driven NPCs: for anyone else
/// the scene's package isn't run here.
pub struct SceneHost<'a> {
    pub region: &'a mut Region,
    pub out: &'a mut Vec<Out>,
    /// a scene's Travel away from the sim completes after its walk (`travel`); --no-scene-walks: off (the action ends at once, as before)
    pub walks: bool,
}

/// (mq-run round 237) `SK_SCENE_VM_VAR_CONDS` (default on): a scene package's conditions on a script's variable are decided on the
/// story's model (`alias_conds`).
fn vm_var_conds_on() -> bool {
    std::env::var("SK_SCENE_VM_VAR_CONDS").map_or(true, |v| v != "0")
}

impl crate::papyrus::scenes::ScenePackages for SceneHost<'_> {
    fn alias_conds(&mut self, packages: &[u32]) -> Vec<(u32, Vec<sk_sim::ai::conditions::Item>)> {
        parse_scene_packages(self.region, packages);
        let r = &*self.region;
        // (round 237) and those reading a script's variable (GetVMQuestVariable 629, GetVMScriptVariable 630): the story's model has
        // them (story.rs `set_two_state`), the sim's conditions do not. MQ101HadvarOpenGate2 00047CC1 (`000B35AF ::isOpen_var == 0`)
        // was skipped as undecidable, KeepLever2 never pulled, and MQ101KeepIntroSceneA held at phase 24 (gate 000B35AF open).
        // SK_SCENE_VM_VAR_CONDS=0: off (alias conditions only, as before).
        let vm_vars = vm_var_conds_on();
        packages
            .iter()
            .filter_map(|p| r.packages.by_form.get(p).filter(|x| x.conds.iter().any(|c| c.run_on == 5 || (vm_vars && (c.func == 629 || c.func == 630)))).map(|x| (*p, x.conds.clone())))
            .collect()
    }
    fn decided(&mut self, d: BTreeMap<u32, bool>) {
        self.region.scene_decided = d;
    }
    fn force_greet(&mut self, actor: u32, packages: &[u32]) -> Option<u32> {
        let r = &mut *self.region;
        let pkg = scene_package(r, actor, packages)?;
        let tree = r.packages.tree(pkg)?;
        tree.nodes.iter().any(|n| matches!(n, sk_sim::ai::tree::Node::Procedure { name, .. } if name == "ForceGreet")).then_some(pkg)
    }
    fn aliases(&mut self, packages: &[u32], fill: &dyn Fn(i32) -> Option<(u32, u32, [f32; 3])>) {
        parse_scene_packages(self.region, packages);
        for &p in packages {
            if let Some(((8, alias, _), _, _)) = self.region.packages.travel_inputs(p) {
                let filled = fill(alias as i32);
                match filled {
                    Some((r, _, _)) => self.region.alias_ref.insert(p, r),
                    None => self.region.alias_ref.remove(&p),
                };
                match filled.filter(|&(_, space, _)| space == self.region.cell) {
                    None => {
                        self.region.alias_dest.remove(&p);
                    }
                    Some((r, _, at)) => {
                        let old = self.region.alias_dest.insert(p, (r, at));
                        if old.map(|d| d.0) != Some(r) {
                            println!("sim: the scene's package {p:08X} travels to its quest's alias {alias}: {r:08X} at ({:.0}, {:.0}, {:.0})", at[0], at[1], at[2]);
                        }
                        if self.region.travel_retry {
                            self.region.retravel(p, old);
                        }
                    }
                }
            }
        }
    }

    fn sim_space(&self) -> Option<u32> {
        Some(self.region.cell)
    }

    fn start(&mut self, actor: u32, packages: &[u32]) -> bool {
        let r = &mut *self.region;
        let Some(&id) = r.driven.get(&actor).filter(|_| r.bases.contains_key(&actor)) else {
            return false; // (not the sim's: `travel` may run its package by the package's own rule)
        };
        let Some(pkg) = scene_package(r, actor, packages) else { return false };
        let tmpl = r.packages.by_form.get(&pkg).map_or(0, |p| p.template);
        if tmpl == TRAVEL_TEMPLATE && matches!(r.packages.travel_inputs(pkg), Some(((12 | 2, _, _), _, _))) {
            // A Travel near self (PLDT 12) or near the package's start (2): Travel's first update is inside its radius, so the
            // package completes at once (the same rule as `travel` for an actor away from the sim). The region resolves only
            // near-a-reference Locations, so put on it, the NPC held its pose with the action never done: mq-run round 20,
            // MQ104IntroScene 00058F93 phase 1 waited for good on Delphine's DefaultStayAtCurrentLocationScene 0002C30B. The NPC
            // stays where it is, on its own package (the action ends at once, as `travel`'s "there already").
            return false;
        }
        // (mq-run round 160, `SK_SCENE_SIM_HANDOFF`, default on; 0 off) a scene package the region's sim cannot run for its actor:
        // an Activate (the runner has no Activate procedure: the NPC stood for good) or a Travel to a reference outside the region's
        // export (it held its placed pose). Leg 09: Delphine, the region's (the Sleeping Giant), stood in the inn through MQ203's
        // scenes: MQ203DelphineToKarthspireMarker1 000AD052 to 000A0884, then RemansWallScene's MQ203DelphineLightRightSconce
        // 000F9962 (phase 4 never ended, 260 refused). Not the sim's: the scene runs it by the package's own rule away from the sim
        // (`activate`'s walk then the activation, `travel`'s walk through the load doors), as for an actor the sim does not drive.
        if scene_sim_handoff() {
            let travel_out = tmpl == TRAVEL_TEMPLATE
                && matches!(r.packages.travel_inputs(pkg), Some(((0, dest, _), _, _)) if dest != 0 && !r.world_data.ref_pos.contains_key(&dest));
            if tmpl == ACTIVATE_TEMPLATE || travel_out {
                // (mq-run round 169, SK_SCENE_HOLD with SK_AWAY_HANDOVER) a Travel out of the region is the hand-over's case: one owner
                // per actor, so the whole actor leaves the region's sim (`Region::handed`, as `alias_walks` hands one over at the door)
                // and the scene's walk has it; the take-back (`readmit_handed`) is once the scene lets go and the story has it back
                // in the region's cell. Round 160's decline (the sim keeps the actor, one package runs elsewhere) stays for the Activate.
                if travel_out && scene_hold_on() && away_handover() {
                    if let Some(h) = r.release(actor) {
                        *r.handed_count.entry(actor).or_insert(0) += 1;
                        println!(
                            "sim: {actor:08X} leaves the region's sim at ({:.0}, {:.0}, {:.0}): the scene's package {pkg:08X} is a Travel out of the region; the scene's walk has it until the story brings it back",
                            h.0.pos.x, h.0.pos.y, h.0.pos.z
                        );
                        r.handed.insert(actor, h);
                        return false;
                    }
                }
                println!("sim: {actor:08X}: the scene's package {pkg:08X} is not the sim's ({}): run away from the sim", if travel_out { "a Travel out of the region" } else { "an Activate" });
                return false;
            }
        }
        r.scene_held.insert(actor, pkg);
        // (put_on replaces the NPC's own package: that one hears Change, the scene's Begin)
        r.put_on(actor, id, pkg, self.out);
        println!("sim: {actor:08X}: on the scene's package {pkg:08X}");
        true
    }
    fn patrol(&mut self, actor: u32, packages: &[u32]) -> Option<(u32, u32, f32)> {
        if !self.walks {
            return None;
        }
        let r = &mut *self.region;
        let pkg = scene_package(r, actor, packages)?;
        // (a non-repeatable route ends, and the Patrol leaf succeeds, at its last node: docs/re/AI.md 17.4; a repeatable one never ends:
        // `hold`'s stand-in then). Before, the SCENE_PACKAGE_HOLD (6 s) with the actor left where it was: MQ101Scene4's
        // MQ101CaptainPatroltoMarker7 (00101AF1) left FortGuard1 at the start, and the Travel to Marker7 after it walked 31 s in the
        // replay where the engine had him there (mq-run round 37, the execution's drift).
        let (start, radius, repeat) = patrol_start(&r.packages, &r.world_data, pkg, actor)?;
        if repeat {
            return None;
        }
        println!("sim: {actor:08X}: a scene's Patrol {pkg:08X} from {start:08X} away from the sim: done when the walk along its route would be");
        Some((pkg, start, radius))
    }
    fn travel(&mut self, actor: u32, packages: &[u32]) -> Option<(u32, u32, f32)> {
        if !self.walks {
            return None;
        }
        let r = &mut *self.region;
        let pkg = scene_package(r, actor, packages)?;
        let tmpl = r.packages.by_form.get(&pkg).map_or(0, |p| p.template);
        match r.packages.travel_inputs(pkg) {
            Some(((0, dest, radius), _, _)) if tmpl == TRAVEL_TEMPLATE && dest != 0 => {
                println!("sim: {actor:08X}: a scene's Travel {pkg:08X} to {dest:08X} away from the sim: done when the walk there would be");
                Some((pkg, dest, radius as f32))
            }
            // (round 90) PLDT 8 near a reference alias's reference: walked to it as near a reference (the engine's PackageLocation resolves
            // the alias to its reference, docs/re/AI.md 7.4), in whatever space the server has it
            Some(((8, alias, radius), _, _)) if tmpl == TRAVEL_TEMPLATE && r.alias_walks_away => {
                let dest = r.alias_ref.get(&pkg).copied().filter(|&d| d != 0 && d != actor)?;
                println!("sim: {actor:08X}: a scene's Travel {pkg:08X} to its quest's alias {alias} ({dest:08X}) away from the sim: done when the walk there would be");
                Some((pkg, dest, radius as f32))
            }
            // PLDT 12 near self, 2 near the package's start: the actor is there already (Travel's first update is inside: done)
            Some(((12 | 2, _, _), _, _)) if tmpl == TRAVEL_TEMPLATE => {
                println!("sim: {actor:08X}: a scene's Travel {pkg:08X} to where it stands, away from the sim: there already");
                Some((pkg, actor, 0.0))
            }
            // SitTarget (Sit then Wait 0): the Sit procedure walks to its seat and enters it by the engine's entry, sit state 3 in the
            // entry's own frame (docs/re/FURNITURE.md 3), and Wait 0 is done at once: the package is done when the walk to the seat is.
            // Before, the SCENE_PACKAGE_HOLD stand-in (6 s) for MQ101Scene4's prisoners and FortGuard1 at the chopping block (round 35).
            _ if tmpl == sk_sim::packages::SIT_TARGET_TEMPLATE && r.packages.sit_target(pkg).is_some() => {
                let seat = r.packages.sit_target(pkg)?;
                println!("sim: {actor:08X}: a scene's SitTarget {pkg:08X} at {seat:08X} away from the sim: done when the walk to the seat would be");
                Some((pkg, seat, 0.0))
            }
            _ => {
                None // (`hold` then keeps the action going SCENE_PACKAGE_HOLD)
            }
        }
    }
    fn escort(&mut self, actor: u32, packages: &[u32]) -> Option<(u32, u32, f32, f32)> {
        if !self.walks {
            return None;
        }
        let r = &mut *self.region;
        let pkg = scene_package(r, actor, packages)?;
        if !r.packages.with_tree(pkg, |t| t.nodes.iter().any(|n| matches!(n, sk_sim::ai::tree::Node::Procedure { name, .. } if name == "Escort"))).unwrap_or(false) {
            return None;
        }
        // (a Destination near one reference, PLDT 0; another kind -- an alias, a linked reference -- keeps `hold`'s stand-in)
        let ((kind, dest, radius), wait) = r.packages.escort_inputs(pkg)?;
        if kind != 0 || dest == 0 {
            return None;
        }
        println!("sim: {actor:08X}: a scene's Escort {pkg:08X} to {dest:08X} away from the sim: walked there, waiting for the party within {wait:.0}");
        Some((pkg, dest, radius as f32, wait))
    }
    fn activate(&mut self, actor: u32, packages: &[u32]) -> Option<(u32, u32)> {
        if !self.walks {
            return None;
        }
        let r = &mut *self.region;
        let pkg = scene_package(r, actor, packages)?;
        let target = activate_target(&r.packages, pkg)?;
        println!("sim: {actor:08X}: a scene's Activate {pkg:08X} on {target:08X} away from the sim: walked there, then activated by it");
        Some((pkg, target))
    }
    fn activate_alias(&mut self, actor: u32, packages: &[u32]) -> Option<(u32, u32)> {
        if !self.walks {
            return None;
        }
        let r = &mut *self.region;
        let pkg = scene_package(r, actor, packages)?;
        let alias = activate_alias_target(&r.packages, pkg)?;
        println!("sim: {actor:08X}: a scene's Activate {pkg:08X} on its quest's alias {alias} away from the sim: walked to its fill, then activated by it");
        Some((pkg, alias))
    }
    fn fly(&mut self, actor: u32, packages: &[u32]) -> Option<(u32, Vec<(u8, u32)>, f32)> {
        if !self.walks {
            return None;
        }
        let r = &mut *self.region;
        let pkg = scene_package(r, actor, packages)?;
        let route = flight_grab_route(&r.packages, pkg)?;
        println!("sim: {actor:08X}: a scene's flight grab {pkg:08X} away from the sim: flown by the server through {} target(s)", route.len());
        Some((pkg, route, crate::flyers::FLY_SPEED))
    }
    fn pace(&mut self, package: u32) -> f32 {
        self.region.package_pace(package)
    }
    fn sits(&mut self, package: u32) -> bool {
        let r = &*self.region;
        r.packages.by_form.get(&package).is_some_and(|p| p.template == sk_sim::packages::SIT_TARGET_TEMPLATE) && r.packages.sit_target(package).is_some()
    }
    fn hold(&mut self, actor: u32, packages: &[u32]) -> Option<f32> {
        if !self.walks {
            return None;
        }
        let r = &mut *self.region;
        let pkg = scene_package(r, actor, packages)?;
        println!("sim: {actor:08X}: a scene's package {pkg:08X} ({}) away from the sim: held {SCENE_PACKAGE_HOLD} s (stand-in for its completion)", r.packages.template_name(pkg));
        Some(SCENE_PACKAGE_HOLD)
    }
    fn repeats(&mut self, actor: u32, packages: &[u32]) -> Option<u32> {
        use sk_sim::ai::tree::Node;
        if !self.walks {
            return None;
        }
        let r = &mut *self.region;
        let pkg = scene_package(r, actor, packages)?;
        // (a leaf that completes the package ends it whatever the root repeats: tree.rs `package_complete`)
        r.packages
            .with_tree(pkg, |t| {
                matches!(t.nodes.first(), Some(Node::Sequence { repeat: true, .. } | Node::Stacked { repeat: true, .. } | Node::Random { repeat: true, .. }))
                    && !t.nodes.iter().any(|n| matches!(n, Node::Procedure { completes_package: true, .. }))
            })
            .unwrap_or(false)
            .then_some(pkg)
    }
    fn status(&mut self, actor: u32) -> crate::papyrus::scenes::PackageRun {
        use crate::papyrus::scenes::PackageRun;
        let r = &*self.region;
        let (Some(&pkg), Some(&id)) = (r.scene_held.get(&actor), r.driven.get(&actor)) else { return PackageRun::Lost };
        if r.active.get(&id) != Some(&pkg) {
            return PackageRun::Lost;
        }
        if r.state.entities.get(&id).is_none_or(|e| e.has(flag::DEAD)) {
            return PackageRun::Done;
        }
        match r.ai.package_done(id) {
            Some(true) => PackageRun::Done,
            _ => PackageRun::Running,
        }
    }
    fn end(&mut self, actor: u32) {
        let r = &mut *self.region;
        if r.scene_held.remove(&actor).is_some() {
            if let Some(&id) = r.driven.get(&actor) {
                r.active.remove(&id); // its own package is chosen again at the next decision
            }
        }
    }
}

/// (r1176, 30 Dec 2026, `SK_INN_BANK_WALLS`, default 1; `0` off: the Open world, as before; `2`: the bank even where the export is, a
/// developer's machine on a host's walls) The Riverwood inn's region with no
/// `i-000133C6-col.npz` in the catalogue takes its walls from the cell bank, as every other interior does since r922. Origin: the first
/// launch on the packed server (batch-1230-1642): the inn had no walls, no furniture markers and none of its three doors
/// (`INN_DELPHINE_DOORS`), and every counted leg had run on a developer's machine that has the file.
pub fn inn_bank_walls() -> u8 {
    INN_BANK.get().unwrap_or_else(|| std::env::var("SK_INN_BANK_WALLS").map_or(1, |v| match v.as_str() { "0" => 0, "2" => 2, _ => 1 }))
}
thread_local! {
    static INN_BANK: std::cell::Cell<Option<u8>> = const { std::cell::Cell::new(None) };
}
/// (r1176) Tests: `SK_INN_BANK_WALLS` for this thread alone (None: the environment's).
pub fn set_inn_bank_walls(v: Option<u8>) {
    INN_BANK.set(v);
}

/// The Riverwood inn's collision, for the start's log: a missing one is said loudly, never a silent open world.
pub fn inn_walls_line(sim: &Region) -> String {
    let markers: usize = sim.region.markers.values().map(|m| m.len()).sum();
    if sim.world_identity() == 0 {
        return format!(
            "DATA MISSING: the Riverwood inn (i-{INN_CELL:08X}) has NO WALLS on this server: neither {INN_SITE}-col.npz beside world.txt nor \
             {INN_SITE}.skc in the cell bank. Its people walk through walls and its story doors are not the server's. Make the data again with \
             tools/install/prepare_data.py and start with --data."
        );
    }
    let from = if find_cell(INN_SITE).is_some() && inn_bank_walls() < 2 { "the collision export (col.npz)" } else { "the cell bank (SK_INN_BANK_WALLS)" };
    format!("sim: the inn's walls: {from}; {} doors, {markers} furniture markers", sim.state.entities.values().filter(|e| e.kind == Kind::Door).count())
}

/// The inn's furniture markers in the world from the cell export's references and their models'
/// BSFurnitureMarkerNode (the meshes' cache, colimport::mesh_dirs): position and heading per marker index.
fn inn_furniture_markers(cell: &std::path::Path, furniture: &[u32]) -> BTreeMap<u32, Vec<(Vec3, f32)>> {
    match cell.parent() {
        Some(dir) => furniture_markers(dir, INN_SITE, furniture),
        None => BTreeMap::new(),
    }
}

/// (mq-run round 273) A cell export's furniture markers in the world (`<dir>/<site>-refs.json`, each furniture reference's model's
/// BSFurnitureMarkerNode placed by the reference): the inn's rule, for any exported cell (`site` = `i-<cell>` for an interior).
/// (r630) An interior cell's navmesh triangles (its meshes in `nav`), as corner positions.
pub fn nav_tris_of_cell(nav: &sk_sim::nav::sknav::NavData, cell: u32) -> Vec<[[f32; 3]; 3]> {
    let mut out = Vec::new();
    for i in nav.set.of_cell(cell) {
        let m = &nav.set.meshes[i];
        for t in &m.tris {
            let v = |k: usize| m.verts.get(t.v[k] as usize).copied();
            if let (Some(a), Some(b), Some(c)) = (v(0), v(1), v(2)) {
                out.push([a, b, c]);
            }
        }
    }
    out
}

pub fn furniture_markers(dir: &std::path::Path, site: &str, furniture: &[u32]) -> BTreeMap<u32, Vec<(Vec3, f32)>> {
    use sk_sim::colimport::{mesh_dirs, parse_json, read_model, Json};
    let mut out = BTreeMap::new();
    let Some(refs) = std::fs::read_to_string(crate::catalog_extra::file(dir, &format!("{site}-refs.json"))).ok().and_then(|t| parse_json(&t).ok()) else { return out };
    let dirs = mesh_dirs();
    for r in refs.get("refs").and_then(Json::arr).into_iter().flatten() {
        let Some(form) = r.get("form").and_then(Json::str).and_then(|f| u32::from_str_radix(f, 16).ok()) else { continue };
        if !furniture.contains(&form) {
            continue;
        }
        let Some(bytes) = r.get("model").and_then(Json::str).and_then(|m| read_model(&dirs, m)) else { continue };
        let Ok(nif) = sk_sim::nif::Nif::parse(&bytes) else { continue };
        let num = |k: &str, i: usize| r.get(k).and_then(Json::arr).and_then(|a| a.get(i)).and_then(Json::num).unwrap_or(0.0) as f32;
        let (pos, rz, scale) = (Vec3::new(num("pos", 0), num("pos", 1), num("pos", 2)), num("rot", 2), r.get("scale").and_then(Json::num).unwrap_or(1.0) as f32);
        let (s, c) = (sk_sim::dmath::sin(rz), sk_sim::dmath::cos(rz));
        // the engine's z rotation turns clockwise seen from above: (x, y) -> (x cos + y sin, -x sin + y cos)
        let ms: Vec<(Vec3, f32)> = nif
            .furniture_markers()
            .into_iter()
            .map(|(o, h, _, _)| {
                let (x, y) = (o[0] as f32 * scale, o[1] as f32 * scale);
                (Vec3::new(pos.x + x * c + y * s, pos.y - x * s + y * c, pos.z + o[2] as f32 * scale), h + rz)
            })
            .collect();
        if !ms.is_empty() {
            out.insert(form, ms);
        }
    }
    out
}

/// The inn's hinged (not load) doors from the cell export beside its collision: (form, position, z angle, locked).
fn inn_doors(cell: &std::path::Path) -> Vec<(u32, Vec3, f32, bool, Option<u32>)> {
    use sk_sim::colimport::{parse_json, Json};
    let Some(dir) = cell.parent() else { return Vec::new() };
    let read = |n: &str| std::fs::read_to_string(dir.join(format!("{INN_SITE}-{n}.json"))).ok().and_then(|t| parse_json(&t).ok());
    let (Some(refs), Some(doors)) = (read("refs"), read("doors")) else { return Vec::new() };
    let mut out = Vec::new();
    for r in refs.get("refs").and_then(Json::arr).into_iter().flatten() {
        if r.get("type").and_then(Json::str) != Some("DOOR") || r.get("kind").and_then(Json::str) != Some("REFR") {
            continue;
        }
        let Some(form) = r.get("form").and_then(Json::str).and_then(|f| u32::from_str_radix(f, 16).ok()) else { continue };
        let info = doors.get("doors").and_then(|d| d.get(&format!("{form:08X}")));
        if matches!(info.and_then(|i| i.get("load")), Some(Json::Bool(true))) {
            continue;
        }
        let locked = matches!(info.and_then(|i| i.get("locked")), Some(Json::Bool(true)));
        // (mq-run round 154) the lock's key (ExtraLock's key form: 00093BCD's is 000990DF, Delphine's)
        let key = info.and_then(|i| i.get("lock")).and_then(|l| l.get("key")).and_then(Json::str).and_then(|k| u32::from_str_radix(k, 16).ok());
        let num = |k: &str, i: usize| r.get(k).and_then(Json::arr).and_then(|a| a.get(i)).and_then(Json::num).unwrap_or(0.0) as f32;
        out.push((form, Vec3::new(num("pos", 0), num("pos", 1), num("pos", 2)), num("rot", 2), locked, key));
    }
    out.sort_by_key(|d| d.0);
    out
}

/// detection.txt's pieces the inn's detection reads (docs/re/AI.md 11.7, 11.8).
#[derive(Default)]
pub struct DetectData {
    npcs: BTreeMap<u32, (sk_sim::ai::autocalc::Acbs, Option<sk_sim::ai::autocalc::Class>, Option<sk_sim::ai::autocalc::Race>)>,
    cell: Option<sk_sim::ai::lighting::CellLighting>,
    hdr: Option<sk_sim::ai::lighting::Hdr>,
}

impl DetectData {
    pub fn parse(text: &str, npcs: &[u32]) -> DetectData {
        use sk_sim::ai::lighting::{interior_imagespace, parse_cell, parse_imagespace};
        let cell = parse_cell(text, INN_CELL);
        // the inn has no room markers (world.txt), so no room imagespace: the cell's XCIM (AI.md 11.8)
        let hdr = cell.as_ref().and_then(|c| interior_imagespace(None, c)).and_then(|i| parse_imagespace(text, i));
        DetectData { npcs: npcs.iter().filter_map(|&n| sk_sim::ai::autocalc::parse_npc(text, n).map(|d| (n, d))).collect(), cell, hdr }
    }
}

/// The stamp of a tick's NPC batch (45 units a second, the games' interpolation clock): the tick's OWN time, not the
/// call's. One `advance` call that catches up after a stalled pass runs many ticks; stamped with the call's `elapsed`
/// they all carried one stamp, and a game's buffer keeps one pose a stamp: the catch-up's motion was lost and the NPC
/// stood, then jumped (mq-run round 346, sc-door-server-npc-away). `ticks` is the count after this tick. A sim further
/// behind than one call's catch-up (108 ticks) stamps as that far behind, no further (as before for the rest).
pub fn batch_stamp(elapsed: f64, ticks: Tick) -> u32 {
    let due = (elapsed * TICK_HZ as f64) as Tick;
    let behind = due.saturating_sub(ticks).min(108) as f64 / TICK_HZ as f64;
    ((elapsed - behind).max(0.0) * 45.0) as u32
}

/// (r1086, SK_PLACE_AT_STAMP) The time of a region that has run `ticks`, on the same clock: its own tick's, whole (not the call's
/// `elapsed`, which a call between two ticks has a part of a tick later); one further behind than a call catches up, as `batch_stamp`.
pub fn batch_secs(elapsed: f64, ticks: Tick) -> f64 {
    let due = (elapsed * TICK_HZ as f64) as Tick;
    ticks.max(due.saturating_sub(108)) as f64 / TICK_HZ as f64
}

impl Region {
    /// (mq-run round 130) The levels the players' games told (their PlayerState), for the party level (sk_sim::party::effective_level).
    pub fn party_levels(&self) -> Vec<u16> {
        let state = &self.state;
        state.entities.values().filter(|e| e.kind == Kind::Player && e.has(flag::STATE_KNOWN)).filter_map(|e| state.ext.players.get(&e.id).map(|r| r.level)).collect()
    }
}

/// An NPC's Sneak skill: as written (DNAM), or auto-calculated (ACBS 0x10) at its level for the party's effective level
/// (coop-combat.md 4b) over the players present.
fn npc_sneak(state: &State, wd: &WorldData, dd: &DetectData, base: u32) -> Result<f32, String> {
    match (wd.npc_flags.get(&base).is_some_and(|f| f & 0x10 != 0), dd.npcs.get(&base)) {
        (true, Some((acbs, class, race))) => {
            let levels: Vec<u16> = state.entities.values().filter(|e| e.kind == Kind::Player && e.has(flag::STATE_KNOWN)).filter_map(|e| state.ext.players.get(&e.id).map(|r| r.level)).collect();
            let l = sk_sim::party::effective_level(&levels).ok_or("the player's level (no game has reported it): auto-calculated NPCs scale with it")?;
            let s = sk_sim::ai::autocalc::auto_calc(acbs, class.as_ref(), race.as_ref(), sk_sim::ai::autocalc::level(acbs, l), false, &sk_sim::ai::autocalc::ENGINE);
            Ok(s.skill(sk_sim::ai::autocalc::SNEAK) as f32)
        }
        (true, None) => Err(format!("{base:08X}'s auto-calc data (detection.txt NS/CL/RS lines)")),
        (false, _) => wd.npc_sneak(base),
    }
}

/// An NPC's detection of a player (`Actor::CalculateDetection`, ai/detection.rs, docs/re/AI.md 11) from the server's
/// data: (level, lost), or every input it lacks, named, never guessed.
fn detect(state: &State, world: &mut dyn World, wd: &WorldData, dd: &DetectData, bases: &BTreeMap<u32, u32>, npc: EntityId, player: EntityId) -> Result<(i32, bool), String> {
    use sk_sim::ai::detection::{light_level, light_value, LightInputs, ENGINE};
    let (Some(n), Some(p)) = (state.entities.get(&npc), state.entities.get(&player)) else { return Err("no such actor".into()) };
    // what the player's game reported (features/players.rs; zeros until it has)
    let pr = state.ext.players.get(&player).copied().unwrap_or_default();
    let mut missing: Vec<String> = Vec::new();
    // the detector's Sneak: as written, or auto-calculated at the party's level
    let base = bases.get(&n.form).copied().unwrap_or(0);
    let detector_sneak = match npc_sneak(state, wd, dd, base) {
        Ok(v) => v,
        Err(e) => {
            missing.push(e);
            0.0
        }
    };
    if !p.has(flag::STATE_KNOWN) {
        missing.push("the player's sneak state and skill (its game hasn't reported them)".into());
    }
    let Some(cell) = dd.cell.as_ref() else {
        missing.push("the inn's lighting (detection.txt CX line)".into());
        return Err(missing.join("; "));
    };
    // Sky +0xCC indoors: no room markers in the inn and Sky's own template is the cell's: the cell's (AI.md 11.8)
    let ambient = sk_sim::ai::lighting::interior_ambient(None, None, cell);
    let factor = match dd.hdr {
        Some(h) => h.directional_factor(),
        None => {
            missing.push("the inn's imagespace (detection.txt IM line)".into());
            0.0
        }
    };
    // the player's light value at its eye: the inn's non-shadow lights, the shadow lights that reach it, the directional
    let (lights, dir) = wd.cell_lights(INN_CELL);
    let eye = p.pos.add(Vec3::new(0.0, 0.0, 120.0));
    let mut li = LightInputs { lights: Vec::new(), shadow_lights: Vec::new(), directional: dir, directional_reaches: false, directional_factor: factor, interior: true };
    for (l, shadow) in lights {
        if shadow {
            let reaches = l.pos.sub(eye).len() < l.radius && world.line_of_sight(l.pos, eye);
            li.shadow_lights.push((l, reaches));
        } else {
            li.lights.push(l);
        }
    }
    let value = light_value(true, eye, &li);
    let light = light_level(value, false, false, ambient, &ENGINE);
    // RequestLOS (AI.md 11, ai/detection.rs request_los): the NPC's eye to the player's torso, head, feet
    use sk_sim::ai::detection::{calculate, request_los, Body, RayHit, ScoreInputs, Situation, DEFAULT_EYE_HEIGHT_VR};
    let npc_body = wd.actor_body(base, Some(n.form));
    let player_body = wd.npc_bounds.get(&0x7).zip(wd.race_height.get(&pr.race)).map(|(&(lo, hi, nam6), &(m, f))| (lo[2], hi[2], if pr.female { f } else { m } * nam6));
    if npc_body.is_none() {
        missing.push(format!("{base:08X}'s bounds and race height (world.txt NB/RH lines)"));
    }
    if player_body.is_none() {
        missing.push("the player's body (the player base 0x7's bounds, its race's height: NB/RH lines and pstate's race)".into());
    }
    if !missing.is_empty() {
        return Err(missing.join("; "));
    }
    let ((nlo, nhi, nscale), (plo, phi, pscale)) = (npc_body.unwrap(), player_body.unwrap());
    let det = Body { pos: n.pos, scale: nscale, bound_min_z: nlo, bound_max_z: nhi, sneaking: false, head_node: None, torso_node: None, character: true, is_player: false };
    let tgt = Body { pos: p.pos, scale: pscale, bound_min_z: plo, bound_max_z: phi, sneaking: p.has(flag::SNEAKING), head_node: None, torso_node: None, character: true, is_player: true };
    // CalculateDetection asks with a full circle (11.1); the sim's collision answers the pick ray (no actor bodies in it)
    let los = request_los(&det, n.yaw, &tgt, true, 2.0 * sk_sim::dmath::PI, DEFAULT_EYE_HEIGHT_VR, &mut |a, b| if world.line_of_sight(a, b) { RayHit::Nothing } else { RayHit::Other }) != 0;
    let moving = p.vel.len_xy() > 0.0;
    let si = ScoreInputs {
        detector_is_player: false,
        target_is_player: true,
        detector_sneak,
        target_sneak: pr.sneak_skill,
        target_size: 1, // every playable race is size 1, Medium (Skyrim.esm RACE DATA +64)
        los,
        in_view: false,
        distance: 0.0,
        light,
        detector_blindness: 0,
        target_invisible: false,
        target_equipped_weight: pr.equipped_weight,
        target_moving: moving,
        target_sneaking: p.has(flag::SNEAKING),
        // the sim has no magic effects yet: no blindness, invisibility or movement-noise effects (the actor values' bases)
        target_noise_mult: 1.0,
        target_running: p.has(flag::RUN),
        detector_sleeping: false,
        detector_in_combat: false,
        target_action_noise: 0,
        exterior: false,
        either_flying: false,
        detector_busy_in_combat: false,
        ambush: 0,
    };
    let sit = Situation { detector_pos: n.pos, target_pos: p.pos, detector_heading: n.yaw, los, ignores_events: true, event: None, projectiles: [None; 4] };
    let d = calculate(&sit, &si, &ENGINE);
    Ok((d.level, false))
}

/// The session clock's start when the server has no world clock (the game's own time isn't known to it then).
pub const SESSION_START_HOUR: f32 = 10.0;

/// (`far_walks`) A story actor its owner has not reported for this long (seconds) is unloaded in every game: the server walks it
/// (server rule: the games' NPC batches come several times a second for a loaded actor; a few seconds' gap is a cell change).
pub const FAR_WALK_QUIET: f64 = 10.0;

/// (the engine's path follower finishes a Travel at its goal; a radius-0 Location counts as reached within this of its centre)
pub const AWAY_ARRIVE: f32 = 150.0;

/// The story NPCs `region` does not drive whose owner reported them (`live`: its owner's last report, space and position): each one's quest-alias package that applies now
/// (`Region::away_package`), and whether a Travel one has arrived (the owner's report inside the Location: its radius, at least
/// AWAY_ARRIVE); `Region::note_away_package` turns that into Begin / End / Change for the packages' fragments. Only stacks with a
/// fragment are followed. MQ104 48 is Irileth's MQ104IrilethToFortExterior end (mq-run round 10 leg 4 held at 46).
/// A story actor's walk on its alias's own Travel package, run by the server (`alias_walks`): from where the server had it, to the
/// package's Location, done at the package's pace (scenes.rs `package_pace`, decompiled in mq-run round 35).
#[derive(Clone, Copy, Debug)]
pub struct AliasWalk {
    pkg: u32,
    /// the Location's reference (0: a place with no reference, the actor's editor location)
    dest: u32,
    /// where the walk ends (space, position)
    to: (u32, [f32; 3]),
    from: (u32, [f32; 3]),
    started: f64,
    done_at: f64,
    done: bool,
    /// (mq-run round 151) an Escort's walk: the distance within which it waits for the party (0: a walk that waits for nobody, timed
    /// by `done_at`); its route's length, how far along it is, and when it was last moved on
    wait: f32,
    total: f32,
    walked: f32,
    moved_at: f64,
    /// (an Escort's walk) where it has the actor now
    at: (u32, [f32; 3]),
    /// (an Escort's walk) its template's "Travel if player is outside this radius" (0: none): with no player that near, it travels on
    /// to its Destination alone
    alone: f32,
    /// (r1158, SK_ALIAS_WALK_ARRIVES) how long the walk has waited for its body
    held: f64,
}

/// Once a sim second: the story actors that hold a running quest's alias, that no game reports (no owner: the server's knowledge is
/// all there is), that the sim does not run and that no scene walks now: each one's alias package that applies (the engine's selection
/// over the alias stack, `away_package`) runs here when it is a Travel. The walk takes the package's pace from where the server has the
/// actor; at its end the server has the actor at the Location (`Model::arrive_quiet`: nothing is sent, every game's engine runs
/// its own copy's package while the server does not drive it); when the package changes on the way (a stage moved, a scene took
/// the actor) it is left as far along as it got (`Model::partway`), as the engine re-evaluates the package where the actor stands
/// (docs/re/AI.md 4.4: a scene action ending, an alias filled). mq-run round 38: FortGuard1 (000654F7) after scene 0004679B's stop
/// walks MQ101FortGuard1StayAtMarker6 (fast walk) as the engine walked him, and MQ101Scene4's patrol starts from Marker6, not from his
/// placed spot ~2800 units off (47 s in the replay). Returns the log lines.
pub fn alias_walks(region: &mut Region, st: &mut crate::story::Story, now: f64, live: impl Fn(u32) -> bool) -> Vec<String> {
    let mut log = Vec::new();
    let walking_in_scenes = st.scene_walkers();
    // (mq-run round 169, SK_SCENE_HOLD) the actors a playing scene holds (`held_by_scenes`): none of this function's rules (the
    // alias Travel, the leaving walk, the hand-over, the escort, the Sandbox/Follow walk, the take-back) moves one; the scene does
    region.scene_hold = if scene_hold_on() { held_by_scenes(Some(&*region), st) } else { Default::default() };
    let scene_hold = region.scene_hold.clone();
    let mut actors = st.alias_actors();
    let all: Vec<u32> = actors.iter().flat_map(|(_, v)| v.iter().copied()).collect();
    region.ensure_alias_packages(&all);
    // (r478, `story_alias_place`) a running quest's alias actor is the server's to walk: a game's report of it is not `live` here
    let alias_held: std::collections::BTreeSet<u32> = if story_alias_place() { actors.iter().map(|(f, _)| *f).collect() } else { Default::default() };
    let live = |f: u32| live(f) && !alias_held.contains(&f);
    // (mq-run round 158) one the region handed over that no running quest's alias holds any more (its quest ended while it was away):
    // walked by its own package list (`own_walk_package`, the empty alias stack) back to its own place; in the region's cell the sim
    // takes it back (`readmit_handed`). Before, it stayed handed until the story put it back in the inn.
    let held: std::collections::BTreeSet<u32> = actors.iter().map(|(f, _)| *f).collect();
    let orphans: Vec<u32> = if region.far_walks { region.handed.keys().copied().filter(|f| !held.contains(f) && !st.dead_stays(*f)).collect() } else { Vec::new() };
    for &f in &orphans {
        if region.handed_orphans.insert(f) {
            log.push(format!("sim: {f:08X} is handed over and no running quest's alias holds it: its own packages walk it home"));
        }
    }
    region.handed_orphans.retain(|f| orphans.contains(f));
    actors.extend(orphans.iter().map(|&f| (f, Vec::new())));
    // (r584, SK_PATROL_OTHER_SPACE) one the story moved (a script's MoveTo, a load door, a seed or reload: the model's `ref_cell`) out of
    // its editor space, that holds no running quest's alias, and whose own package's place is in another space than the one it stands
    // in: the engine runs its own list as a low-process actor's (docs/re/AI.md 22.1, the far walk), so the server walks it there. Leg 11/12
    // (batch-1210-1900): MQ206's MoveTo 0010C04B left Arngeir outside High Hrothgar, nothing on the server walked him, a game's engine
    // walked him in and the server took its word. Bounded: only references the story placed (`ref_cell`, ordered) outside their editor
    // space; the package is chosen only for those.
    let moved = if region.far_walks && crate::interiors::patrol_other_space_on() { moved_away(region, st, &held, &orphans, &mut log) } else { Vec::new() };
    for &f in &moved {
        if region.moved_walkers.insert(f) {
            log.push(format!("sim: {f:08X} is where the story moved it, outside its own package's space, and no running quest's alias holds it: its own packages walk it"));
        }
    }
    region.moved_walkers.retain(|f| moved.contains(f));
    actors.extend(moved.iter().map(|&f| (f, Vec::new())));
    let keep: std::collections::BTreeSet<u32> = actors.iter().map(|(f, _)| *f).collect();
    // (r1181, SK_DEAD_STAY) one that died on its walk stays where it fell; where no death gave its place, as far along as it had got
    let dead: Vec<(u32, AliasWalk)> = region.alias_walks.iter().filter(|(f, w)| !w.done && st.dead_stays(**f)).map(|(&f, &w)| (f, w)).collect();
    for (form, w) in dead {
        region.alias_walks.remove(&form);
        if st.model().fell.contains(&form) {
            log.push(format!("story: {form:08X}'s alias walk {:08X} is over: it is dead, and stays where it fell (SK_DEAD_STAY)", w.pkg));
        } else {
            cut_walk(st, form, &w, now, &mut log, "it is dead");
        }
    }
    // (an actor no longer in a running quest's alias: its walk stops where it got to)
    for (form, w) in region.alias_walks.clone() {
        if !keep.contains(&form) && !w.done {
            cut_walk(st, form, &w, now, &mut log, "its alias is not filled any more");
        }
    }
    region.alias_walks.retain(|f, _| keep.contains(f));
    region.away_driven.retain(|f| keep.contains(f));
    // (mq-run round 151, SK_AWAY_HANDOVER) one the story took away and has back in the region's cell (its walk back ended there, a
    // script's MoveTo: MQ201's Delphine in the inn) comes back into the sim at the story's place
    if crate::norun::disabled_no_driver_on() {
        sim_lets_go_disabled(region, st, now, &mut log); // (r1002)
    }
    readmit_handed(region, st, &live, &mut log);
    for (form, stack) in actors {
        if scene_hold.contains(&form) {
            // (a walk it was on stops where it got to; the alias rules take it on from where the scene leaves it)
            if let Some(w) = region.alias_walks.remove(&form).filter(|w| !w.done) {
                cut_walk(st, form, &w, now, &mut log, "a playing scene holds it");
            }
            continue;
        }
        // (an NPC the region drives but whose story place is in another space -- Delphine at Kynesgrove after the mound, the inn's sim
        // holding her -- is away from it: the far walk is hers until she is back in the region's cell)
        let mut away = region.far_walks && st.ref_place(form).is_some_and(|(s, _)| s != region.cell);
        // (mq-run round 144, SK_LEAVING_WALKS) a driven NPC whose alias Travel goes to another space leaves the region's cell: the walk is
        // the server's far walk from where the story has it (MQ106: Delphine from the inn to Kynesgrove's mound after 50, her
        // MQ106DelphineScript.OnLocationChange 80 on arrival; the inn's sim cannot walk her out of its one cell)
        if !away && region.far_walks && region.driven(form) && !live(form) && leaving_walks() {
            let (cell, _) = st.place_of(form);
            away = region
                .away_package(form, st.base_of(form), cell, &stack)
                .ok()
                .and_then(|(pkg, loc)| {
                    // (r1121: not a cell, PLDT 1: the region walks him to its load door itself, `Region::cell_location`)
                    let (t, v, _) = loc.filter(|l| l.0 != 1)?;
                    walk_dest(st, form, pkg, t, v)
                })
                .is_some_and(|(_, to)| to.0 != region.cell);
        }
        // (mq-run round 151, SK_AWAY_HANDOVER) the story has it in another space: it leaves the region's sim (through the door, as the
        // engine's actor leaves a cell), so the sim neither steps it nor runs its packages and scenes there: one of it, where the story has
        // it. Leg 6 (round 142/150): the inn's sim kept Delphine at (-1009,207) and ran her escort and mound scene packages there while
        // the story had her on the road to Kynesgrove.
        // (mq-run round 158) only once the story's place of it is in another space: a leaving walk still in the region's own cell (the
        // escort's route through the inn, a scene in the inn walking her) is not a hand-over. Leg 6 (round 154, 534-572 s): the
        // leaving rule handed Delphine over while the story had her in the inn (000133C6) and MQ106IntroScene walked her; the take-back
        // a second later put her at the story's stale place (her editor spot) and her escort restarted from 0, every second.
        let story_away = st.ref_place(form).is_some_and(|(s, _)| s != region.cell);
        if region.driven(form) && away && story_away && !live(form) && away_handover() {
            if let Some(h) = region.release(form) {
                let to = st.ref_place(form).map(|(s, _)| s).unwrap_or(0);
                if let Some(p) = st.ref_place(form) {
                    region.handed_from.insert(form, p);
                }
                *region.handed_count.entry(form).or_insert(0) += 1;
                log.push(format!(
                    "sim: {form:08X} leaves the region's sim at ({:.0}, {:.0}, {:.0}): the story has it going to another space ({to:08X}); the server's far walk has it until the story brings it back",
                    h.0.pos.x, h.0.pos.y, h.0.pos.z
                ));
                region.handed.insert(form, h);
            }
        }
        if region.driven(form) && away && !live(form) && away_places_story() {
            region.away_driven.insert(form);
        } else {
            region.away_driven.remove(&form);
        }
        if (region.driven(form) && !away) || live(form) || st.ref_place(form).is_none() {
            region.alias_walks.remove(&form);
            continue;
        }
        // (mq-run round 194, `SK_DISABLED_STAND`, default on; 0 off) a disabled reference is not processed: the engine runs no AI
        // package for it, so it walks nowhere until a script enables it. Leg 11 (batch-1201-2203): Hakon 0004423D (initially
        // disabled; MQ206 20's Fragment_4 enables him) walked his alias's MQ206HakonToMarker1 00044240 to 000CAF69 at the server's
        // start, through MQ206SetStage32's box 000CAF70 before its prereq stage 20; MQ206BattleScene's phase 0 Patrol 000CAF6A then
        // started at its own start node, never crossed the box, and 32 (the phase's end) never came: 18 minutes at MQ206 30.
        if disabled_stand() && !st.ref_enabled(form) {
            if let Some(w) = region.alias_walks.remove(&form).filter(|w| !w.done) {
                cut_walk(st, form, &w, now, &mut log, "it is disabled");
            }
            if region.away_why.insert((form, "disabled".to_string())) {
                log.push(format!("story: {form:08X} is disabled: no alias package walks it (the engine processes no disabled reference)"));
            }
            continue;
        }
        if walking_in_scenes.contains(&form) {
            if let Some(w) = region.alias_walks.remove(&form).filter(|w| !w.done) {
                cut_walk(st, form, &w, now, &mut log, "a scene walks it now");
            }
            continue;
        }
        let (cell, _) = st.place_of(form);
        // (the alias stack first, as the engine selects; with `far_walks` the NPC's own list after it when no alias package applies:
        // a low-process actor walks whatever package it is on, docs/re/AI.md 22.1)
        let picked = region.away_package(form, st.base_of(form), cell, &stack);
        if let Err(e) = &picked {
            // (once per actor and reason: why no alias package is walked for it; round 64, alias_walk_end's Irileth)
            if region.away_why.insert((form, format!("walk: {e}"))) {
                log.push(format!("story: {form:08X} (no game reports it): no alias package walked: {e}"));
            }
        }
        let chosen = picked.ok().or_else(|| region.far_walks.then(|| region.own_walk_package(form, st.base_of(form), cell, &stack)).flatten());
        // (mq-run round 153, SK_AWAY_HOLD_WALKS) an alias Sandbox or Follow with no Location of its own: the Sandbox's input 00 (its
        // walk-in, as `own_walk_package` walks an NPC's own list) and the Follow's target (its Max Radius), walked as a Travel is
        let chosen = chosen.map(|(pkg, loc)| (pkg, loc.or_else(|| away_hold_walks().then(|| region.hold_location(pkg)).flatten())));
        // (r945, SK_ALIAS_PATROL_WALKS) an alias's Patrol whose route is in another space than the story has him in: the walk to its start
        let chosen = chosen.map(|(pkg, loc)| (pkg, loc.or_else(|| region.alias_patrol_location(st, form, pkg))));
        let travel = chosen.and_then(|(pkg, loc)| {
            let (t, v, r) = loc?;
            let (dest, to) = walk_dest(st, form, pkg, t, v)?;
            // (r1121, SK_WALK_TO_CELL) in the cell already: inside its Location wherever he stands, no walk (one begun goes on to its end)
            if t == 1 && st.ref_place(form).is_some_and(|(s, _)| s == to.0) && !region.alias_walks.get(&form).is_some_and(|w| w.pkg == pkg) {
                return None;
            }
            Some((pkg, dest, to, r))
        });
        if let (Some((pkg, loc)), None) = (chosen, travel) {
            // (once per actor and package: the package applies but is no walk the server runs: its Location unresolved, or not a Travel)
            if region.away_why.insert((form, format!("no walk {pkg:08X}"))) {
                log.push(format!("story: {form:08X} (no game reports it) is on {pkg:08X}: not a walk the server runs (its Location {loc:?})"));
            }
        }
        // (bench irileth-walk-end, SK_WALK_BY_BODY) a walk whose body a region has is that body's: no clock ends it
        let trip = match walk_of_its_body(region, st, form, now, travel, &mut log) {
            Some(BodySays::Has) => continue,
            Some(BodySays::Leaves(trip)) => trip,
            None => 0.0,
        };
        // (r659, the alias-walk hold: SK_ALIAS_WALK_HOLDS until r768) a Travel's walk keeps its actor's place at the walk's start until
        // it ends (round 235), and a game's report of a held walker is refused: so a place off the start mid-walk is a MoveTo (a
        // script's, the server's own placement: `Story::place`). The engine re-paths its Travel from where the MoveTo put it
        // (docs/re/AI.md 4.4, as `cut_walk` says); the server's walk did not: the gym's `moveto 0001A67F 0001B1F1` (batch-1212-0117) left
        // Irileth's walk running from Dragonsreach while every game had her at Whiterun's gate. The walk starts again from there (an
        // Escort's moves its own place).
        if let Some(w) = region.alias_walks.get(&form).copied().filter(|w| !w.done && w.wait <= 0.0) {
            if st.ref_place(form).is_some_and(|(s, p)| s != w.from.0 || dist3(&p, &w.from.1) > CUT_WALK_MOVED) {
                region.alias_walks.remove(&form);
                log.push(format!("story: {form:08X}'s alias Travel {:08X} starts again from where it was moved to (a MoveTo mid-walk)", w.pkg));
            }
        }
        let old = region.alias_walks.get(&form).copied();
        match (old, travel) {
            // (round 153: a Follow's walk that ended is walked again once its target has moved past the radius from where it ended)
            (Some(w), Some((pkg, _, to, r))) if w.pkg == pkg && !(w.done && region.is_follow(pkg) && (w.to.0 != to.0 || dist3(&w.to.1, &to.1) > r.max(300.0))) => {
                let w = match w.wait > 0.0 && !w.done {
                    true => {
                        let pace = region.package_pace(pkg).max(1.0);
                        let body = region.escort_bodies.get(&form).copied().filter(|b| crate::walkbody::escort_by_body_on() && st.ref_place(form).is_some_and(|p| p.0 == b.0));
                        let w = match body {
                            Some(at) => escort_follows_body(st, form, w, now, at, r),
                            None => escort_step(st, form, w, now, pace),
                        };
                        region.alias_walks.insert(form, w);
                        w
                    }
                    false if !w.done => {
                        let w = alias_walk_waits(st, form, w, now, &mut log);
                        region.alias_walks.insert(form, w);
                        w
                    }
                    false => w,
                };
                if !w.done && now >= w.done_at {
                    // (r1123) an Escort's body is where its walk got to, the radius short already: it ends there
                    if w.wait > 0.0 && w.dest != 0 && r > 0.0 && st.model().travel_ends_in_radius {
                        if let Some(dest_at) = st.ref_place(w.dest) {
                            let end = crate::papyrus::model::WalkEnd { dest_at, from: w.from, radius: r, end: w.at, back: r };
                            st.model_mut().walk_ends.insert((form, w.dest), end);
                        }
                    } else if w.wait <= 0.0 && !st.model().walk_ends.contains_key(&(form, w.dest)) {
                        st.model_mut().plan_walk_end(form, w.from, w.dest, r); // (a walk restored from a save has no planned end yet)
                    }
                    if w.dest != 0 && region.moved_walkers.contains(&form) {
                        // (r584) one the story moved away from its package's space: no game was walking it there, so every game is
                        // told where it arrived (the MoveTo each engine runs takes it out of the space it was in on every screen)
                        st.model_mut().arrive(form, w.dest);
                    } else if w.dest != 0 {
                        st.model_mut().arrive_quiet(form, w.dest);
                    } else if region.moved_walkers.contains(&form) {
                        // (r588) the same for one whose walk ends at its editor location (a "near editor location" package: no
                        // reference to MoveTo): every game is told with MoveToMyEditorLocation. Leg 07 (r588): MQ201Party's stop let
                        // 000198A9 / 000198B6 walk home on DefaultSleepEditorLoc24x8, and no game heard of the walk's end
                        st.model_mut().arrive_editor(form, w.to.0, w.to.1);
                    } else {
                        st.model_mut().place_in(form, w.to.0, w.to.1);
                    }
                    // (back in the region's cell: its sim drives it again from where the walk ended)
                    if region.driven(form) && w.to.0 == region.cell {
                        region.place_driven(form, st.ref_place(form).filter(|p| p.0 == w.to.0).map_or(w.to.1, |p| p.1), 0.0); // (r1123: where it ended)
                    }
                    let told = match (w.dest, region.moved_walkers.contains(&form)) {
                        (_, false) => "",
                        (0, true) => "; every game told (MoveToMyEditorLocation)",
                        (_, true) => "; every game told (MoveTo)",
                    };
                    log.push(format!("story: {form:08X} at the end of its alias Travel {pkg:08X} to {:08X} in {:08X} ({:.0} s, the server's walk{told}{})", w.dest, w.to.0, w.done_at - w.started, if w.held > 0.5 { format!("; its clock stood still {:.1} s for its body", w.held) } else { String::new() }));
                    region.alias_walks.insert(form, AliasWalk { done: true, ..w });
                    // (its End fragment, as the engine runs it on arrival: no game reports the actor, so the server's walk is the only
                    // arrival there is. MQ104 48 is Irileth's MQ104IrilethToFortExterior end, PF_..._0005C9EB: mq-run round 55, leg 4's
                    // replay had her at the fort at 218 s and 48 only by the run's report at 544 s)
                    // (r945: a Patrol at its start has not ended, it begins)
                    if st.package_has(pkg, crate::papyrus::model::PackageWhen::End) && !region.is_patrol(pkg) {
                        region.note_away_package(form, pkg, true);
                    }
                }
            }
            (old, travel) => {
                // (a new package whose walk goes to the same place -- her inn-services Sandbox taking over from the inn Sandbox at
                // its hour, both near her editor location -- keeps the path she is on: the engine's Travel re-paths only when the
                // Location's centre moved past fAIMoveDistanceToRecalcTravelPath, 300, docs/re/AI.md 7)
                // (and one whose place is elsewhere in the same space, the walk not yet in it: Kynesgrove to the inn, her schedule
                // moving from inn services to supper to bed on the way; the engine re-paths from where she is, and the road to that
                // space is the same: the walk's time is kept, an approximation inside the destination's space)
                if let (Some(w), Some((pkg, dest, to, _))) = (old.filter(|w| !w.done && region.far_walks), travel) {
                    let not_there_yet = st.ref_place(form).is_some_and(|(s, _)| s != to.0);
                    if w.to.0 == to.0 && (dist3(&w.to.1, &to.1) <= 300.0 || not_there_yet) {
                        if w.wait <= 0.0 {
                            st.model_mut().plan_walk_end(form, w.from, dest, travel.map_or(0.0, |t| t.3)); // (r1123) its own radius
                        }
                        region.alias_walks.insert(form, AliasWalk { pkg, dest, to, ..w });
                        log.push(format!("story: {form:08X}'s walk goes on under {pkg:08X} (the same place as {:08X}'s)", w.pkg));
                        continue;
                    }
                }
                if let Some(w) = old.filter(|w| !w.done) {
                    cut_walk(st, form, &w, now, &mut log, "its package changed");
                }
                region.alias_walks.remove(&form);
                let Some((pkg, dest, to, radius)) = travel else { continue };
                let Some(from) = st.ref_place(form) else { continue };
                let Some(d) = st.model().walk_length(from, to) else {
                    // (r1121) said, once an actor and package: before, a walk with no way through the doors was silent
                    if region.away_why.insert((form, format!("no way {pkg:08X}"))) {
                        log.push(format!("story: {form:08X} (no game reports it) is on {pkg:08X}: no way through the load doors known from {:08X} to {:08X}: not walked", from.0, to.0));
                    }
                    continue;
                };
                // (r659, the alias-walk hold: SK_ALIAS_WALK_HOLDS until r768) timed on the navmesh where a leg has a path
                // (`nav_walk_length`), as the engine walks; else the straight legs through the doors
                let d = nav_walk_length(st, from, to).unwrap_or(d);
                let pace = region.package_pace(pkg).max(1.0) as f64;
                let secs = ((d - radius.max(0.0)).max(0.0)) as f64 / pace;
                let done = secs <= 0.0;
                let wait = region.escort_of(pkg).map_or(0.0, |(_, w)| w.max(1.0));
                let total = (d - radius.max(0.0)).max(0.0);
                // (an Escort's walk ends when its route is walked, not at a time: the party it waits for sets the pace)
                let done_at = if wait > 0.0 && !done { f64::INFINITY } else { now + secs };
                // (a body's walk the party's trip moved on: `far_walks_jump`, from where the body was)
                let (started, done_at) = if wait > 0.0 { (now, done_at) } else { (now - trip, done_at - trip) };
                let alone = region.packages.escort_alone(pkg).unwrap_or(0.0).max(0.0);
                if wait <= 0.0 {
                    st.model_mut().plan_walk_end(form, from, dest, radius); // (r1123, SK_TRAVEL_ENDS_IN_RADIUS)
                }
                region.alias_walks.insert(form, AliasWalk { pkg, dest, to, from, started, done_at, done, wait, total, walked: 0.0, moved_at: now, at: from, alone, held: 0.0 });
                if wait > 0.0 && !done {
                    log.push(format!("story: {form:08X} escorts the party on its alias's {pkg:08X} to {dest:08X} in {:08X} ({total:.0} units at {pace:.1} a second, waiting while no player is within {wait:.0}; no game reports it)", to.0));
                }
                if st.package_has(pkg, crate::papyrus::model::PackageWhen::Begin) || st.package_has(pkg, crate::papyrus::model::PackageWhen::End) {
                    region.note_away_package(form, pkg, done && !region.is_patrol(pkg)); // (its Begin now; a walk of no length ends at once)
                }
                if !done && wait <= 0.0 {
                    log.push(format!("story: {form:08X} walks its alias Travel {pkg:08X} to {dest:08X} in {:08X} ({d:.0} units at {pace:.1} a second: {secs:.0} s; no game reports it)", to.0));
                }
            }
        }
    }
    let walks = &region.alias_walks;
    region.by_body.retain(|f, t| walks.get(f).is_some_and(|w| !w.done && w.pkg == t.pkg));
    // (r1101, 12-28) one whose body would not come (`Say::Stuck`) is let go by its region in this look, not at the region's next offer: the
    // story actors' turn after this look makes it their puppet for the walk just made. Before, that turn still found the region driving it
    // and left it, the region let go after it, and nobody had 0003A1D6 for a step (leg 07, 1622.4 s, build 474's proof).
    region.body_let_go.extend(region.by_body.iter().filter(|(_, t)| t.gave_up).map(|(&f, _)| f));
    log
}

/// (bench irileth-walk-end) `walk_of_its_body`'s word.
enum BodySays {
    /// the walk is its body's: nothing else judges it in this pass
    Has,
    /// the region's body has it no more: a walk by the clock begins where the body was left, so many seconds of a party's trip along
    Leaves(f64),
}

/// (bench irileth-walk-end, walkbody.rs `SK_WALK_BY_BODY`) `form`'s walk where a region has its body (`Region::walk_bodies`) on the walk's
/// package: the story's place follows the body (`sync_walk_bodies`, each pass) and the walk ends where and when the body arrives, with the
/// package's End. An Escort's walk is not judged here (it has the party's pace, and a region that runs one has it alone: `escort_driven`).
fn walk_of_its_body(region: &mut Region, st: &mut crate::story::Story, form: u32, now: f64, travel: Option<(u32, u32, (u32, [f32; 3]), f32)>, log: &mut Vec<String>) -> Option<BodySays> {
    use crate::walkbody::{ByBody, Say};
    let w = region.alias_walks.get(&form).copied().filter(|w| !w.done && w.wait <= 0.0)?;
    let (pkg, _, to, radius) = travel.filter(|t| t.0 == w.pkg)?;
    let body = region.walk_bodies.get(&form).copied();
    let known = region.by_body.get(&form).copied().filter(|t| t.pkg == pkg);
    let leaves = |region: &mut Region, trip: f64| {
        region.alias_walks.remove(&form);
        region.by_body.remove(&form);
        Some(BodySays::Leaves(trip))
    };
    let mut t = match (known, body) {
        (Some(t), _) if t.gave_up => return None,
        (Some(t), _) if t.trip > 0.0 => {
            region.body_let_go.insert(form);
            return leaves(region, t.trip);
        }
        (Some(_), None) => {
            log.push(format!("story: {form:08X}'s walk {pkg:08X}: its region let its body go: the story walks it on from there (SK_WALK_BY_BODY)"));
            return leaves(region, 0.0);
        }
        (Some(t), Some(b)) if t.moved_by_story(st.ref_place(form), b.at) => {
            log.push(moved_mid_walk(form, pkg));
            region.body_let_go.insert(form);
            return leaves(region, 0.0);
        }
        (Some(t), Some(_)) => t,
        // (a body in another space than the story's place is one a MoveTo has left behind: its region lets it go now, or it walks on there and
        // the next load door on its way takes the story's place with it)
        (None, Some(b)) if st.ref_place(form).is_some_and(|p| p.0 != b.at.0) => {
            region.body_let_go.insert(form);
            return None;
        }
        (None, Some(b)) if b.pkg == pkg => {
            log.push(format!("story: {form:08X}'s walk {pkg:08X} is its body's, which the region of {:08X} has at ({:.0}, {:.0}, {:.0}): it ends where and when the body arrives (SK_WALK_BY_BODY)", b.at.0, b.at.1[0], b.at.1[1], b.at.1[2]));
            ByBody::new(&b, pkg, now)
        }
        _ => return None,
    };
    let b = body?;
    let say = t.look(&b, to, radius.max(AWAY_ARRIVE), now);
    region.by_body.insert(form, t);
    body_place(region, st, form, b.at);
    match say {
        Say::Walks => {
            if let Some(x) = region.alias_walks.get_mut(&form) {
                x.to = to;
            }
        }
        Say::Arrived | Say::Settled => {
            let how = match say {
                Say::Settled => format!("the server's walk: its body stands {:.0} units from it, a stand-in for its arrival", dist3(&b.at.1, &to.1)),
                _ => format!("the server's walk: its body's own arrival, {:.0} units from it", dist3(&b.at.1, &to.1)),
            };
            log.push(format!("story: {form:08X} at the end of its alias Travel {pkg:08X} to {:08X} in {:08X} ({:.0} s, {how})", w.dest, to.0, now - w.started));
            if let Some(x) = region.alias_walks.get_mut(&form) {
                (x.to, x.done) = (to, true);
            }
            if st.package_has(pkg, crate::papyrus::model::PackageWhen::End) && !region.is_patrol(pkg) {
                region.note_away_package(form, pkg, true);
            }
        }
        Say::Other => {
            log.push(format!("story: {form:08X}'s walk {pkg:08X}: its region has it on {:08X}: the story's clock has the walk from here (SK_WALK_BY_BODY)", b.pkg));
            return leaves(region, 0.0);
        }
        Say::Stuck => {
            log.push(format!("story: {form:08X}'s walk {pkg:08X}: its body {} at ({:.0}, {:.0}, {:.0}): the story walks it on from there and its region lets it go (a STAND-IN: the engine's Travel keeps asking for its path)",
                if b.held { "is held standing" } else { "has not come on for half a minute" }, b.at.1[0], b.at.1[1], b.at.1[2]));
            t.gave_up = true;
            region.alias_walks.remove(&form);
            region.by_body.insert(form, t); // (the walk made next has the same package: `walk_gave_up`)
            return Some(BodySays::Leaves(0.0));
        }
    }
    Some(BodySays::Has)
}

fn moved_mid_walk(form: u32, pkg: u32) -> String {
    format!("story: {form:08X}'s alias Travel {pkg:08X} starts again from where it was moved to (a MoveTo mid-walk; its region lets its body go)")
}

/// (`walk_of_its_body`) The story has `form` where its body is, and its walk goes on from there (its start: `cut_walk`, `alias_walks_now`).
fn body_place(region: &mut Region, st: &mut crate::story::Story, form: u32, at: (u32, [f32; 3])) {
    if st.ref_place(form).is_none_or(|(s, p)| s != at.0 || dist3(&p, &at.1) > 1.0) {
        st.server_moved(form, at.0, at.1);
    }
    if let Some(t) = region.by_body.get_mut(&form) {
        t.synced = st.ref_place(form);
    }
    if let (Some(w), Some(p)) = (region.alias_walks.get_mut(&form), st.ref_place(form)) {
        (w.from, w.at, w.done_at) = (p, p, f64::INFINITY);
    }
}

/// (r584) `alias_walks`' moved set: the actors the story placed (`ref_cell`, in form order) outside their editor space, alive, held by
/// no running quest's alias (`held`) nor handed home (`orphans`), whose own package (`own_walk_package`) has a place in another space
/// than the one the story has them in. The player is not one.
fn moved_away(region: &mut Region, st: &crate::story::Story, held: &std::collections::BTreeSet<u32>, orphans: &[u32], log: &mut Vec<String>) -> Vec<u32> {
    let cands: Vec<u32> = st.model().ref_cell.keys().copied()
        .filter(|&f| f != 0x14 && !held.contains(&f) && !orphans.contains(&f) && st.is_actor(f) && !st.is_dead(f))
        .filter(|&f| matches!((st.ref_place(f), st.editor_place(f)), (Some((s, _)), Some((e, _))) if s != e))
        .collect();
    cands.into_iter().filter(|&f| {
        let Some((space, _)) = st.ref_place(f) else { return false };
        let (cell, _) = st.place_of(f);
        region.ensure_own_list(st.base_of(f));
        let Some((pkg, Some((t, v, _)))) = region.own_walk_package(f, st.base_of(f), cell, &[]) else {
            if region.away_why.insert((f, "moved: no own walk".into())) {
                log.push(format!("sim: {f:08X} is outside its editor space ({space:08X}): its own list gives no walk the server runs (undecided, nothing fits, or another procedure)"));
            }
            return false;
        };
        let to = walk_dest(st, f, pkg, t, v);
        // (r1121) her package is one the server walks, and its Location gives it no place: said, once an actor and package. Before, this
        // was the one silent way to no driver
        if to.is_none() && walk_to_cell_on() && region.away_why.insert((f, format!("moved: no walk {pkg:08X}"))) {
            let why = match st.package_place(f, pkg, t, v) {
                Ok(crate::story::PackagePlace::Cell(c)) if c == space => format!("in cell {c:08X}, where the story has it"),
                Ok(crate::story::PackagePlace::Cell(c)) => format!("in cell {c:08X}, and its editor place is not in that cell"),
                Ok(crate::story::PackagePlace::Here) => format!("near where it stands (PLDT {t})"),
                Ok(crate::story::PackagePlace::At { .. }) => format!("PLDT {t}"),
                Err(e) => e,
            };
            log.push(format!("sim: {f:08X} is outside its editor space ({space:08X}) on its own package {pkg:08X}: no walk the server runs: its Location: {why}"));
        }
        to.is_some_and(|(_, to)| to.0 != space)
    }).collect()
}

/// (r945, `SK_ALIAS_PATROL_WALKS`, default on; 0: as before, he stands) An actor whose running quest's ALIAS puts him on a Patrol in
/// another space is walked to the Patrol's start by the server, as the engine moves a low-process actor on whatever package it is on
/// (docs/re/AI.md 22.1) and as `SK_PATROL_OTHER_SPACE` does for a Patrol of his own list. Origin: build 458's gym (p458-ambush-wake):
/// Nelkir 0001A67B, on DA08's alias Patrol 0002358A in Dragonsreach's hall 000165A3, the story has him in its quarters 00080C6A: "not a
/// walk the server runs", so no region of the party's cell was offered him, and he was KEPT with no driver in every scene.
pub fn alias_patrol_walks_on() -> bool {
    static ENV: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    ALIAS_PATROL_WALKS.get().unwrap_or_else(|| *ENV.get_or_init(|| std::env::var("SK_ALIAS_PATROL_WALKS").map_or(true, |v| v != "0")))
}
thread_local! {
    static ALIAS_PATROL_WALKS: std::cell::Cell<Option<bool>> = const { std::cell::Cell::new(None) };
}
/// (r945) Tests: `SK_ALIAS_PATROL_WALKS` for this thread alone (None: the environment's).
pub fn set_alias_patrol_walks(v: Option<bool>) {
    ALIAS_PATROL_WALKS.set(v);
}

/// (mq-run round 150, `SK_AWAY_PLACE_STORY`, default on; 0: off, the region's entity as before) Where the server tells the games it has
/// its NPCs (main.rs `tick_away_places`, the `shieldkin.npc place` stream): each NPC the region drives at its entity, except one the
/// story has in another space (`alias_walks`' `away`), which is at the story's place: one fact for every screen. Leg 6 (batch-1130-1418):
/// the story walked Delphine out to Kynesgrove's mound with the party while the inn's entity stood at (-1009,207): every game's
/// AwayAtServer moved its Delphine back into the inn ten times during the escort and the mound scene.
pub fn server_places(region: &Region, st: &crate::story::Story) -> Vec<(u32, u32, [f32; 3])> {
    let mut v: Vec<(u32, u32, [f32; 3])> = region.driven_places().into_iter().filter(|p| !region.away_driven.contains(&p.0)).collect();
    v.extend(region.away_driven.iter().filter_map(|&f| st.ref_place(f).map(|(s, p)| (f, s, p))));
    v
}

/// (r1002, norun.rs `SK_DISABLED_NO_DRIVER`) The sim lets go of an NPC the story has disabled (the engine processes no disabled reference): held
/// as a handed-over one, it walks nowhere (`SK_DISABLED_STAND`) and `readmit_handed` takes it back once the story enables it.
fn sim_lets_go_disabled(region: &mut Region, st: &mut crate::story::Story, now: f64, log: &mut Vec<String>) {
    for form in region.driven_npcs().into_iter().filter(|&f| !st.ref_enabled(f)).collect::<Vec<_>>() {
        if let Some(w) = region.alias_walks.remove(&form).filter(|w| !w.done) {
            cut_walk(st, form, &w, now, log, "it is disabled");
        }
        let Some(h) = region.release(form) else { continue };
        if let Some(p) = st.ref_place(form) {
            region.handed_from.insert(form, p);
        }
        log.push(format!("sim: {form:08X} is disabled by the story: the region's sim lets it go at ({:.0}, {:.0}, {:.0}) (SK_DISABLED_NO_DRIVER)", h.0.pos.x, h.0.pos.y, h.0.pos.z));
        region.handed.insert(form, h);
    }
}

/// (mq-run round 151) A handed-over NPC (`Region::handed`) the story has back in the region's cell, with no walk of its own still going
/// elsewhere: back into the sim at the story's place (`adopt`; one that its package selection no longer gives the sim stays out, said in
/// `legacy`).
fn readmit_handed(region: &mut Region, st: &crate::story::Story, live: &impl Fn(u32) -> bool, log: &mut Vec<String>) {
    let forms: Vec<u32> = region.handed.keys().copied().collect();
    for form in forms {
        let Some((space, pos)) = st.ref_place(form) else { continue };
        let leaving = region.alias_walks.get(&form).is_some_and(|w| !w.done && w.to.0 != region.cell);
        // (mq-run round 169) not while a playing scene holds it: the scene's walk (a Travel out of the region the hand-over gave it,
        // `SceneHost::start`) has it until it lets go, and the take-back is where the scene left it
        if space != region.cell || leaving || live(form) || region.scene_hold.contains(&form) || st.dead_stays(form) || crate::norun::disabled_no_driver_on() && !st.ref_enabled(form) {
            continue; // (r1002: nor while the story has it disabled)
        }
        let Some((mut e, base, cell)) = region.handed.remove(&form) else { continue };
        // (mq-run round 158) where it is: the story's place when the story moved it since the hand-over (its walk home); else the entity
        // stays where it left the sim (the story's place then is stale: her editor spot in leg 6)
        let moved = region.handed_from.remove(&form).is_none_or(|(s, p)| s != space || dist3(&p, &pos) > 1.0);
        let pos = if moved { pos } else { [e.pos.x, e.pos.y, e.pos.z] };
        e.pos = Vec3::new(pos[0], pos[1], pos[2]);
        e.vel = Vec3::ZERO;
        // (an unfinished Escort keeps its progress: taken back is not a new walk; anything else ends with the hand-over)
        if region.alias_walks.get(&form).is_none_or(|w| w.done || w.wait <= 0.0) {
            region.alias_walks.remove(&form);
        }
        let back = region.adopt(vec![(e, base, cell)], &|_, _| None);
        let whose = if moved { "the story's place" } else { "where it left the sim" };
        log.push(match back.contains(&form) {
            true => format!("sim: {form:08X} back in the region's sim at {whose} ({:.0}, {:.0}, {:.0})", pos[0], pos[1], pos[2]),
            false => format!("sim: {form:08X} is back in the region's cell, not driven: {}", region.legacy.get(&form).map_or("-", |s| s.as_str())),
        });
    }
}

/// (mq-run round 151) The NPCs the region handed over to the story's far walk (`Region::handed`): the server's puppets wherever the
/// story has them (main.rs and the replay hand them to `StoryActors::set_handed`).
pub fn handed_forms(region: &Region) -> Vec<u32> {
    region.handed.keys().copied().collect()
}

/// (mq-run round 158) How many times the region has handed `form` over to the story (`alias_walks`).
pub fn handovers(region: &Region, form: u32) -> u32 {
    region.handed_count.get(&form).copied().unwrap_or(0)
}

/// (mq-run round 151, `SK_AWAY_HANDOVER`, default on; 0: off, the region keeps driving its entity of an NPC the story took to another
/// space, as round 150 left it)
pub fn away_handover() -> bool {
    std::env::var("SK_AWAY_HANDOVER").map_or(true, |v| v != "0")
}

/// (mq-run round 150, 54848b74, `SK_AWAY_PLACE_STORY`, default on; 0: off) a driven NPC the story has in another space is told at the
/// story's place, not the region's entity (leg 6's AwayAtServer pulled Delphine back into the inn from MQ106 58)
fn away_places_story() -> bool {
    std::env::var("SK_AWAY_PLACE_STORY").map_or(true, |v| v != "0")
}
/// (mq-run round 153, `SK_AWAY_HOLD_WALKS`, default on; 0: off, an actor away from the sim on an alias Sandbox or Follow stays where
/// it was, as before). MQ203 75: Esbern on MQ203EsbernFollowDelphineToKarthspire 000A8D5B, then MQ203WaitNearKarthspire 000A8D69.
pub fn away_hold_walks() -> bool {
    std::env::var("SK_AWAY_HOLD_WALKS").map_or(true, |v| v != "0")
}

/// (mq-run round 341b) `SK_SIM_DOOR_SHUT`, default on: a door the sim's NPC opened on its walk is shut again by it once it is through
/// (sk-sim nav::follow::DoorsBehind; not decompiled: observed in gym batch-1205-0009, every game's NPC shut the inn door the
/// server's ledger kept open). 0: off (the door stays open, as before).
pub fn sim_door_shut() -> bool {
    std::env::var("SK_SIM_DOOR_SHUT").map_or(true, |v| v != "0")
}

/// (mq-run round 194) `SK_DISABLED_STAND`, default on; 0: off (a disabled story actor walks its alias packages as before)
pub fn disabled_stand() -> bool {
    std::env::var("SK_DISABLED_STAND").map_or(true, |v| v != "0")
}

/// `SK_ALIAS_WALK_ONE_JUDGE` (r824, 12-17; on by default since batch 450, =0 off): `away_packages` takes no arrival for a package the server walks itself
/// (`alias_walks`, not yet at its end); that walk's end is the one arrival. Build 449 (batch-1217-2346/b129815f,
/// region-ext-mq104-irileth-walk FAIL): since r768 an alias-walked actor is a held puppet, and main.rs feeds `away_packages` the held
/// puppet's place as if an owner reported it. Irileth's puppet came within 150 of the fort in the pass before her walk's clock was due:
/// `0001A67F (owner-reported) on its alias package 0005C9EB: 127 from 0005A6D2, arrives within 150: arrived, its End runs`, 48, the
/// stage's scene 000A3F58 started its own Travel 0005C9EB from the place the walk had kept (its start: the gate), the puppet jumped
/// 14,167 units back there on every screen and walked the 14 km again; the walk was `cut short 100%` and never logged its end.
pub fn alias_walk_one_judge() -> bool {
    // ON BY DEFAULT since batch 450 (=0 off): dev/r824 (batch-1218-0112/1dbea9dc, the switch on): region-ext-mq104-irileth-walk PASS, "at the
    // end of its alias Travel 0005C9EB to 0005A6D2 (66 s, the server's walk)", no jump; the race itself (an away check 0.3 s before the timer)
    // is tests/r824_alias_walk_one_judge.rs (red on the old path).
    std::env::var("SK_ALIAS_WALK_ONE_JUDGE").map_or(true, |v| v != "0") // (r824, 12-17)
}

/// The Follow template (PKCU 00019B2C: 00 Target to Follow, 01 Min Radius, 02 Max Radius).
const FOLLOW_TEMPLATE: u32 = 0x19B2C;

/// The generic ForceGreet template (PKCU 0003C1C4): input 08 is its "NPC Wait Location (NPC hangs out here)". Its tree is Stacked:
/// the two greet sequences (Travel to within 4B of the player, then ForceGreet; each needs the player inside the trigger location
/// 3E, the first also GetDetected), then Sandbox at 08 (when bool 28 is on), then Travel to 08.
const FORCEGREET_TEMPLATE: u32 = 0x3C1C4;
const FORCEGREET_WAIT_INPUT: u8 = 0x08;

/// (mq-run round 406, `SK_GREET_WAIT_WALKS`, default on; 0: off, an actor away from the sim on a ForceGreet package stays where it
/// is, as before) An away actor on a ForceGreet-template package walks to the package's own wait location (`hold_location`), as
/// the engine's does while no greet sequence applies. Leg 07 (batch-1207-0031, 435ad622): MQ201 35's MoveTo put Delphine at
/// DelphineRiverwoodStartMarker 0005F706 outside the Sleeping Giant's door; MQ201DelphineForcegreetInRiverwood 0005F705 waits at
/// 0010D9EF in the cellar (480), and the server said `is on 0005F705: not a walk the server runs (its Location None)`: she stood
/// outside for the 20 minutes the party waited in the cellar.
pub fn greet_wait_walks() -> bool {
    std::env::var("SK_GREET_WAIT_WALKS").map_or(true, |v| v != "0")
}

/// (mq-run round 144, `SK_LEAVING_WALKS`, default on; 0: off, a driven NPC's alias Travel out of the region's cell is the region's sim's
/// alone, as before, and never ends)
pub fn leaving_walks() -> bool {
    std::env::var("SK_LEAVING_WALKS").map_or(true, |v| v != "0")
}

/// (r478, `SK_STORY_ALIAS_PLACE`, default on; 0: off, an owner's report holds the walk as before) The place of an actor that fills a
/// running quest's alias is the server's: `alias_walks` walks it by its alias package from where the story put it (a MoveTo, a scene,
/// an earlier walk) whether or not a game owns it, and its arrival sets the story's place, which the conditions read (GetInCell,
/// GetDistance). A game's report never stops that walk: before, an owned actor's walk was left to its owner's engine while
/// `Model::set_live_positions` refused the owner's report in another space than the server's, so nobody moved the server's place.
/// Leg 07 (batch-1208-0522/5933fc18-1): MQ201 35's MoveTo put Delphine outside the Sleeping Giant, her owner's engine walked her in,
/// the server kept her outside, and MQ201DelphineIntroScene (GetInCell 000133C6 on her) sat in phase 0 for 1,250 s, holding her
/// from the carriage scene 00107838. Owners keep driving what their engines show; the story's place is the server's walk.
pub fn story_alias_place() -> bool {
    std::env::var("SK_STORY_ALIAS_PLACE").map_or(true, |v| v != "0")
}

/// (mq-run round 160) `SK_SCENE_SIM_HANDOFF` (default on; 0: off, the region's sim takes every scene package of an actor it drives,
/// as before): see `SceneHost::start`.
/// (r915, 12-21) `SK_TAKEOVER_STATE` (default on; 0: off): a region that takes an actor over starts it from what the server holds of it,
/// never from a blank entity: in the furniture the server's ledger has it in (`Region::takeover_seats`: the `furn` fact; a parked
/// entity's own seat), on that furniture's marker, seated, with no `furn 0` told and no walk. The engine's own rule then decides
/// (Sit / Sleep's update 0x140434B30, sk-sim ai::sitsleep: in its package's target the leaf succeeds; in another furniture it gets
/// up). Off, `adopt` made every actor a standing entity at the hand-over's place: build 457's Bleak Falls draugr, seated in its
/// sarcophagus 0003809A by the server's first look (r912), was told `furn 0` by its region 1.4 s later, stood at its placed spot 191
/// units away and walked back in on every screen (out/reports/r912/case-logs/commit1). interiors.rs `Held`, main.rs `takeover_held`.
pub fn takeover_state_on() -> bool {
    std::env::var("SK_TAKEOVER_STATE").map_or(true, |v| v.trim() != "0") // (r915, 12-21)
}

/// (r983, 12-23) `SK_LOAD_POSE` (default on; 0: off): an actor whose template-less package sits or lays it in furniture no walk ends in
/// starts in that furniture. The engine's rule (docs/re/AI.md 4.3.2, read r983): when an actor's cell loads, `AIProcess::InitActorAnimPose`
/// (0x14064BF30, SE 38154) runs its package's tree with the visitor `BGSVisitProceduresInitActorAnimPose`, which calls each procedure's
/// slot 11: into the furniture at once. Without it Act 1's six ambush sleepers (the frostbite spiders of Helgen's cave, Bleak Falls and
/// Ustengrav in their FrostSpiderAmbush01 on the ceiling, the 7,000 steps' ice wraith) were refused by every region and stood with no
/// driver at their placed spot (r980's census). Scope: only where the walk cannot end; one that can still walks in unless the server's
/// first look (r912, r915) had seated it.
pub fn load_pose_on() -> bool {
    match LOAD_POSE_HERE.with(|c| c.get()) {
        Some(v) => v,
        None => std::env::var("SK_LOAD_POSE").map_or(true, |v| v.trim() != "0"), // (r983, 12-23)
    }
}

thread_local!(static LOAD_POSE_HERE: std::cell::Cell<Option<bool>> = const { std::cell::Cell::new(None) });

/// (r983) A test's own answer for `load_pose_on` on this thread (None: the environment's).
pub fn set_load_pose_here(v: Option<bool>) {
    LOAD_POSE_HERE.with(|c| c.set(v));
}

/// (round 464, `SK_SEAT_KEEP`, default on; 0 off) `Region::seat_keep`
pub fn seat_keep_on() -> bool {
    std::env::var("SK_SEAT_KEEP").map_or(true, |v| v != "0")
}

/// (mq-run round 160, 965bba35, `SK_SCENE_SIM_HANDOFF`, default on; 0: off) a scene package the region's sim cannot run (an Activate,
/// a Travel out of the region) runs away from the sim
pub fn scene_sim_handoff() -> bool {
    std::env::var("SK_SCENE_SIM_HANDOFF").map_or(true, |v| v != "0")
}

/// (mq-run round 220, `SK_DRIVEN_FOLLOWS`, default on; 0: off, a region-driven NPC on a FollowPlayer stays in the region's cell when
/// the party leaves it, as before): see `alias_follows`.
pub fn driven_follows() -> bool {
    std::env::var("SK_DRIVEN_FOLLOWS").map_or(true, |v| v != "0")
}

/// The FollowPlayer template (PKCU 000750BE: 00 Target to Follow, 01 Min Radius, 02 Max Radius).
const FOLLOW_PLAYER_TEMPLATE: u32 = 0x750BE;

/// (mq-run round 144, `SK_FOLLOW_PLAYER_WALKS`, default on; 0: off, an actor no game reports stays where it was while its alias's
/// FollowPlayer package applies, as before)
pub fn follow_player_walks() -> bool {
    std::env::var("SK_FOLLOW_PLAYER_WALKS").map_or(true, |v| v != "0")
}

/// Once a sim second, beside `alias_walks`: the story actors that hold a running quest's alias, that no game reports and the sim does
/// not run, whose alias package that applies is a FollowPlayer on the player (Target to Follow `tgt=0,14`): when no player of the party
/// is within its Max Radius (input 02, default 450) in its space, the server has it beside the nearest player (in its own space
/// first, else the first player's space). The engine's follower keeps within Max Radius of the player and comes through a load door
/// with them; here it is placed at once (an APPROXIMATION: the walk's time and path are not modelled, the procedure is not
/// decompiled). Its new place is what `host::npc_location_tick` reads, so its location change runs its OnLocationChange:
/// MQ203EsbernScript's 20 (Riverwood) and 80 (Karthspire), round 140's report-only stages, Esbern on MQ203EsbernFollowPlayerToRiverwood
/// (00037BFB) and ..ToSkyHaven (00037BF6). Returns the log lines.
pub fn alias_follows(region: &mut Region, st: &mut crate::story::Story, live: impl Fn(u32) -> bool) -> Vec<String> {
    let mut log = Vec::new();
    if !follow_player_walks() {
        return log;
    }
    let party = st.model().party.clone();
    if party.is_empty() {
        return log;
    }
    // (mq-run round 156) a playing scene's actor runs the scene's packages, not its alias's FollowPlayer: round 123's rule
    // (SK_FOLLOW_SCENE_CAST) for `place_followers`, which this follow broke for leg 9's Esbern (put beside the party in Tamriel while
    // MQ202's search scene still had him at his trunks in the Warrens: the scene never ended, 200 never set)
    // (round 169) the one held set, the region's sim-run scene packages included
    let held = held_by_scenes(Some(region), st);
    for (form, stack) in st.alias_actors() {
        let away = region.far_walks && st.ref_place(form).is_some_and(|(s, _)| s != region.cell);
        if live(form) || held.contains(&form) {
            continue;
        }
        if region.driven(form) && !away {
            // (mq-run round 220, `SK_DRIVEN_FOLLOWS`) one the region drives, on a FollowPlayer on the player, with the whole party out
            // of the region's cell: the engine's follower comes through the load door with the player; the region's sim cannot (its
            // one cell; the runner has no Follow procedure, so the FollowPlayer tree's Travel near self failed and she stood). Leg 09
            // (batch-1202-0930): Delphine on MQ203DelphineFollowPlayerToSkyHaven 00037BF0 (MQ203 60..280) stayed in the inn on the
            // server while every game's engine walked her to Karthspire with the party. Now: beside the party (as `alias_follows`
            // places any other), and out of the region's sim (the hand-over, as `alias_walks`' at a door); `readmit_handed` takes her
            // back once the story has her in the region's cell again.
            if !driven_follows() || !away_handover() || party.iter().any(|(s, _)| *s == region.cell) {
                continue;
            }
            let Some(here) = st.ref_place(form) else { continue };
            let (cell, _) = st.place_of(form);
            let Ok((pkg, _)) = region.away_package(form, st.base_of(form), cell, &stack) else { continue };
            let Some(max) = region.packages.by_form.get(&pkg).and_then(follow_player_radius) else { continue };
            let Some(space) = follow_player_place(st, form, here, max, &party) else { continue };
            if let Some(h) = region.release(form) {
                if let Some(p) = st.ref_place(form) {
                    region.handed_from.insert(form, p);
                }
                *region.handed_count.entry(form).or_insert(0) += 1;
                log.push(format!(
                    "sim: {form:08X} leaves the region's sim at ({:.0}, {:.0}, {:.0}): it follows the player on {pkg:08X} and the party left {:08X}: beside the party in {space:08X}",
                    h.0.pos.x, h.0.pos.y, h.0.pos.z, region.cell
                ));
                region.handed.insert(form, h);
            }
            continue;
        }
        let Some(here) = st.ref_place(form) else { continue };
        let (cell, _) = st.place_of(form);
        let Ok((pkg, _)) = region.away_package(form, st.base_of(form), cell, &stack) else { continue };
        let Some(max) = region.packages.by_form.get(&pkg).and_then(follow_player_radius) else { continue };
        let Some(space) = follow_player_place(st, form, here, max, &party) else { continue };
        if region.away_why.insert((form, format!("follow {pkg:08X} {space:08X}"))) {
            log.push(format!("story: {form:08X} (no game reports it) follows the player on {pkg:08X}: beside the party in {space:08X} (from {:08X})", here.0));
        }
    }
    log
}

/// (round 213, out of `alias_follows`) A FollowPlayer package (template 000750BE) on the player (Target to Follow `tgt=0,14,0`): its Max
/// Radius (input 02, default 450); None for any other package.
pub fn follow_player_radius(p: &sk_sim::packages::Package) -> Option<f32> {
    if p.template != FOLLOW_PLAYER_TEMPLATE {
        return None;
    }
    let input = |id: u8| p.inputs.iter().find(|(i, _, _)| *i == id).map(|(_, _, v)| v.clone());
    if input(0).is_some_and(|v| v != "tgt=0,14,0") {
        return None; // (another target than the player)
    }
    Some(input(2).and_then(|v| v.trim_start_matches('f').parse::<f32>().ok()).filter(|&r| r > 0.0).unwrap_or(450.0))
}

/// (round 213, out of `alias_follows`) The follow's placement: when no player of the party is within `max` of `form` (at `here`) in its
/// space, `form` is put beside the nearest player in its own space, else the first player's. -> the space it was put in.
pub fn follow_player_place(st: &mut crate::story::Story, form: u32, here: (u32, [f32; 3]), max: f32, party: &[(u32, [f32; 3])]) -> Option<u32> {
    if party.iter().any(|(s, q)| *s == here.0 && dist3(q, &here.1) <= max) {
        return None;
    }
    let near = party
        .iter()
        .filter(|(s, _)| *s == here.0)
        .min_by(|a, b| dist3(&a.1, &here.1).total_cmp(&dist3(&b.1, &here.1)))
        .or(party.first())
        .copied();
    let (space, at) = near?;
    st.model_mut().place_in(form, space, [at[0] + 100.0, at[1], at[2]]).then_some(space)
}

/// (mq-run round 156) The actors a playing scene holds, whom no alias walk or follow moves: those its walks have away from the sim
/// (`walkers`) and, with `with_cast` (round 123, SK_FOLLOW_SCENE_CAST), every actor a playing scene names (`Story::scene_cast`'s
/// (scene, alias, reference)): the engine's scene package outranks the alias stack while the scene plays.
pub fn scene_held(walkers: std::collections::BTreeSet<u32>, cast: Vec<(u32, i32, u32)>, with_cast: bool) -> std::collections::BTreeSet<u32> {
    let mut held = walkers;
    if with_cast {
        held.extend(cast.into_iter().map(|c| c.2));
    }
    held
}

/// (mq-run round 169, `SK_SCENE_HOLD`, default on; 0: off, each mover asks only what it asked before: `place_followers` and
/// `alias_follows` the walkers and the cast, `alias_walks` the walkers, the hand-over, the take-back and the trip's jump nothing)
pub fn scene_hold_on() -> bool {
    std::env::var("SK_SCENE_HOLD").map_or(true, |v| v != "0")
}

/// (mq-run round 169) The one answer to "does a playing scene hold this actor?", which every mover of an NPC the server owns asks
/// (`place_followers`, `alias_follows`, `alias_walks` with its leaving walk, hand-over, escort and Sandbox/Follow walks,
/// `readmit_handed`, `far_walks_jump`): `scene_held` (the scenes' walkers away from the sim and, with SK_FOLLOW_SCENE_CAST, every
/// actor a playing scene's package action names) plus the actors the region's sim runs a scene's package on (`SceneHost::start`).
/// The engine's scene package outranks the alias stack while the scene plays (docs/re/AI.md 4.4); the scene's own actions (its
/// walks, Travel/Activate/Escort) still move it, and the alias rules resume from where the scene left it once it lets go.
/// (round 177) With SK_SCENE_HOLD on, the cast is the engine's hold: an actor a not-done package action of the scene's CURRENT phase
/// names (`Story::scene_hold_cast`), not every actor any phase names for the scene's whole run (`scene_cast`, round 169's stated
/// risk): MQ104's war council 00058F93 held Irileth through phase 22 (her Travel there done) and her MQ104IrilethToFortExterior,
/// whose end sets 48 and stops the scene, never started (alias_walk_end). SK_SCENE_HOLD_ANY_PHASE=1: the any-phase cast (round 169).
/// (round 183) The hold is every package action whose phase RANGE holds the current phase, done or not (an arrived Travel stands until
/// its range ends): round 177's "not done" let Esbern's HoldPosition take him from RemansWallScene; alias_walk_end's seed lacked
/// MQ104 40, which ends the council's phase 22 in any game (SK_SCENE_HOLD_DONE_FREES=1: round 177's rule).
pub fn held_by_scenes(region: Option<&Region>, st: &crate::story::Story) -> std::collections::BTreeSet<u32> {
    let narrow = scene_hold_on() && std::env::var("SK_SCENE_HOLD_ANY_PHASE").map_or(true, |v| v != "1");
    let cast = if narrow { st.scene_hold_cast() } else { st.scene_cast() };
    let mut held = scene_held(st.scene_walkers(), cast, crate::forcegreet::follow_skips_scene_cast());
    if let Some(r) = region.filter(|_| scene_hold_on()) {
        held.extend(r.scene_held.keys().copied());
    }
    held
}

/// (r1158, SK_ALIAS_WALK_ARRIVES) An alias walk whose body is behind stands still, as a scene's does (scenes.rs `walk_waits_for_body`); waited as long
/// as it should last and `WALK_ALARM_SECS` more: said once, and its clock runs on.
fn alias_walk_waits(st: &crate::story::Story, form: u32, mut w: AliasWalk, now: f64, log: &mut Vec<String>) -> AliasWalk {
    let dt = (now - w.moved_at).max(0.0);
    w.moved_at = now;
    let limit = w.done_at - w.started + crate::papyrus::model::WALK_ALARM_SECS as f64;
    if !st.model().alias_walk_arrives || w.held > limit {
        return w;
    }
    let Some(lag) = st.model().walk_waits(form, now >= w.done_at) else { return w };
    let by = if now >= w.done_at { now - w.done_at + 0.001 } else { dt };
    w.started += by;
    w.done_at += by;
    w.held += dt;
    if w.held > limit {
        log.push(format!("story: WALK ALARM {form:08X}'s alias walk {:08X} to {:08X} has waited {:.0} s for its body, {lag:.0} units behind: it ends by its clock (SK_ALIAS_WALK_ARRIVES)", w.pkg, w.dest, w.held));
    }
    w
}

/// (mq-run round 151, `SK_ALIAS_ESCORT_WALKS`) One step of an alias Escort's walk (`alias_walks`, once a sim second): on along its route
/// (`Model::walk_point`: through the load doors) at the package's pace while a player is within its wait distance of where it has the
/// actor, or the party is ahead of it (a player in the destination's space nearer the destination than the walk is: the escorted walk
/// on, the escort follows); else it stands and waits. The story has the actor at the walk's point every step (its place for the
/// conditions, the place stream, the puppet), so it neither stays behind nor jumps. A stand-in for the Escort procedure (not
/// decompiled), the same waiting rule as round 146's scene escort (scenes.rs `escort_near`). MQ106 58-75: Delphine
/// (MQ106DelphineEscortPlayerToKynesgrove 000A56D5) from Riverwood to Kynesgrove.
fn escort_step(st: &mut crate::story::Story, form: u32, mut w: AliasWalk, now: f64, pace: f32) -> AliasWalk {
    let dt = (now - w.moved_at).max(0.0) as f32;
    w.moved_at = now;
    let model = st.model();
    let here = model.walk_point(w.from, w.to, w.walked).unwrap_or(w.at);
    let left = (w.total - w.walked).max(0.0);
    let near = model.party.iter().any(|&(s, p)| s == here.0 && dist3(&p, &here.1) <= w.wait);
    let ahead = model.party.iter().any(|&(s, p)| s == w.to.0 && dist3(&p, &w.to.1) < left);
    // (EscortPlayerWhenNear's Stacked tree: past its "Travel if player is outside this radius" from every player, its Travel branch
    // takes the actor on to the Destination alone)
    // (a player still in the space the walk left -- the party behind it in the inn -- is behind its door, not out of reach: it waits)
    let alone = w.alone > 0.0 && !model.party.iter().any(|&(s, p)| (s == here.0 && dist3(&p, &here.1) <= w.alone) || (s != here.0 && s == w.from.0));
    if near || ahead || alone {
        w.walked = (w.walked + pace * dt).min(w.total);
    }
    let at = model.walk_point(w.from, w.to, w.walked).unwrap_or(here);
    if at != w.at || st.ref_place(form) != Some(at) {
        st.model_mut().place_in(form, at.0, at.1);
    }
    w.at = at;
    if w.walked >= w.total {
        w.done_at = now;
    }
    w
}

/// (r1137, SK_ESCORT_BY_BODY) One look at an alias Escort whose body a region runs (`at`): the walk is where the body is, with the rest of the
/// way before it, so whoever has it next (the scene, the story's own step once the region lets it go) goes on from there. The region
/// decides the waiting; the walk ends with the body inside the Destination (`radius`).
fn escort_follows_body(st: &mut crate::story::Story, form: u32, mut w: AliasWalk, now: f64, at: (u32, [f32; 3]), radius: f32) -> AliasWalk {
    if st.ref_place(form) != Some(at) {
        st.model_mut().place_in(form, at.0, at.1);
    }
    let left = st.model().walk_length(at, w.to).unwrap_or(f32::INFINITY);
    let reach = radius.max(AWAY_ARRIVE);
    (w.from, w.at, w.moved_at, w.walked) = (at, at, now, 0.0);
    if left.is_finite() {
        w.total = (left - radius.max(0.0)).max(0.0);
    }
    if left <= reach {
        w.done_at = now;
    }
    w
}

/// (mq-run round 151, `SK_ALIAS_ESCORT_WALKS`, default on; 0: off, an alias Escort is no walk the server runs, as before: the
/// followers' rule puts its actor beside the party, forcegreet.rs `place_followers`)
pub fn alias_escort_walks() -> bool {
    std::env::var("SK_ALIAS_ESCORT_WALKS").map_or(true, |v| v != "0")
}

/// (mq-run round 235) How far from a Travel walk's start the actor may be before its cut leaves it where it is (a nudge is not a move).
const CUT_WALK_MOVED: f32 = 64.0;

/// (mq-run round 235, `SK_CUT_WALK_MOVED`, default on; 0: off, a cut walk puts the actor partway along it wherever it is, as before)
pub fn cut_walk_moved() -> bool {
    std::env::var("SK_CUT_WALK_MOVED").map_or(true, |v| v != "0")
}

/// (r659) A walk's length as the engine walks it: `Model::walk_route`'s legs through the load doors, each the navmesh route inside its
/// space where one is found (step 64, 4000 nodes, the story's puppets' and escorts' search), else its straight line. Irileth's MQ104
/// walk (tests/r655_alias_walk_hold.rs): Whiterun's leg 11297 straight, 13697 on the navmesh; Tamriel's 14432, 17818 (+21-23%); her
/// Dragonsreach leg and a walk from the gate door's own spot find no route (straight). The straight legs had the server's walk arrive
/// about a fifth early against the engine's. None: no way through the doors known.
pub fn nav_walk_length(st: &crate::story::Story, from: (u32, [f32; 3]), to: (u32, [f32; 3])) -> Option<f32> {
    let (_, legs) = st.model().walk_route(from, to)?;
    let nav = st.navmesh();
    let of = sk_sim::worklog::set_actor(0xA11A_5000); // (r990: a measure: a walk's length, no one actor's search)
    let mut routed = true;
    let length = Some(legs.iter().map(|&(sp, a, b)| {
        let (w, c) = if st.is_interior(sp) { (0, sp) } else { (sp, 0) };
        let way = nav.and_then(|n| n.route(w, c, a, b, 64.0, 4000)).filter(|p| p.len() > 1);
        routed &= way.is_some();
        way.map(|p| dist3(&a, &p[0]) + p.windows(2).map(|x| dist3(&x[0], &x[1])).sum::<f32>() + dist3(&p[p.len() - 1], &b))
            .unwrap_or_else(|| dist3(&a, &b))
    }).sum());
    // (r995, SK_WALK_OFF_TICK) such a walk goes over the ground (storyactors.rs `long_way`): its outdoor legs' ways are begun with it
    if let Some(ways) = st.ground_ways().filter(|_| !routed && crate::storyactors::walk_on_ground_on()) {
        for (sp, a, b) in legs.into_iter().filter(|l| !st.is_interior(l.0)) {
            ways.expect(sp, a, b);
        }
    }
    sk_sim::worklog::set_actor(of);
    length
}

fn cut_walk(st: &mut crate::story::Story, form: u32, w: &AliasWalk, now: f64, log: &mut Vec<String>, why: &str) {
    if w.wait > 0.0 {
        // (an Escort's walk has the actor at its point every step: it stays where the walk got to)
        log.push(format!("story: {form:08X}'s alias Escort {:08X} left {:.0} of {:.0} units along ({why})", w.pkg, w.walked, w.total));
        return;
    }
    // (mq-run round 235, `SK_CUT_WALK_MOVED`, default on; 0: off) a Travel's walk keeps the actor at its start until it ends (`alias_walks`):
    // an actor that is not there any more was moved since by something else (a script's MoveTo, a load door), and the engine
    // re-evaluates its package where that left it (docs/re/AI.md 4.4), not where the walk's clock had got to. Leg 06 (batch-1202-1634,
    // ba3636da): MQ201 35's MQ201QuestScript MoveTo put Delphine at the Sleeping Giant (a 134725-unit jump), the stage changed her
    // package in the same pass and this cut put her back 12% along her Kynesgrove-to-Riverwood Travel (130861,11120: off the navmesh,
    // 121407 units off); her Riverwood forcegreet then walked 1636 s to a player and the three bots chased her marker 50 minutes.
    if cut_walk_moved() && st.ref_place(form).is_some_and(|(s, p)| s != w.from.0 || dist3(&p, &w.from.1) > CUT_WALK_MOVED) {
        log.push(format!("story: {form:08X}'s alias Travel {:08X} ends where it was moved to ({why}; not where the walk had got to)", w.pkg));
        return;
    }
    let frac = if w.done_at > w.started { ((now - w.started) / (w.done_at - w.started)).clamp(0.0, 1.0) } else { 1.0 };
    let to = st.model().walk_to(form, w.dest).filter(|_| w.dest != 0).unwrap_or(w.to); // (r1123: where the walk would have ended)
    let ground = crate::storyactors::cut_place(st, form, w.from, to, frac as f32); // (r977, SK_WALK_ON_GROUND)
    st.model_mut().walk_ends.remove(&(form, w.dest));
    if st.model_mut().partway_to(form, w.from, to, frac as f32).is_some() {
        if let Some((space, p)) = ground {
            st.model_mut().place_in(form, space, p);
        } else if crate::papyrus::model::room_sees_all_on() {
            // (r1136, SK_ROOM_SEES_ALL) no way known, left on the straight line: beside whoever stands there
            if let Some((at, p)) = st.ref_place(form).map(|at| (at, st.model().clear_spot(form, at, at.1, 256.0))).filter(|(at, p)| at != p) {
                st.model_mut().place_in(form, p.0, p.1);
                log.push(format!("story: {form:08X} is left beside {:?}, where somebody stands", at.1));
            }
        }
        log.push(format!("story: {form:08X}'s alias Travel {:08X} cut short {:.0}% of the way ({why})", w.pkg, frac * 100.0));
    }
}

/// Where a walk on package `pkg`'s Location (PLDT type `t`, value `v`) ends: (its reference, 0 for none; space and position). Type 0
/// a reference, 8 the package's quest's alias (`Story::package_loc_ref`), 3 the actor's editor location (its placed spot: the
/// Sandbox family's "near editor location", MQDelphineSandboxInn 0003D143). Others (a cell, the package's start, a linked
/// reference ...) are not resolved: no walk.
/// (r467) Through the one resolver, `Story::package_place` (6, a linked reference, walks too); near self / the package's start are no
/// walk. A cell (1): the actor's editor place when that is in the cell (r1121, `SK_WALK_TO_CELL`), else no walk.
/// `SK_ONE_PACKAGE_LOCATION=0`: 0, 3 and 8 as before.
fn walk_dest(st: &crate::story::Story, form: u32, pkg: u32, t: i32, v: u32) -> Option<(u32, (u32, [f32; 3]))> {
    if t == 3 && !crate::story::one_package_location() {
        return st.editor_place(form).map(|p| (0, p));
    }
    match st.package_place(form, pkg, t, v) {
        Ok(crate::story::PackagePlace::At { r, space, pos }) => Some((r, (space, pos))),
        Ok(crate::story::PackagePlace::Cell(c)) if walk_to_cell_on() => st.editor_place(form).filter(|p| p.0 == c).map(|p| (0, p)),
        _ => None,
    }
}

/// (r1121, 12-29, `SK_WALK_TO_CELL`, default on; 0: off, no walk and nothing said) An actor no game reports whose package's Location is a CELL
/// (PLDT 1, the engine's InteriorCell: he is inside anywhere in it) is walked there by the server from outside it. Where in it is a
/// STAND-IN: his editor place, when that is in the cell. The engine's own point is where the last load door comes out (a walk) or a
/// random one of the cell (a Sandbox's load-time placement), docs/re/AI.md 7.1, 22: any of them is inside, and his Sandbox picks from
/// there once a region runs that cell. Origin: leg 00 on batch-1229-1317: Elenwen 000198BC, let go in Helgen at MQ101's end at hour
/// 16.2, is on ElenwennResidenceCommand 00034C0E (the Embassy, cell 0007C98B): KEPT to the end with no driver. At hour 17 and later
/// her Eat 000FFF3B (near her editor location) had walked her home in every run before.
pub fn walk_to_cell_on() -> bool {
    static ENV: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    WALK_TO_CELL.get().unwrap_or_else(|| *ENV.get_or_init(|| std::env::var("SK_WALK_TO_CELL").map_or(true, |v| v.trim() != "0"))) // (r1121, 12-29) default on; 0: off
}
thread_local! {
    static WALK_TO_CELL: std::cell::Cell<Option<bool>> = const { std::cell::Cell::new(None) };
}
/// (r1121) Tests: `SK_WALK_TO_CELL` for this thread alone (None: the environment's).
pub fn set_walk_to_cell(v: Option<bool>) {
    WALK_TO_CELL.set(v);
}

/// The party's trip moved the world clock `hours` (main.rs, travel.rs `clock_hours`): every walk the server runs for an actor no game
/// reports moves on by that time, as the engine moves a low-process actor (docs/re/AI.md 22.1: `FUN_1405DEE70` hands the movement
/// controller the game time since the actor's process stamp, x 3600 / timescale real seconds, and `MovementAgentPathFollowerVirtual`
/// walks it speed x that along its path; above iSecondsToSleepPerUpdate the schedule re-places it). Returns the log lines; the walks
/// that are done by then end at the next `alias_walks`.
pub fn far_walks_jump(region: &mut Region, hours: f64, timescale: f64) -> Vec<String> {
    let scale = if timescale > 0.0 { timescale } else { crate::clock::DEFAULT_SCALE };
    let secs = (hours * 3600.0 / scale).max(0.0);
    let mut log = Vec::new();
    if !region.far_walks || secs <= 0.0 {
        return log;
    }
    // (an Escort's walk is paced by the party it waits for, which made the same trip: not moved here)
    // (round 169, SK_SCENE_HOLD) nor one of an actor a playing scene holds: the scene's own walks move on by `Story::scene_walks_jump`
    let held = if scene_hold_on() { region.scene_hold.clone() } else { Default::default() };
    for (form, w) in region.alias_walks.iter_mut().filter(|(f, w)| !w.done && w.wait <= 0.0 && !held.contains(f)) {
        if let Some(t) = region.by_body.get_mut(form).filter(|t| !t.gave_up) {
            // (bench irileth-walk-end) its body's walk: the next `alias_walks` takes it so far along from where the body is
            t.trip += secs;
            log.push(format!("story: {form:08X}'s walk {:08X} moves on {secs:.0} s with the clock's {hours:.2} h, from where its body is (a low-process actor's elapsed time)", w.pkg));
            continue;
        }
        w.started -= secs;
        w.done_at -= secs;
        log.push(format!("story: {form:08X}'s walk {:08X} moves on {secs:.0} s with the clock's {hours:.2} h (a low-process actor's elapsed time)", w.pkg));
    }
    log
}

pub fn away_packages(region: &mut Region, st: &crate::story::Story, live: impl Fn(u32) -> Option<(u32, [f32; 3])>) -> Vec<String> {
    use crate::papyrus::model::PackageWhen;
    let mut log = Vec::new();
    for (form, stack) in st.alias_actors() {
        // (the owner's report itself: the story keeps an NPC in the space its scripts put it in, and Irileth walks out of Dragonsreach)
        let Some((space, pos)) = live(form).filter(|_| !region.driven(form)) else { continue };
        if !stack.iter().any(|&p| st.package_has(p, PackageWhen::Begin) || st.package_has(p, PackageWhen::End) || st.package_has(p, PackageWhen::Change)) {
            continue;
        }
        let (cell, _) = st.place_of(form);
        let (pkg, loc) = match region.away_package(form, st.base_of(form), cell, &stack) {
            Ok(x) => x,
            Err(e) => {
                // (once per actor and reason: why the server follows no package for it, MQ104 48's diagnosis)
                if region.away_why.insert((form, e.clone())) {
                    log.push(format!("story: {form:08X} (owner-reported): no alias package followed: {e}"));
                }
                continue;
            }
        };
        let mut seen = None;
        // (r467) the one resolver (`Story::package_place`): before, only PLDT 0 and 8 here, so a game-reported actor on a package near
        // its editor location (3: MQ103SoldiersToRiverwood 000D5328, leg 03's 100) never arrived; the server's walk had 3 all along.
        // An unresolved type is said once per package, with its type.
        let arrived = loc.and_then(|(t, v, r)| match st.package_place(form, pkg, t, v) {
            Ok(crate::story::PackagePlace::At { r: dest, space: ds, pos: dp }) => {
                let d = ((pos[0] - dp[0]).powi(2) + (pos[1] - dp[1]).powi(2) + (pos[2] - dp[2]).powi(2)).sqrt();
                seen = Some((format!("{d:.0} from {}{}", if dest == 0 { "its editor location".to_string() } else { format!("{dest:08X}") }, if ds == space { "" } else { " (another space)" }), r.max(AWAY_ARRIVE)));
                Some(ds == space && d <= r.max(AWAY_ARRIVE))
            }
            Ok(crate::story::PackagePlace::Here) => {
                seen = Some((format!("near where it stands (PLDT {t})"), r));
                Some(true)
            }
            Ok(crate::story::PackagePlace::Cell(c)) => {
                seen = Some((format!("in cell {c:08X}{}", if c == space { "" } else { " (elsewhere)" }), 0.0));
                Some(c == space)
            }
            Err(e) => {
                if region.away_why.insert((pkg, format!("package {pkg:08X}'s Location: {e}"))) {
                    log.push(format!("story: package {pkg:08X}'s Location is not resolved for an owner-reported actor ({form:08X}): {e}"));
                }
                None
            }
        });
        // (r824, `alias_walk_one_judge`) a package the server walks itself (`alias_walks`, not yet at its end) has one arrival: the
        // walk's. The place `live` gives for its actor is then the server's own puppet on that walk (main.rs feeds `held.pose_of`), not
        // an owner's report: no arrival here. The walk's end places the actor, says so and runs the End (`note_away_package`).
        let walked = alias_walk_one_judge() && region.alias_walks.get(&form).is_some_and(|w| !w.done && w.pkg == pkg);
        let arrived = match arrived {
            Some(true) if walked => {
                if region.away_why.insert((form, format!("walked {pkg:08X}"))) {
                    let at = seen.as_ref().map_or(String::new(), |(what, _)| format!(" ({what})"));
                    log.push(format!("story: {form:08X} on its alias package {pkg:08X}{at}: the server walks it; the walk's end is its arrival, not its puppet's place (SK_ALIAS_WALK_ONE_JUDGE)"));
                }
                Some(false)
            }
            a => a,
        };
        let prev = region.away_runs.get(&form).copied();
        let new_run = prev.is_none_or(|(p, _)| p != pkg);
        let ends = arrived == Some(true) && (new_run || prev.is_some_and(|(_, d)| !d));
        region.note_away_package(form, pkg, arrived == Some(true));
        if new_run || ends {
            let at = seen.map_or("no Location".to_string(), |(what, r)| format!("{what}, arrives within {r:.0}"));
            log.push(format!("story: {form:08X} (owner-reported) on its alias package {pkg:08X}: {at}{}", if ends { ": arrived, its End runs" } else { "" }));
        }
    }
    log
}

/// (r1007, 12-24) `SK_FURN_KEYWORD` (default on; 0: off): the regions' Sandbox and Find leave out a furniture whose interaction keyword the
/// actor does not have, as the engine does. Off: an animal is told to use a miner's marker, no game's engine can put it in, and it
/// restarts there every 2 s on every screen.
pub fn furn_keyword_on() -> bool {
    std::env::var("SK_FURN_KEYWORD").map_or(true, |v| v.trim() != "0") // (r1007, 12-24) default on; 0: off
}

/// (r1126, 12-29) `SK_SEAT_ITEM` (default on; 0: off): a Sandbox's body that arrives at a furniture whose entry asks for an item it lacks is
/// refused there and picks another, after the engine's rule (0x14042EB70, docs/re/AI.md 1.6). Off: the server seats it, and every game's engine
/// refuses it every 2 s (Gerdur at the bucket seat 000AAA11 without the bucket 00012FDF).
pub fn seat_item_on() -> bool {
    std::env::var("SK_SEAT_ITEM").map_or(true, |v| v.trim() != "0") // (r1126, 12-29) default on; 0: off
}

/// (r852) The doors of an interior's `i-<cell>-doors.json` that have a lock (XLOC), with their owners (world.txt OW) and other sides.
pub fn own_doors(json: &str, wd: &WorldData) -> Vec<aibrain::OwnDoor> {
    use sk_sim::colimport::Json;
    let hex = |j: Option<&Json>| j.and_then(Json::str).and_then(|h| u32::from_str_radix(h, 16).ok());
    let Ok(j) = sk_sim::colimport::parse_json(json) else { return Vec::new() };
    let Some(Json::Obj(m)) = j.get("doors") else { return Vec::new() };
    m.iter()
        .filter(|(_, d)| d.get("lock").is_some_and(|l| matches!(l, Json::Obj(_))))
        .filter_map(|(k, d)| {
            let id = u32::from_str_radix(k, 16).ok()?;
            let pos = match d.get("pos") {
                Some(Json::Arr(v)) if v.len() >= 3 => v.iter().take(3).map(Json::num).collect::<Option<Vec<f64>>>().map(|p| [p[0] as f32, p[1] as f32, p[2] as f32]),
                _ => None,
            }; // (r898: the package-start unlock's 5000)
            Some(aibrain::OwnDoor { id, owner: wd.owner.get(&id).copied().unwrap_or(0), teleport: hex(d.get("teleport")), pos })
        })
        .collect()
}

/// (r852) Who a door's owner may be for an NPC of `base`: the base, then its factions (assault.txt, after templates).
fn door_owners(base: u32) -> Vec<u32> {
    static CAT: std::sync::OnceLock<Option<sk_sim::ai::assault::Catalog>> = std::sync::OnceLock::new();
    let c = CAT.get_or_init(|| find_catalog("assault.txt").and_then(|p| std::fs::read_to_string(p).ok()).map(|t| sk_sim::ai::assault::Catalog::parse(&t)));
    std::iter::once(base).chain(c.as_ref().map_or(Vec::new(), |c| c.factions(base))).collect()
}

/// (r989) Who an NPC of `base` counts as when a Sandbox or a Find asks whether a furniture or idle marker's owner lets it (IsAnOwner,
/// 0x1402B8650, docs/re/AI.md 1.3: nobody's, its own, or a faction's it is in): the base, then its factions. Before, everybody was
/// the base and the Sleeping Giant's staff (`INN_FACTION`, the inn sim's stand-in): Lucan never leaned on his own counter (000383BD, his
/// shop faction 0005A665's), and any passer-by could take the inn's chairs. With no faction data for the base: as before.
fn seat_owners(base: u32) -> Vec<u32> {
    let v = if sandbox_factions_on() { door_owners(base) } else { vec![base] };
    if v.len() > 1 { v } else { vec![base, aibrain::INN_FACTION] }
}
/// (r989, 12-23) `SK_SANDBOX_FACTIONS` (default on; `0`: off): see `seat_owners`.
pub fn sandbox_factions_on() -> bool {
    match SANDBOX_FACTIONS.load(std::sync::atomic::Ordering::Relaxed) {
        1 => false,
        2 => true,
        _ => std::env::var("SK_SANDBOX_FACTIONS").map_or(true, |v| v.trim() != "0"), // (r989, 12-23)
    }
}
static SANDBOX_FACTIONS: std::sync::atomic::AtomicU8 = std::sync::atomic::AtomicU8::new(0);
/// (r989, tests) force `sandbox_factions_on` (None: the environment's).
pub fn set_sandbox_factions(v: Option<bool>) {
    SANDBOX_FACTIONS.store(match v { None => 0, Some(false) => 1, Some(true) => 2 }, std::sync::atomic::Ordering::Relaxed);
}

/// (r852) `SK_SERVER_CALENDAR` (default on; 0: the date is unknown without --world-clock and the 1st of Morning Star, a Sundas, with it):
/// the server's own game days (`Story::game_days`: the world clock's, else the session's) are the date every package schedule reads, so
/// Amren's and Brenuin's weekday packages are decided for all three games at once.
pub fn server_calendar_on() -> bool {
    std::env::var("SK_SERVER_CALENDAR").map_or(true, |v| v != "0")
}
thread_local! {
    static GAME_DAYS: std::cell::Cell<f64> = const { std::cell::Cell::new(0.0) };
}
/// (r852) The server's game days now (main.rs `tick_sim`; the regions are run on the same thread). Not told: day 0, the new game's.
pub fn set_game_days(days: f64) {
    GAME_DAYS.with(|d| d.set(days));
}
/// (r852) The weekday the conditions read (GetDayOfWeek 170).
pub fn weekday_now() -> Option<i32> {
    server_calendar_on().then(|| calendar_now(0.0).0.day_of_week)
}
/// (r852) The engine's calendar at `hour` from the server's game days, and whether the date is known: the new game's 17th of Last Seed
/// 4E 201 plus the days (dialogue.rs `GameDate`), the weekday the whole days % 7 (`Calendar::GetDayOfWeek` 0x1405ADC40: GameDaysPassed).
pub fn calendar_now(hour: f32) -> (sk_sim::ai::select::Calendar, bool) {
    if !server_calendar_on() {
        return (sk_sim::ai::select::Calendar { month: 0, day: 1, day_of_week: 0, hour }, false);
    }
    let days = GAME_DAYS.with(|d| d.get()).max(0.0);
    let date = sk_sim::ai::dialogue::GameDate::from_days((201, 7, 17), days);
    (sk_sim::ai::select::Calendar { month: date.month as _, day: date.day as _, day_of_week: (days.floor() as i64 % 7) as _, hour }, true)
}

/// The engine's package selection for one NPC from the server's data: Err when it can't be decided (a condition
/// reads what the server doesn't know, or isn't decompiled) or nothing fits.
fn choose(pk: &Packages, wd: &WorldData, stages: &BTreeMap<u32, u16>, base: u32, npc_ref: u32, hour: f32, clock: bool) -> Result<u32, String> {
    choose_alias(pk, wd, stages, base, npc_ref, INN_CELL, &[], hour, clock)
}

/// `choose` with the NPC's quest-alias packages first (`alias`: Region::alias_packages).
#[allow(clippy::too_many_arguments)]
fn choose_alias(pk: &Packages, wd: &WorldData, stages: &BTreeMap<u32, u16>, base: u32, npc_ref: u32, cell: u32, alias: &[u32], hour: f32, clock: bool) -> Result<u32, String> {
    let cells: BTreeMap<u32, u32> = [(npc_ref, cell)].into_iter().collect();
    let env = CondWorld { data: wd, stages, hour, day_of_week: weekday_now(), raining: None, snowing: None, cells: &cells, missing: Default::default(), facts: None };
    let (cal, dated) = calendar_now(hour); // (r852)
    let clock = clock || dated;
    let mut rolls = sk_sim::rng::Rolls { seed: 0x5eed_133c6, entity: npc_ref, stream: sk_sim::rng::stream::AI, tick: 0, n: 0 };
    let sol = sk_sim::ai::conditions::Solution { subject: npc_ref, ..Default::default() };
    let r = pk.select_engine_alias(base, alias, &cal, clock, &env, &sol, &mut rolls)?;
    let missing = env.missing();
    if !missing.is_empty() {
        return Err(format!("the conditions read what the server doesn't know: {}", missing.join(", ")));
    }
    r.ok_or_else(|| "no package fits".to_string())
}

/// A player's report moved: placed again (game units, ~1.4 cm).
const PLACE_MOVE: f32 = 1.0;
/// The sim's player is this far from its game's report: placed again even if the report did not move (game units, ~0.9 m).
const PLACE_DRIFT: f32 = 64.0;

fn dist3(a: &[f32; 3], b: &[f32; 3]) -> f32 {
    let (x, y, z) = (a[0] - b[0], a[1] - b[1], a[2] - b[2]);
    (x * x + y * y + z * z).sqrt()
}

impl Region {
    /// The Sleeping Giant Inn: Orgnar and Delphine at their placed spots, the room door. `force` lists forms to make
    /// server-driven whatever their coverage (headless tests only). The collision comes from the cell cache when
    /// this machine has it (`cell_path`, else the usual places), otherwise the Open world.
    pub fn inn(force: &[u32], cell_path: Option<&str>) -> Region {
        Self::inn_with(force, cell_path, find_catalog("packages.txt").and_then(|p| std::fs::read_to_string(p).ok()).as_deref(), false)
    }

    /// `packages`: packages.txt's text (None: no export on this machine: every NPC stays legacy). `clock`: the server
    /// has the game time (--world-clock), so scheduled packages can be chosen.
    pub fn inn_with(force: &[u32], cell_path: Option<&str>, packages: Option<&str>, clock: bool) -> Region {
        Self::inn_full(force, cell_path, packages, None, &BTreeMap::new(), clock)
    }

    /// As `inn_with`, plus world.txt's text (the facts package conditions read; None: conditions that need them
    /// can't be decided, so those NPCs stay legacy) and the quest stages the server starts with (its ledger).
    pub fn inn_full(force: &[u32], cell_path: Option<&str>, packages: Option<&str>, world_txt: Option<&str>, stages: &BTreeMap<u32, u16>, clock: bool) -> Region {
        // the NPCs placed in the inn (world.txt's ACHRs), Orgnar and Delphine first (their entity ids are the tests' and
        // the scenes'); without the export, those two at their known placements
        let placed: Vec<(u32, u32, Vec3, f32)> = match world_txt.map(|t| WorldData::parse_with(t, &Default::default(), &[INN_CELL].into_iter().collect())) {
            Some(w) if !w.npcs_in(INN_CELL).is_empty() => {
                let mut v: Vec<(u32, u32, Vec3, f32)> = w.npcs_in(INN_CELL).into_iter().map(|(r, b)| (r, b, w.ref_pos[&r], w.ref_angle.get(&r).copied().unwrap_or(0.0))).collect();
                v.sort_by_key(|n| (n.0 != ORGNAR, n.0 != DELPHINE, n.0));
                v
            }
            _ => vec![(ORGNAR, 0x13479, Vec3::new(-1312.75, 18.29, 0.0), 1.7832f32), (DELPHINE, 0x13478, Vec3::new(-495.19, 155.0, 0.0), 3.125)],
        };
        let bases: BTreeMap<u32, u32> = placed.iter().map(|n| (n.0, n.1)).collect();
        let pk = packages.map(|t| Packages::parse(t, &bases.values().copied().collect::<Vec<_>>())).unwrap_or_default();
        let package_flags = packages.map(sk_sim::packages::running_flags).unwrap_or_default();
        // only the forms the NPCs' conditions name, and the NPCs (world.txt is ~1M lines)
        // (and the player's base 0x7: its bounds are a player's body)
        let mut forms: std::collections::BTreeSet<u32> = bases.keys().chain(bases.values()).copied().chain([0x7]).collect();
        for p in pk.by_form.values() {
            for c in &p.conds {
                forms.extend([c.p1, c.p2, c.reference].into_iter().filter(|f| *f != 0));
            }
        }
        // (and every reference placed in the inn, with its position: its lights)
        let world_data = world_txt.map(|t| WorldData::parse_with(t, &forms, &[INN_CELL].into_iter().collect())).unwrap_or_default();
        let mut state = State::new(0x5eed_133c6);
        let mut ents = BTreeMap::new();
        for (k, (form, _, pos, yaw)) in placed.iter().enumerate() {
            let id = 2000 + k as EntityId;
            state.insert(Entity::new(id, Kind::Npc, *form, *pos, *yaw));
            ents.insert(*form, id);
        }
        // each NPC's race (races.txt: its skeleton, mass, flags), where this machine has the table
        let races = sk_sim::races::Races::installed();
        for (form, base) in &bases {
            if let (Some(&race), Some(&id)) = (races.npcs.get(base), ents.get(form)) {
                state.ext.races.insert(id, race);
            }
            // and its base's traits the rules read (Unrelenting Force's immunity: the Greybeards, Tsun, Sovngarde's heroes)
            if let Some(&id) = ents.get(form) {
                state.ext.races.set_traits(id, sk_sim::features::ragdoll::traits_of_base(*base));
            }
            // and its scale (the 3D root's: its ragdoll is built at it)
            if let (Some(&id), Some((_, _, sc))) = (ents.get(form), world_data.actor_body(*base, Some(*form))) {
                state.ext.races.set_scale(id, sc);
            }
        }
        state.insert(Entity::new(500, Kind::Door, ROOM_DOOR, Vec3::new(-767.68, -417.61, 0.0), sk_sim::dmath::PI));
        ents.insert(ROOM_DOOR, 500);
        // (r1176, SK_INN_BANK_WALLS) no export in the catalogue (a host's data: prepare_data.py makes none): the inn's walls are the cell bank's,
        // and its doors and furniture markers come from the catalogue's refs.json and doors.json, which the names below are read beside. A cell
        // the caller names (`for_space`, --sim-cell, tests) is that cell or the Open world, as before.
        let mut path = cell_path.map(std::path::PathBuf::from).or_else(|| find_cell(INN_SITE));
        let mut bank_walls = None;
        if cell_path.is_none() && inn_bank_walls() > u8::from(path.is_some()) {
            bank_walls = Self::interior_bank_world(INN_CELL, None);
            path = path.or_else(|| find_catalog("world.txt").map(|w| w.with_file_name(format!("{INN_SITE}-col.npz"))));
        }
        // the inn's other hinged doors (the cell export's refs and doors) that are forced server-driven: NPCs on their
        // paths open them (the follower's door probe). The rest stay on the state pipeline (scripts lock them, players
        // pick them: the sim has neither yet), so they aren't in the sim.
        for (k, (form, pos, yaw, locked, key)) in path.as_deref().map(inn_doors).unwrap_or_default().into_iter().filter(|d| d.0 != ROOM_DOOR && force.contains(&d.0)).enumerate() {
            let id = 501 + k as EntityId;
            let mut d = Entity::new(id, Kind::Door, form, pos, yaw);
            d.set(flag::LOCKED, locked);
            state.insert(d);
            // (mq-run round 154) its lock's key: an actor holding it unlocks the door on Activate (sk-sim features/items.rs `unlock`,
            // TESObjectDOOR::Activate), the NPC's door probe included (nav/follow.rs)
            if let Some(key) = key.filter(|&k| k != 0) {
                state.ext.items.keys.insert(id, key);
            }
            ents.insert(form, id);
        }
        let world: Box<dyn World> = match bank_walls {
            Some(w) => Box::new(w),
            None => match path.as_ref().and_then(|p| CellCollision::load(p).ok()) {
                Some(c) => Box::new(CellWorld::new(&c)),
                None => Box::new(Open),
            },
        };
        let mut driven = BTreeMap::new();
        let mut legacy = BTreeMap::new();
        for (&form, &id) in &ents {
            if force.contains(&form) {
                driven.insert(form, id);
            } else if form == ROOM_DOOR {
                legacy.insert(form, "doors stay on the state pipeline until the sim has script locks and lockpicking (a door forced server-driven is opened by NPCs on their paths)".to_string());
            } else if packages.is_none() {
                legacy.insert(form, "no package export on this machine (packages.txt)".into());
            } else {
                // decidable from the server's data now: the engine's selection (ai::select) with the condition engine
                match choose(&pk, &world_data, stages, bases[&form], form, SESSION_START_HOUR, clock) {
                    Ok(_) => {
                        driven.insert(form, id);
                    }
                    Err(why) => {
                        legacy.insert(form, why);
                    }
                }
            }
        }
        let combat = fight_runtime().with_bases(bases.clone());
        // (mq-run round 122, b130ff07, SK_KEEP_UNARMED, default on; 0: off) a protected story NPC with no loadout is kept too
        let kept_unarmed = std::env::var("SK_KEEP_UNARMED").map_or(true, |v| v != "0");
        // (round 451, 3abf7eab, SK_NPC_REACT_LEAD, default on; 0: off) NPC reactions stamped the games' relay lead ahead
        let react_lead_on = std::env::var("SK_NPC_REACT_LEAD").map_or(true, |v| v != "0");
        // (mq-run round 125, 63f6e275, SK_BLOW_SEEN, default on; 0: off) a swing at a non-foe lands only where the player's engine struck it
        let blow_seen_rule = std::env::var("SK_BLOW_SEEN").map_or(true, |v| v != "0");
        Region { cond_items: Vec::new(), cond_items_of: 0, facts_for: None, find_ids: Default::default(), cell: INN_CELL, state, world, brain: Box::new(NoBrain), seq: Sequencer { next_seq: 1 }, pending: BTreeMap::new(), driven, legacy, players: BTreeMap::new(), poses: BTreeMap::new(), placed: BTreeMap::new(), ticks: 0, clock_set: false, batches_sent: 0, at_stamp: Default::default(), inputs_relayed: 0, refused: 0, packages: pk, package_flags, bases, hour: None, active: BTreeMap::new(), ai: AiBrain::default(), region: { let mut g = aibrain::inn_region(); let furn: Vec<u32> = g.objects.iter().filter(|(_, o)| matches!(o.kind, aibrain::ObjKind::Furniture { .. })).map(|(f, _)| *f).collect(); if let Some(p) = path.as_deref() { g.markers = inn_furniture_markers(p, &furn); } g }, world_data, detect_data: DetectData::default(), nav: None, stages: stages.clone(), hold: Default::default(), scene_held: BTreeMap::new(), packages_text: packages.map(|t| std::rc::Rc::new(t.to_string())), fight: Default::default(), script_events: Vec::new(), undecided: BTreeMap::new(), facts: BTreeMap::new(), clock, streamer: Streamer::default(), skels: Skeletons::installed(), releases: Vec::new(), knocks: Vec::new(), strikes: Vec::new(), roll_refs: Vec::new(), ref_scales: BTreeMap::new(), reached: BTreeMap::new(), tosses: Vec::new(), fighters: Vec::new(), armed: Default::default(), gear: BTreeMap::new(), skills: BTreeMap::new(), body_of: BTreeMap::new(), loadout: loadout_catalog(), combat, combat_seen: BTreeMap::new(), body_log: false, place_watch: BTreeMap::new(), recovering: Default::default(), bodies_sent: 0, tossed: 0, told_facts: BTreeMap::new(), alias_packages: BTreeMap::new(), alias_packages_on: true, ref_space: BTreeMap::new(), door_crossings: Vec::new(), doors: Default::default(), gates: Default::default(), load_doors: Default::default(), ext_loaded: Vec::new(), alias_parsed: Default::default(), npc_cell: BTreeMap::new(), refuse_actions: false, story_guard: Default::default(), package_events: Vec::new(), package_ended: Default::default(), vm_vars_tick: 0, away_runs: BTreeMap::new(), alias_walks: BTreeMap::new(), walk_bodies: BTreeMap::new(), escort_bodies: BTreeMap::new(), by_body: BTreeMap::new(), body_let_go: Default::default(), far_walks: true, away_why: Default::default(), away_driven: Default::default(), handed: Default::default(), handed_from: BTreeMap::new(), handed_count: BTreeMap::new(), handed_orphans: Default::default(), moved_walkers: Default::default(), own_lists_tried: Default::default(), away_tick: 0, alias_dest: BTreeMap::new(), scene_decided: BTreeMap::new(), travel_retry: true, alias_ref: BTreeMap::new(), pkg_alias_refs: BTreeMap::new(), alias_walks_away: true, resynced: BTreeMap::new(), kept_unarmed, react_lead_on, rtts: BTreeMap::new(), blow_seen_rule, door_press: Default::default(), held_blows: BTreeMap::new(), seen_blows: BTreeMap::new(), scene_hold: Default::default(), seat_keep: seat_keep_on(), cond_subjects: Default::default(), void_holds: Vec::new(), route_index: false, cond_index: None, cond_formed: Default::default(), greet_decided: Default::default(), placed_seats: Default::default(), takeover_seats: BTreeMap::new(), takeover_state: takeover_state_on(), seated_start: BTreeMap::new(), seats_loaded: Vec::new(), hung: BTreeMap::new() }
    }

    /// The cell an NPC stands in for its conditions (an exterior region's NPCs: their placed cell; the inn's: the inn).
    fn cell_of(&self, form: u32) -> u32 {
        self.npc_cell.get(&form).copied().unwrap_or(self.cell)
    }

    /// A streamed space's region (gym/stream-npcs, streamnpcs.rs): an exterior worldspace (`space` = the worldspace's form, the kNpcBatch's
    /// space) with no NPCs yet and no collision (the Open world) until `set_world`. NPCs come and go with their cells (`adopt`, `release`).
    /// `world_data` holds the facts its NPCs' conditions read and its packages' locations (built once for every exterior actor).
    pub fn for_space(space: u32, packages: Option<std::rc::Rc<String>>, world_data: WorldData, stages: &BTreeMap<u32, u16>, clock: bool) -> Region {
        let mut r = Self::inn_full(&[], Some("/nonexistent/no-cell"), None, None, stages, clock);
        r.cell = space;
        r.state = State::new(0x5eed_0000 ^ space as u64);
        r.driven.clear();
        r.legacy.clear();
        r.bases.clear();
        r.package_flags = packages.as_ref().map(running_flags_of).unwrap_or_default();
        r.packages_text = packages;
        r.world_data = world_data;
        r.region = aibrain::Region::default();
        // (r577, SK_REGION_NAV) the brain's space is the region's: Patrol legs (runner.rs) and `inside` read it as the actor's space, and
        // the mover asks its path from it. It was 0: a leg's path from space 0 to the worldspace's marker has no door chain (route.rs
        // `door_chain`) and failed on any navmesh, and no actor was ever `inside` a Travel location here.
        if crate::interiors::region_nav_on() {
            r.region.space = space;
        }
        r.world = Box::new(Open);
        r.combat = fight_runtime();
        r.ai.set_roam(sandbox_anywhere_on(), sandbox_anywhere_on()); // (r849)
        r
    }

    /// (r849, SK_SANDBOX_ANYWHERE) A streamed exterior's sandbox references: the furniture (with its enabled markers) and the idle markers of
    /// its loaded cells, as an interior's region has its cell's (`aibrain::Region::from_world`). Returns how many.
    pub fn load_exterior_objects(&mut self, cells: impl Iterator<Item = (i16, i16)>) -> usize {
        let all = self.world_data.ext_objects.clone();
        for r in std::mem::take(&mut self.ext_loaded) {
            self.region.objects.remove(&r);
        }
        for (r, o) in cells.filter_map(|(x, y)| all.get(&(self.cell, x, y))).flatten() {
            if self.region.objects.insert(*r, o.clone()).is_none() {
                self.ext_loaded.push(*r);
            }
        }
        self.ext_loaded.len()
    }

    /// (mq-run round 273, interiors.rs) An interior cell's region, built from the same data as the inn's with nothing special-cased:
    /// its sandbox references (furniture with MNAM, idle markers, every other placed reference as a plain marker, owners from XOWN:
    /// aibrain `Region::from_world` over `world_data`'s references placed in `cell`), its furniture's markers from the cell export
    /// (`i-<cell>-refs.json` beside the catalogue's world.txt), its collision (`i-<cell>-col.npz`) and its navmesh (`nav`, the cell's meshes
    /// of all.sknav). No NPCs until `adopt`. Missing pieces are said in the returned notes (the region still runs without them, as an
    /// exterior region runs on the Open world).
    pub fn for_interior(cell: u32, packages: Option<std::rc::Rc<String>>, world_data: WorldData, stages: &BTreeMap<u32, u16>, clock: bool, nav: Option<sk_sim::nav::sknav::NavData>) -> (Region, Vec<String>) {
        let parts = Self::interior_parts(cell, world_data, nav, packages.as_ref().map(|t| t.as_str()));
        Self::from_interior_parts(packages, parts, stages, clock)
    }

    /// (mq-run round 278) An interior region from its parts (`interior_parts`, built off the tick thread): the quick half of the build.
    pub fn from_interior_parts(packages: Option<std::rc::Rc<String>>, parts: InteriorParts, stages: &BTreeMap<u32, u16>, clock: bool) -> (Region, Vec<String>) {
        let InteriorParts { cell, world_data, region, collision, nav, notes, residents: _, packages: more, world } = parts;
        let mut r = Self::for_space(cell, packages, world_data, stages, clock);
        if let Some(more) = more {
            r.packages.merge(more);
        }
        let mut notes = notes;
        if let Some(w) = world {
            // (r763, SK_BACKGROUND_BUILDS) built on the region's build thread, its notes said there
            r.world = Box::new(w);
        } else if let Some(c) = collision {
            r.world = Box::new(Self::interior_world(cell, &c, nav.as_ref(), &mut notes));
        }
        r.nav = nav;
        r.region = region;
        (r, notes)
    }

    /// An interior cell's collision world: its statics, and (r630, SK_NAV_FLOOR) the navmesh as its floor where the cell's collision export
    /// has none (said in `notes`).
    fn interior_world(cell: u32, c: &CellCollision, nav: Option<&sk_sim::nav::sknav::NavData>, notes: &mut Vec<String>) -> CellWorld {
        let mut w = CellWorld::new(c);
        // (r630, SK_NAV_FLOOR) where the cell's collision export has no floor but the navmesh has, the navmesh is the floor
        if let Some(n) = nav.filter(|_| crate::interiors::nav_floor_on()) {
            w = w.with_nav_floor(&nav_tris_of_cell(n, cell));
            if w.nav_floor_tris() > 0 {
                notes.push(format!("i-{cell:08X}: {} navmesh triangles have no collision floor near them (a stale or holed collision export): the navmesh is their floor (SK_NAV_FLOOR)", w.nav_floor_tris()));
            }
        }
        w
    }

    /// (r763, `SK_BACKGROUND_BUILDS`) `interior_parts` with the cell's collision world built too (`interior_world`: the statics and the
    /// navmesh floor, the slowest piece of the tick's half before): what `from_interior_parts` would build from `collision`, the same world.
    pub fn interior_parts_world(cell: u32, world_data: WorldData, nav: Option<sk_sim::nav::sknav::NavData>, packages: Option<&str>) -> InteriorParts {
        let mut p = Self::interior_parts(cell, world_data, nav, packages);
        if let Some(c) = p.collision.as_ref() {
            let mut notes = std::mem::take(&mut p.notes);
            p.world = Some(Self::interior_world(cell, c, p.nav.as_ref(), &mut notes));
            p.notes = notes;
        }
        p
    }

    /// (mq-run round 278) The slow, thread-safe half of an interior region's build: the cell's references, furniture markers (its
    /// models), collision and navmesh. No `Region` (it is not `Send`): `from_interior_parts` makes it on the tick thread.
    /// (round 369c) `packages`: packages.txt; with `SK_REGION_RESIDENTS` on, the cell's NPCs' package lists are parsed here too.
    pub fn interior_parts(cell: u32, world_data: WorldData, nav: Option<sk_sim::nav::sknav::NavData>, packages: Option<&str>) -> InteriorParts {
        let mut notes = Vec::new();
        struct W {
            world_data: WorldData,
        }
        let mut r = W { world_data };
        let site = format!("i-{cell:08X}");
        let dir = find_catalog("world.txt").and_then(|p| p.parent().map(|d| d.to_path_buf()));
        // the world index keeps every reference's cell and base, not its position (only `parse_with`'s cells): the positions of the
        // cell's references from the cell export (`i-<cell>-refs.json`: the same R records), no second world.txt pass
        if let Some(refs) = dir.as_deref().and_then(|d| std::fs::read_to_string(crate::catalog_extra::file(d, &format!("{site}-refs.json"))).ok()).and_then(|t| sk_sim::colimport::parse_json(&t).ok()) {
            use sk_sim::colimport::Json;
            for x in refs.get("refs").and_then(Json::arr).into_iter().flatten() {
                let Some(form) = x.get("form").and_then(Json::str).and_then(|f| u32::from_str_radix(f, 16).ok()) else { continue };
                if r.world_data.ref_cell.get(&form).is_some_and(|&c| c != cell) {
                    continue;
                }
                let num = |k: &str, i: usize| x.get(k).and_then(Json::arr).and_then(|a| a.get(i)).and_then(Json::num).unwrap_or(0.0) as f32;
                r.world_data.ref_cell.insert(form, cell);
                r.world_data.ref_pos.insert(form, Vec3::new(num("pos", 0), num("pos", 1), num("pos", 2)));
                r.world_data.ref_angle.insert(form, num("rot", 2));
            }
        } else {
            notes.push(format!("{site}: no cell export (refs.json): no reference positions"));
        }
        let mut g = aibrain::Region::from_world(&r.world_data, cell, BTreeMap::new());
        g.own_doors = dir.as_deref().and_then(|d| std::fs::read_to_string(crate::catalog_extra::file(d, &format!("{site}-doors.json"))).ok()).map_or(Vec::new(), |t| own_doors(&t, &r.world_data));
        let furn: Vec<u32> = g.objects.iter().filter(|(_, o)| matches!(o.kind, aibrain::ObjKind::Furniture { .. })).map(|(f, _)| *f).collect();
        let (mut collision, mut bank_world) = (None, None);
        if let Some(d) = dir.as_deref() {
            g.markers = furniture_markers(d, &site, &furn);
            let col = crate::catalog_extra::file(d, &format!("{site}-col.npz"));
            // (r959, SK_INTERIOR_BANK_FIRST) an export with walls the game starts without: the bank's cell, as an installed copy has it
            if crate::interiors::bank_first_on() && crate::interiors::export_has_absent_walls(&col) {
                bank_world = Self::interior_bank_world(cell, nav.as_ref());
            }
            match CellCollision::load(&col) {
                _ if bank_world.is_some() => {}
                Ok(c) => collision = Some(c),
                Err(_) => match Self::interior_bank_world(cell, nav.as_ref()) {
                    Some(w) => {
                        notes.push(format!("{site}: no collision export (col.npz): its walls and floor are the cell bank's {site}.skc (SK_INTERIOR_BANK_WALLS)"));
                        bank_world = Some(w);
                    }
                    None => notes.push(format!("{site}: no collision export (the Open world)")),
                },
            }
        } else {
            notes.push("no catalogue: no furniture markers, no collision".into());
        }
        if g.objects.is_empty() {
            notes.push(format!("{site}: no references placed in the cell in the world data"));
        }
        if furn.len() > g.markers.len() {
            notes.push(format!("{site}: {} of {} furniture with no markers (no model on this machine)", furn.len() - g.markers.len(), furn.len()));
        }
        if nav.is_none() {
            notes.push(format!("{site}: no navmesh (all.sknav has none for the cell): Travel can't ask for paths"));
        }
        let w = &r.world_data;
        let residents: Vec<(u32, u32, [f32; 3], bool)> = w.npcs_in(cell).into_iter().filter_map(|(f, b)| w.ref_pos.get(&f).map(|p| (f, b, [p.x, p.y, p.z], w.disabled.contains(&f)))).collect();
        let packages = packages.filter(|_| crate::interiors::region_residents_on() && !residents.is_empty()).map(|t| {
            let mut bases: Vec<u32> = residents.iter().map(|n| n.1).collect();
            bases.sort_unstable();
            bases.dedup();
            let mut pk = Packages::parse(t, &bases);
            for b in bases {
                pk.lists.entry(b).or_default(); // (`prepare_procedure`: a base with no list is asked once)
            }
            pk
        });
        InteriorParts { cell, world_data: r.world_data, region: g, collision, nav, notes, residents, packages, world: bank_world }
    }

    /// (r922, `SK_INTERIOR_BANK_WALLS`, default on; `0` off: the Open world, as before) An interior's collision world from the cell
    /// bank's own cell (`i-<cell>.skc`: the same models' collision the players' world stream is built from, cellworld.rs
    /// `from_cells_phase`), for a catalogue that has no `i-<cell>-col.npz`: prepare_data.py makes the bank and not the npz (the npz
    /// needs numpy and the developers' model pool), so a host's interior regions had no walls and no floor but the navmesh. With the
    /// navmesh as the floor where the collision has none (`SK_NAV_FLOOR`), as `interior_world`. None: off, no bank, or no such cell.
    pub fn interior_bank_world(cell: u32, nav: Option<&sk_sim::nav::sknav::NavData>) -> Option<CellWorld> {
        if !crate::interiors::bank_walls_on() {
            return None;
        }
        let dir = sk_sim::cellbank::find_bank()?;
        let data = std::fs::read(sk_sim::cellbank::Bank::path_of(&dir, &sk_sim::cellbank::CellKey::interior(cell))).ok()?;
        let c = std::sync::Arc::new(sk_sim::cellbank::CellData::decode(&data).ok()?);
        let mut w = CellWorld::from_cells_phase(&[c], sk_sim::cellbank::PHASE_START).ok()?;
        if let Some(n) = nav.filter(|_| crate::interiors::nav_floor_on()) {
            w = w.with_nav_floor(&nav_tris_of_cell(n, cell));
        }
        Some(w)
    }

    /// (r630) The region's navmesh, if it has one.
    pub fn nav(&self) -> Option<&sk_sim::nav::sknav::NavData> {
        self.nav.as_ref()
    }

    /// (r534) Is there ground within `depth` under `p` in the region's collision? None: the region has no collision to say.
    pub fn ground_within(&self, p: Vec3, depth: f32) -> Option<bool> {
        self.world.ground_within(p, depth)
    }

    /// (r1137) Does the region's collision hold the cell of `p` (`World::covers`)? A world with no bounds (an interior's) holds all.
    pub fn ground_covers(&self, p: Vec3) -> bool {
        self.world.covers(p)
    }

    /// (round 273) The region's sandbox references (furniture, idle markers, markers) and how many furniture markers it has.
    pub fn sandbox_refs(&self) -> (usize, usize, usize) {
        let furn = self.region.objects.values().filter(|o| matches!(o.kind, aibrain::ObjKind::Furniture { .. })).count();
        (self.region.objects.len(), furn, self.region.markers.values().map(|m| m.len()).sum())
    }

    /// (round 273) Is `furn` a furniture reference this region has markers for (a Sit / Sleep it can run)?
    pub fn has_furniture(&self, furn: u32) -> bool {
        self.region.markers.contains_key(&furn)
    }

    /// The space's collision (the streamed cells' world, rebuilt as they come and go).
    pub fn set_world(&mut self, world: Box<dyn World>) {
        self.world = world;
        self.apply_gates(); // (r970, SK_SERVER_GATES)
    }

    /// (r972) `World::set_held_open` on the region's collision.
    pub fn set_held_open(&mut self, forms: &[(u32, bool)]) {
        self.world.set_held_open(forms);
    }

    /// (r577, `SK_REGION_NAV`) A streamed exterior region's navmesh: the meshes of its space's grid `cells` (the loaded ones, the cells
    /// the games have: interest management), one set shared from the store's mesh cache, named as fights.rs `arena_nav` names it (the
    /// worldspace as its own world, so a point's candidate meshes are its grid cell's: nav::route `candidates`). Called when the
    /// space's cells change (streamnpcs `on_stream`, with the collision), never per tick. Returns the meshes held (0: switch off or none).
    pub fn set_exterior_nav(&mut self, store: &sk_sim::nav::store::Store, cells: &std::collections::BTreeSet<(i32, i32)>) -> usize {
        if !crate::interiors::region_nav_on() {
            return 0;
        }
        self.set_load_doors(store);
        let space = self.cell;
        let forms: Vec<u32> = cells.iter().flat_map(|&(x, y)| store.of_grid(space, x as i16, y as i16).iter().copied()).collect();
        if forms.is_empty() {
            self.nav = None;
            return 0;
        }
        self.nav = Some(sk_sim::nav::sknav::NavData { set: store.set_of(&forms), infos: BTreeMap::new(), doors: BTreeMap::new(), worlds: BTreeMap::from([(space, space)]) });
        self.nav.as_ref().map_or(0, |n| n.set.meshes.len())
    }

    /// An NPC's scale (its 3D root's): the race's height x the NPC's height x the reference's scale (--sim-scale's when
    /// given, else the placed reference's XSCL). None when the world export lacks the NPC.
    fn actor_scale(&self, form: u32, base: u32) -> Option<f32> {
        match self.ref_scales.get(&form) {
            Some(&xs) => self.world_data.actor_body(base, None).map(|(_, _, s)| s * xs),
            None => self.world_data.actor_body(base, Some(form)).map(|(_, _, s)| s),
        }
    }

    /// Move the same entity. Drop its previous route or seat, then resume its package
    /// from the new position without raising a second package Begin or taking a game pose.
    pub(crate) fn script_move(&mut self, form: u32, pos: [f32; 3], unsupported: bool) -> bool {
        let Some(&id) = self.driven.get(&form) else { return false };
        let Some(e) = self.state.entities.get_mut(&id) else { return false };
        let dest = Vec3::new(pos[0], pos[1], pos[2]);
        if e.pos == dest {
            return false;
        }
        let old = e.pos;
        e.pos = dest;
        e.vel = Vec3::ZERO;
        e.intent = Default::default();
        e.ai = sk_sim::state::Ai { home: dest, goal: dest, ..Default::default() };
        self.ai.remove(id);
        if unsupported {
            self.hold.insert(form);
        } else {
            self.hold.remove(&form);
        }
        self.place_ref(form, self.cell, pos);
        if let Some(&pkg) = self.active.get(&id) {
            // These regions publish NPC batches. No game predicts their package inputs.
            self.put_on(form, id, pkg, &mut Vec::new());
        }
        println!("interiors: {form:08X} script MoveTo in {:08X}: ({:.0},{:.0},{:.0}) -> ({:.0},{:.0},{:.0})", self.cell, old.x, old.y, old.z, pos[0], pos[1], pos[2]);
        true
    }

    /// Set the references' scales (--sim-scale) and rescale every server-driven NPC already here by them.
    /// --sim-place: a server-driven NPC starts at `pos` facing `yaw_deg` (0 north, 90 east) instead of at its placed reference. Before
    /// any game has said hello (the snapshot each game is sent carries it; every game's puppet is set where the server has it).
    pub fn place_driven(&mut self, form: u32, pos: [f32; 3], yaw_deg: f32) {
        let Some(&id) = self.driven.get(&form) else {
            println!("sim: {form:08X} is not server-driven: --sim-place ignored");
            return;
        };
        if let Some(e) = self.state.entities.get_mut(&id) {
            e.pos = Vec3::new(pos[0], pos[1], pos[2]);
            e.yaw = yaw_deg.to_radians();
            e.vel = Vec3::ZERO;
            println!("sim: {form:08X} placed at ({:.0}, {:.0}, {:.0}) facing {yaw_deg:.0} deg (--sim-place)", pos[0], pos[1], pos[2]);
        }
    }

    /// (mq-run round 154, `SK_NPC_KEYS`, default on) The sim's NPCs hold the door keys the story has given them: for each key a door
    /// the sim drives is locked with (`Items::keys`), a driven NPC's count follows the story's (`holds(form, key)`: the scripts'
    /// AddItem/RemoveItem, MQ106 Fragment_6 gives Delphine 000990DF), so her door probe opens the wardrobe 00093BCD on her way down
    /// to the cellar as the engine's Activate does for a key holder. Returns log lines (a change only).
    pub fn sync_keys(&mut self, holds: impl Fn(u32, u32) -> bool) -> Vec<String> {
        let keys: std::collections::BTreeSet<u32> = self.state.ext.items.keys.values().copied().collect();
        let npcs: Vec<(u32, EntityId)> = self.driven.iter().filter(|(_, id)| self.state.entities.get(id).is_some_and(|e| e.kind == Kind::Npc)).map(|(&f, &id)| (f, id)).collect();
        let mut log = Vec::new();
        for (form, id) in npcs {
            for &key in &keys {
                let (want, have) = (holds(form, key), self.state.ext.items.count(id, key) > 0);
                if want == have {
                    continue;
                }
                if want {
                    self.state.ext.items.add(id, key, 1);
                } else if let Some(b) = self.state.ext.items.bags.get_mut(&id) {
                    b.remove(&key);
                }
                log.push(format!("sim: {form:08X} {} key {key:08X} (the story's)", if want { "holds" } else { "no longer holds" }));
            }
        }
        log
    }

    /// The story NPCs the Story Guardian protects (forms: a running quest's alias holds them, or essential), set by the
    /// server from its story (statepipe's `story_keeps` predicate, gym/mq-run-7). Physical play never loses or kills them
    /// (storyragdoll.rs).
    pub fn set_story_protected(&mut self, forms: &[u32]) {
        let ids: Vec<u32> = forms.iter().filter_map(|f| self.driven.get(f).copied()).collect();
        let mut sorted = ids.clone();
        sorted.sort_unstable();
        sorted.dedup();
        if sorted == self.story_guard.protected_ids() {
            return;
        }
        println!("sim: the Story Guardian's list: {}", forms.iter().filter(|f| self.driven.contains_key(f)).map(|f| format!("{f:08X}")).collect::<Vec<_>>().join(" "));
        self.story_guard.set_protected(ids);
    }

    /// A death reported for `form` now refused because it is physical play's (down, held or just up): `story_keeps` ORs it in.
    pub fn story_keeps_physical(&self, form: u32) -> bool {
        self.driven.get(&form).is_some_and(|&id| self.story_guard.keeps_death(id, self.state.tick as f64 * sk_sim::sim::DT as f64))
    }

    /// After each step: a protected story NPC up again after physical play somewhere it could be lost is put back where it
    /// last stood, by a server Place every game is relayed.
    fn guard_story_npcs(&mut self, out: &mut Vec<Out>) {
        let now = self.state.tick as f64 * sk_sim::sim::DT as f64;
        for id in self.story_guard.protected_ids() {
            let Some(e) = self.state.entities.get(&id) else { continue };
            let seen = crate::storyragdoll::Seen { pos: [e.pos.x, e.pos.y, e.pos.z], yaw: e.yaw, ragdoll: e.has(flag::RAGDOLL), grounded: e.has(flag::GROUNDED) };
            if let Some(back) = self.story_guard.observe(id, seen, now) {
                println!("sim: story NPC {:08X} lost after physical play at ({:.0}, {:.0}, {:.0}): put back at ({:.0}, {:.0}, {:.0})", e.form, e.pos.x, e.pos.y, e.pos.z, back.pos[0], back.pos[1], back.pos[2]);
                let i = self.stamp_server(InputKind::Place { entity: id, pos: Vec3::new(back.pos[0], back.pos[1], back.pos[2]), yaw: back.yaw });
                self.relay(out, &i, 0, 0);
            }
        }
    }

    /// Each armed story NPC's `Stats::kept` follows the Story Guardian's list (`set_story_protected`), by the server's Fighter
    /// input (relayed: every game's sim keeps it too). A kept NPC's lethal blow in the sim's combat is a knock-down, never a death
    /// (features/combat.rs `keep_story_down`): the coordinator's rule, ragdoll.md "Blend and sync, round 6".
    ///
    /// (mq-run round 122, leg 6, batch-1130-0338/eade9ff5: Delphine, protected but never armed, took the players' blows aimed at a
    /// Dragonborn cultist ambush in the Sleeping Giant as the unarmed Nord the sim makes of anyone struck without a Fighter
    /// (combat.rs `fighter`), not kept, and the sim killed her at MQ106 40: `sim: combat death 2001 by 1003`, `story: 00013485
    /// died`, every game showing her alive and MQ106 42's talk never came. Essential and quest-alias actors do not die in the
    /// game (Actor::IsEssential / the alias's Essential flag: bleed-out instead). So a protected NPC with no loadout gets that same
    /// default loadout, kept, before any blow; and one struck first keeps its pools. `kept_unarmed` false: the armed ones only, as
    /// before.)
    fn sync_kept(&mut self, out: &mut Vec<Out>) {
        let mut ids: std::collections::BTreeSet<EntityId> = self.armed.iter().copied().collect();
        if self.kept_unarmed {
            ids.extend(self.story_guard.protected_ids());
        }
        for entity in ids {
            let want = self.story_guard.is_protected(entity);
            let stats = match self.state.ext.combat.fighters.get(&entity) {
                Some(f) if f.stats.kept != want => {
                    let mut stats = f.stats.clone();
                    stats.kept = want;
                    stats
                }
                // (an armed one's loadout is on its way: the Fighter stamped this tick, applied at the step)
                None if want && !self.armed.contains(&entity) && self.state.entities.get(&entity).is_some_and(|e| e.kind == Kind::Npc && !e.has(flag::DEAD)) => {
                    let mut stats = sk_sim::combat::Stats::unarmed_nord();
                    stats.kept = true;
                    stats
                }
                _ => continue,
            };
            let form = self.state.entities.get(&entity).map_or(0, |e| e.form);
            println!("sim: {form:08X} {}", if want { "kept: a story NPC, its lethal blows knock it down (the Story Guardian's list)" } else { "no longer kept" });
            let i = self.stamp_server(combat::op::Fighter { entity, stats: Box::new(stats) }.into());
            self.relay(out, &i, 0, 0);
        }
    }

    /// --seed-saves (savefile.rs): the region's NPCs where the checkpoint's saves have them, before any game says hello (the snapshot each game
    /// is sent carries it). One the saves have in this region's cell starts at their spot; one they have in another space is not here: out of
    /// the region (its world stream region drives it there, streamnpcs.rs, else its games' engines), never shown in this cell. (gym/npc-place-1:
    /// Embry, placed in the inn, is in Riverwood in every game's save; the server held him at his placed spot by the fire.) An actor placed
    /// elsewhere that the saves have in this cell is adopted here, as a cell that loads adopts its own. Returns (the forms that left, the log).
    pub fn seed_places(&mut self, seeds: &crate::savefile::Seeds) -> (Vec<u32>, Vec<String>) {
        let (mut gone, mut log) = (Vec::new(), Vec::new());
        let npcs: Vec<(u32, EntityId)> = self.state.entities.values().filter(|e| e.kind == Kind::Npc).map(|e| (e.form, e.id)).collect();
        for (form, id) in npcs {
            let Some(p) = seeds.get(form).copied() else { continue };
            let Some(e) = self.state.entities.get_mut(&id) else { continue };
            let was = [e.pos.x, e.pos.y, e.pos.z];
            if p.space == self.cell {
                e.pos = Vec3::new(p.pos[0], p.pos[1], p.pos[2]);
                e.yaw = p.yaw;
                e.vel = Vec3::ZERO;
                log.push(format!("sim: {form:08X} starts where the saves have it, ({:.0}, {:.0}, {:.0}), not at its placed ({:.0}, {:.0}, {:.0}) (--seed-saves)", p.pos[0], p.pos[1], p.pos[2], was[0], was[1], was[2]));
                continue;
            }
            if self.driven.contains_key(&form) {
                self.release(form);
            } else {
                self.state.entities.remove(&id);
                self.state.ext.races.remove(&id);
            }
            let why = format!("the saves have it in {:08X} at ({:.0}, {:.0}, {:.0}), not in {:08X}: not in this region (--seed-saves)", p.space, p.pos[0], p.pos[1], p.pos[2], self.cell);
            log.push(format!("sim: {form:08X}: {why}; it was at its placed ({:.0}, {:.0}, {:.0})", was[0], was[1], was[2]));
            self.legacy.insert(form, why);
            gone.push(form);
        }
        // (placed elsewhere, here in the saves)
        let here: Vec<(Entity, u32, u32)> = seeds
            .places
            .iter()
            .filter(|(f, p)| p.space == self.cell && !self.driven.contains_key(f) && !self.state.entities.values().any(|e| e.form == **f) && seeds.base(**f) != 0)
            .map(|(&f, p)| (Entity::new(f, Kind::Npc, f, Vec3::new(p.pos[0], p.pos[1], p.pos[2]), p.yaw), seeds.base(f), self.cell))
            .collect();
        if !here.is_empty() {
            let forms: Vec<u32> = here.iter().map(|h| h.0.form).collect();
            let got = self.adopt(here, &|_, _| None);
            for f in forms {
                log.push(match got.contains(&f) {
                    true => format!("sim: {f:08X} is in this cell in the saves: adopted at their spot (--seed-saves)"),
                    false => format!("sim: {f:08X} is in this cell in the saves, not driven: {}", self.legacy.get(&f).map_or("-", |s| s.as_str())),
                });
            }
        }
        (gone, log)
    }

    pub fn set_ref_scales(&mut self, scales: BTreeMap<u32, f32>) {
        self.ref_scales = scales;
        let driven: Vec<(u32, EntityId)> = self.driven.iter().map(|(f, id)| (*f, *id)).collect();
        for (form, id) in driven {
            let Some(&base) = self.bases.get(&form) else { continue };
            let sc = self.actor_scale(form, base).or_else(|| self.ref_scales.get(&form).copied());
            if let Some(sc) = sc {
                self.state.ext.races.set_scale(id, sc);
                println!("sim: {form:08X} scale {sc:.3} (its ragdoll is built at it)");
            }
        }
    }

    /// (r915, SK_TAKEOVER_STATE) Where an actor in furniture `seat` is: the first marker free for `form` and its place, the one the
    /// walk into it ends on (runner.rs `furniture_walk`: the marker's x, y at the furniture's height). Err: why it cannot start there.
    fn seat_spot(&self, seat: u32, form: u32) -> Result<(u8, Vec3), String> {
        let o = self.region.objects.get(&seat).ok_or("which is no reference of this region")?;
        let n = match o.kind {
            aibrain::ObjKind::Furniture { markers, .. } if markers > 0 => markers,
            aibrain::ObjKind::Furniture { .. } => return Err("a furniture with no enabled marker known here".into()),
            _ => return Err("which is no furniture here".into()),
        };
        let m = (0..n.min(255) as u8).find(|m| self.ai.marker_holder(seat, *m).is_none_or(|u| u == form)).ok_or("whose markers are all other actors'")?;
        let marker = self.region.markers.get(&seat).and_then(|v| v.get(m as usize)).map_or(o.pos, |p| p.0);
        Ok((m, Vec3::new(marker.x, marker.y, o.pos.z)))
    }

    /// NPCs of cells that came in: each (entity, base, its cell) is server-driven when the engine's package selection decides it from the
    /// server's data (else it stays its games' engines', said in `legacy`), and not when `skip` says why not (a foe of the players: fights.rs's;
    /// a quest's alias: the story's). Returns the forms now driven. The entity's id is its reference (the inn's numbering is the inn's).
    pub fn adopt(&mut self, npcs: Vec<(Entity, u32, u32)>, skip: &dyn Fn(u32, u32) -> Option<String>) -> Vec<u32> {
        let new: Vec<u32> = npcs.iter().map(|n| n.1).filter(|b| !self.packages.has_lists(*b)).collect();
        if let (false, Some(text)) = (new.is_empty(), self.packages_text.clone()) {
            let more = base_packages(&text, &new);
            self.packages.merge(more);
            self.add_cond_forms(); // (r757, SK_ALIAS_COND_FORMS)
        }
        // (r628) an actor's quest-alias packages come before its own list at adoption too (AI.md 4.1 step 1, `decide_packages`'s rule):
        // an interior / exterior region is told them for the alias actors it is offered (interiors.rs `hand_story`)
        let stacks: Vec<u32> = if self.alias_packages_on { npcs.iter().filter_map(|n| self.alias_packages.get(&n.0.form)).flatten().copied().collect() } else { Vec::new() };
        self.ensure_alias_packages(&stacks);
        let races = sk_sim::races::Races::installed();
        let hour = self.game_hour();
        let mut driven = Vec::new();
        for (e, base, cell) in npcs {
            let form = e.form;
            if let Some(why) = skip(form, base) {
                self.legacy.insert(form, why);
                continue;
            }
            self.npc_cell.insert(form, cell);
            if self.packages_text.is_none() {
                self.legacy.insert(form, "no package export on this machine (packages.txt)".into());
                continue;
            }
            let alias: Vec<u32> = if self.alias_packages_on { self.alias_packages.get(&form).cloned().unwrap_or_default() } else { Vec::new() };
            let chosen = choose_alias(&self.packages, &self.world_data, &self.stages, base, form, cell, &alias, hour, self.clock);
            // (r662, SK_ADOPT_RUNS) taken only when the region runs the chosen package (`runs_package`), not to hold its placed pose
            let chosen = chosen.and_then(|pkg| if adopt_runs_on() { self.runs_package(pkg, form).map(|_| pkg) } else { Ok(pkg) });
            // (r722; SK_PACKAGE_OWN_TREE productionized by r760) and a package that seats it only into furniture this region can enter (`seat_refusal`): a
            // template-less package's own Sit / Sleep (Arvel's web, a draugr's alcove) is the region's now, and with no enabled marker known
            // its leaf would fail at once and the NPC stand where the engine has it seated or lying
            self.bar_furniture(form, base, furn_keyword_on());
            // (r915, SK_TAKEOVER_STATE) where the server has it now: in the furniture its ledger says (the caller's `takeover_seats`), or
            // the one a parked entity came back in (its own state, carried whole); the seat's refusal is judged from that marker
            let carried = (e.has(flag::SEATED) && e.has(flag::FURN_TARGET) && e.ai.target != 0).then_some(e.ai.target);
            let held = self.takeover_seats.remove(&form).filter(|&s| s != 0).or(carried).filter(|_| self.takeover_state && !self.hold.contains(&form));
            let spot = held.and_then(|s| self.seat_spot(s, form).ok());
            let at = spot.map_or([e.pos.x, e.pos.y, e.pos.z], |p| [p.1.x, p.1.y, p.1.z]);
            // (r983, SK_LOAD_POSE) no walk ends in its Sit / Sleep furniture: the engine has it in there from its cell's load
            let mut posed = None;
            let chosen = chosen.and_then(|pkg| match self.seat_refusal(pkg, form, Some(at)) {
                Some(why) => match held.is_none().then(|| self.load_pose(pkg, form, &e)).flatten() {
                    Some(seat) => {
                        posed = Some(seat);
                        Ok(pkg)
                    }
                    None => Err(why),
                },
                None => Ok(pkg),
            });
            let held = held.or(posed);
            match chosen {
                Ok(_) => {
                    let mut e = e;
                    if let Some(seat) = held {
                        // (r1007) a seat an earlier run's ledger gave it that it may not use: out of it
                        let may = posed.is_some() || self.region.objects.get(&seat).is_none_or(|o| self.region.may_use(form, o));
                        match self.seat_spot(seat, form).and_then(|s| if may { Ok(s) } else { Err("a furniture whose keyword it does not have".into()) }) {
                            Ok((m, pos)) => {
                                // the end state of the sim's ENTER_FURNITURE (sk-sim sim.rs): on the marker, in the furniture, seated
                                self.ai.hold_marker(seat, m as u32 + 1, form);
                                (e.pos, e.vel) = (pos, Vec3::ZERO);
                                e.ai.mode = sk_sim::sim::mode::ACTIVITY;
                                (e.ai.target, e.ai.goal) = (seat, pos);
                                e.set(flag::FURN_TARGET, true);
                                e.set(flag::SEATED, true);
                                self.seated_start.insert(e.id, (seat, pos));
                                if let Some(floor) = self.floor_under_seat(seat, m).filter(|_| load_pose_on()) {
                                    self.hung.insert(e.id, (seat, floor));
                                }
                                if posed.is_some() {
                                    // (r983) nobody was told of it yet: its `furn` fact goes out with its first tick; it faces as its marker does
                                    e.yaw = self.region.markers.get(&seat).and_then(|v| v.get(m as usize)).map_or(e.yaw, |p| p.1);
                                    self.seats_loaded.push((form, seat)); // (r1028)
                                    println!("sim: {form:08X} starts in its furniture {seat:08X}, where its package has it at its cell's load: seated by the server, no walk ends there (SK_LOAD_POSE)");
                                } else {
                                    self.told_facts.insert(("furn", form), seat as i32); // (the ledger has it: nothing to tell, and never `furn 0`)
                                    println!("sim: {form:08X} taken over in its furniture {seat:08X} (the server's seat for it): it starts there, seated, with no walk (SK_TAKEOVER_STATE)");
                                }
                            }
                            Err(why) => {
                                e.set(flag::SEATED, false);
                                e.set(flag::FURN_TARGET, false);
                                println!("sim: {form:08X} taken over: the server has it in {seat:08X}, {why}: it starts standing (SK_TAKEOVER_STATE)");
                            }
                        }
                    }
                    let id = e.id;
                    self.bases.insert(form, base);
                    if let Some(&race) = races.npcs.get(&base) {
                        self.state.ext.races.insert(id, race);
                    }
                    self.state.ext.races.set_traits(id, sk_sim::features::ragdoll::traits_of_base(base));
                    if let Some(sc) = self.actor_scale(form, base) {
                        self.state.ext.races.set_scale(id, sc);
                    }
                    self.state.insert(e);
                    self.driven.insert(form, id);
                    self.legacy.remove(&form);
                    driven.push(form);
                }
                Err(why) => {
                    self.legacy.insert(form, why);
                }
            }
        }
        driven
    }

    /// A driven NPC whose cell went away (or that a fight took): out of the region with its full state (the caller parks it).
    pub fn release(&mut self, form: u32) -> Option<(Entity, u32, u32)> {
        let id = self.driven.remove(&form)?;
        self.active.remove(&id);
        self.ai.remove(id);
        self.ai.free_markers(form); // (r915: one `adopt` seated and the brain never ran)
        self.seated_start.remove(&id);
        self.hung.remove(&id);
        self.undecided.remove(&form);
        self.told_facts.retain(|(_, f), _| *f != form);
        let base = self.bases.remove(&form).unwrap_or(0);
        self.region.barred.remove(&form);
        let cell = self.npc_cell.remove(&form).unwrap_or(self.cell);
        let e = self.state.entities.remove(&id)?;
        self.state.ext.races.remove(&id);
        Some((e, base, cell))
    }

    /// Driven NPCs and their positions (entity id = form).
    pub fn driven_positions(&self) -> Vec<(u32, [f32; 3])> {
        self.driven.iter().filter_map(|(&f, id)| self.state.entities.get(id).map(|e| (f, [e.pos.x, e.pos.y, e.pos.z]))).collect()
    }

    /// (r952) Where one driven NPC is (`driven_positions`' answer for it).
    pub fn driven_position(&self, form: u32) -> Option<[f32; 3]> {
        self.driven.get(&form).and_then(|id| self.state.entities.get(id)).map(|e| [e.pos.x, e.pos.y, e.pos.z])
    }

    /// (r893) Every driven NPC's pose: (form, base, position, heading) (detect.rs judges the players outdoors against them).
    pub fn driven_poses(&self) -> Vec<(u32, u32, [f32; 3], f32)> {
        self.driven.iter().filter_map(|(&f, id)| self.state.entities.get(id).map(|e| (f, self.bases.get(&f).copied().unwrap_or(0), [e.pos.x, e.pos.y, e.pos.z], e.yaw))).collect()
    }

    /// A driven NPC's base (0: not driven).
    pub fn base_of(&self, form: u32) -> u32 {
        self.bases.get(&form).copied().unwrap_or(0)
    }

    /// A game's player in this region without the sim protocol (an exterior region: the games follow it through the NPCs' batches and facts, no
    /// prediction there yet): its entity joins, as a hello would make it.
    pub fn join_silent(&mut self, player: u16) {
        let mut out = Vec::new();
        self.hello(player, &sk_sim::sim_hash_hex(), &mut out);
    }

    /// Is this game's player in the region?
    pub fn has_player(&self, player: u16) -> bool {
        self.players.contains_key(&player)
    }

    /// The game hour the brain and the package schedules read: the world clock's, else the session clock (10:00 at the
    /// start, the engine's timescale 20).
    pub fn game_hour(&self) -> f32 {
        let real = self.state.tick as f32 / TICK_HZ as f32;
        self.hour.map_or(SESSION_START_HOUR + real * 20.0 / 3600.0, |h| h as f32).rem_euclid(24.0)
    }

    /// The `cells` message: the world's identity, its space and the cells it is built from (the inn: its interior cell),
    /// so a game knows whether its own world is the server's (and, with the plugin's cell builder, which cells to build).
    pub fn cells_payload(&self) -> String {
        format!("{:016x} int:{:08X} i-{:08X}", self.world.identity(), self.cell, self.cell)
    }

    /// Each game's player's reported state for the condition functions (by player id).
    pub fn player_facts(&self) -> BTreeMap<u16, crate::papyrus::model::PlayerFacts> {
        let mut f = self.facts.clone();
        // HasPerk reads the perks the game's loadout (`pfighter` perks=) lists
        for (p, g) in &self.gear {
            let f = f.entry(*p).or_default();
            f.perks = Some(g.perks.clone());
            // (round 415) GetEquipped reads what the loadout lists worn and held: every worn ARMO, the hands' objects, the ammunition
            f.worn = Some(worn_of(g));
        }
        f
    }

    /// A server-driven NPC's health and its maximum, where the server's combat holds its pool (a fighter: the `Fighter` loadout's
    /// health is the maximum, the entity's the current); None otherwise (the game's own).
    pub fn npc_health(&self, npc_form: u32) -> Option<(f32, f32)> {
        let id = self.driven.get(&npc_form)?;
        let f = self.state.ext.combat.fighters.get(id)?;
        let e = self.state.entities.get(id)?;
        Some((e.health, f.stats.health))
    }

    /// A server-driven NPC's detection level of a game's player (the server's detection, docs/re/AI.md 11); None when the
    /// NPC isn't one the server drives or the inputs aren't known.
    pub fn detection_of(&mut self, npc_form: u32, player: u16) -> Option<i32> {
        let (&npc, &pl) = (self.driven.get(&npc_form)?, self.players.get(&player)?);
        detect(&self.state, self.world.as_mut(), &self.world_data, &self.detect_data, &self.bases, npc, pl).ok().map(|(l, _)| l)
    }

    /// The running package's interrupt flags of the NPCs the server knows: those it drives (their active package), and the
    /// packages games reported for others (`reported`: NPC reference -> package, 0 none). An unknown package is left out.
    pub fn running_packages(&self, reported: &BTreeMap<u32, u32>) -> Vec<(u32, Option<sk_sim::ai::conditions::RunningPackage>)> {
        use sk_sim::ai::conditions::RunningPackage;
        let mut out: BTreeMap<u32, Option<RunningPackage>> = BTreeMap::new();
        for (&npc, &pkg) in reported {
            if pkg == 0 {
                out.insert(npc, None);
            } else if let Some(&r) = self.package_flags.get(&pkg) {
                out.insert(npc, Some(r));
            }
        }
        for (&form, id) in &self.driven {
            if let Some(&pkg) = self.active.get(id) {
                match self.package_flags.get(&pkg) {
                    Some(&r) => {
                        out.insert(form, Some(r));
                    }
                    None => {
                        out.remove(&form);
                    }
                }
            }
        }
        out.into_iter().collect()
    }

    pub fn world_identity(&self) -> u64 {
        self.world.identity()
    }

    pub fn driven(&self, form: u32) -> bool {
        self.driven.contains_key(&form)
    }

    /// (r731) The package the region runs for NPC `form` now (its last package decision); None: not driven or not decided yet.
    pub fn package_now(&self, form: u32) -> Option<u32> {
        self.driven.get(&form).and_then(|id| self.active.get(id).copied())
    }

    /// (r1004) The interrupt flags of the package the region runs for NPC `form` now. None: not driven, not decided yet, or not in the data.
    pub fn package_flags_now(&self, form: u32) -> Option<u16> {
        Some(self.package_flags.get(&self.package_now(form)?)?.interrupt_flags)
    }

    /// Server-driven NPCs (the forms every game must puppet).
    /// Where the region has each NPC it drives: (form, space, position); the space is the region's cell (`shieldkin.npc place`, main.rs
    /// tick_away_places: told to the games in another space, which get no batch for it).
    pub fn driven_places(&self) -> Vec<(u32, u32, [f32; 3])> {
        self.driven.iter().filter_map(|(&f, id)| self.state.entities.get(id).filter(|e| e.kind == Kind::Npc).map(|e| (f, self.cell, [e.pos.x, e.pos.y, e.pos.z]))).collect()
    }

    /// (r849) What this region has `form` doing: its place, the words, and whether it is something (`Brain::doing`; held: a hold has it).
    pub fn doing(&self, form: u32) -> Option<([f32; 3], String, bool)> {
        let id = self.driven.get(&form)?;
        let e = self.state.entities.get(id)?;
        let (mut words, some) = self.ai.doing(*id);
        let seated = e.has(sk_sim::state::flag::SEATED);
        if seated {
            words += ", seated";
        }
        if let Some(why) = self.not_at_its_place(form) {
            words += &format!(", NOT AT ITS PLACE: {why}");
        }
        Some(([e.pos.x, e.pos.y, e.pos.z], words, some || seated))
    }

    /// (r989, tests) `Brain::marker_users`.
    pub fn marker_users(&self, r: u32) -> Vec<u32> {
        self.ai.marker_users(r)
    }

    /// (r989, tests) What `form`'s Sandbox may do and where it looks (`Brain::sandbox_state`).
    pub fn sandbox_state(&self, form: u32) -> Option<(u32, sk_sim::ai::sandbox::Location, Vec<u32>, bool)> {
        self.ai.sandbox_state(*self.driven.get(&form)?)
    }

    pub fn driven_npcs(&self) -> Vec<u32> {
        self.driven.iter().filter(|(_, id)| self.state.entities.get(id).is_some_and(|e| e.kind == Kind::Npc)).map(|(&f, _)| f).collect()
    }

    /// A server-driven NPC's reference scale when the server sets it (--sim-scale: the scene's scaled NPC), the value the engine's
    /// `SetScale` takes (its 3D root is the race's height x the NPC's height x this). None: the placed reference's own, the same in
    /// every game's data. Shared state, so every game takes it from the server (`shieldkin.npc server`'s `FORM:S` tokens).
    /// Round 15 (ragdoll.md "Blend and sync, round 15"): every server-driven NPC the world export places, not only --sim-scale's: its
    /// placed reference's XSCL (1 when it has none). A game's save can hold its own (Bjorn's had Orgnar at 0.97, the others 1.00), so
    /// the server's is sent for all of them and every game draws the one scale. None: a reference the export does not place.
    pub fn ref_scale(&self, form: u32) -> Option<f32> {
        self.ref_scales.get(&form).copied().or_else(|| placed_scale(&self.world_data, form))
    }

    /// (mq-run round 64, leg 6's MQ106 50) The doors the sim drives follow the state pipeline's ledger: a game's unlock or open of one
    /// (its own player's key or hand, `state: set #N lock|door`) reaches the sim's entity (an InputKind::Flag from the server), so the
    /// sim's NPC on a path through it opens it (the door probe) or walks through it, as in every game. Before, the sim's door kept the
    /// export's lock for good: Delphine's MQ106DelphineToGearUp stalled at the wardrobe's secret door 00093BCD (locked, key 000990DF)
    /// that every game showed unlocked and open. `fact(form)`: the ledger's (open, locked), None where it has none. Returns log lines.
    pub fn follow_door_facts(&mut self, fact: impl Fn(u32) -> (Option<bool>, Option<bool>), out: &mut Vec<Out>) -> Vec<String> {
        let doors: Vec<(u32, EntityId, bool, bool)> = self
            .driven
            .iter()
            .filter_map(|(&f, &id)| self.state.entities.get(&id).filter(|e| e.kind == Kind::Door).map(|e| (f, id, e.has(flag::OPEN), e.has(flag::LOCKED))))
            .collect();
        let mut log = Vec::new();
        for (form, id, open, locked) in doors {
            let (want_open, want_locked) = fact(form);
            for (f, now, want) in [(flag::LOCKED, locked, want_locked), (flag::OPEN, open, want_open)] {
                let Some(want) = want.filter(|&w| w != now) else { continue };
                if f == flag::OPEN && self.door_press.on {
                    if self.pending.values().any(|i| matches!(i.kind, InputKind::Activate { target, .. } if target == id)) {
                        continue; // (r1138, doorpress.rs rule 1) a player's use of it is still to run: it carries the change out
                    }
                    self.door_press.by_ledger(form, self.state.tick);
                }
                let i = self.stamp_server(InputKind::Flag { entity: id, flag: f, on: want });
                self.relay(out, &i, 0, 0);
                log.push(format!("sim: door {form:08X} {} as the ledger has it", match (f == flag::LOCKED, want) { (true, true) => "locked", (true, false) => "unlocked", (false, true) => "open", (false, false) => "shut" }));
            }
        }
        log
    }

    /// `shieldkin.npc lost` payload for the driven NPCs ("" if none).
    pub fn lost_payload(&self) -> String {
        self.driven_npcs().iter().map(|f| format!("{f:08X}")).collect::<Vec<_>>().join(" ")
    }

    /// A game's round trip (ms), from the transport: the reaction lead follows the slowest game in the region.
    pub fn set_rtt(&mut self, player: u16, ms: u32) {
        self.rtts.insert(player, ms);
    }

    /// (round 451) The reaction lead, ticks: how far ahead the NPCs' combat decisions are stamped so every game in the region has
    /// them before its own sim reaches their tick (sk_sim client.rs `relay_lead_ticks` for the slowest game's round trip). 0 with
    /// the rule off or no game here (nobody predicts, so nobody can run ahead of a decision; the headless proofs keep their
    /// timing).
    pub fn react_lead(&self) -> Tick {
        if !self.react_lead_on {
            return 0;
        }
        let here = self.players.keys().filter(|p| self.poses.get(p).is_some_and(|(sp, _)| *sp == self.cell));
        match here.map(|p| self.rtts.get(p).copied().unwrap_or(0)).max() {
            Some(ms) => sk_sim::client::relay_lead_ticks(ms as f64 / 1000.0, sk_sim::client::MARGIN_S),
            None => 0,
        }
    }

    /// A server input stamped `ahead` ticks after this one (the reaction lead); relayed like any other.
    fn stamp_server_ahead(&mut self, kind: InputKind, ahead: Tick) -> Input {
        let i = self.seq.stamp(self.state.tick + ahead, None, SERVER, kind);
        self.pending.insert((i.tick, i.seq), i.clone());
        i
    }

    fn stamp_server(&mut self, kind: InputKind) -> Input {
        let i = self.seq.stamp(self.state.tick, None, SERVER, kind);
        self.pending.insert((i.tick, i.seq), i.clone());
        i
    }

    fn relay(&mut self, out: &mut Vec<Out>, i: &Input, from: u16, local: u64) {
        let mut w = sk_sim::codec::W::default();
        i.encode(&mut w);
        out.push(Out::Relay("relay".into(), format!("{} {from} {local}", hex(&w.b))));
        self.inputs_relayed += 1;
    }

    /// A game's `hello <SIM_HASH hex>`.
    pub fn hello(&mut self, player: u16, payload: &str, out: &mut Vec<Out>) {
        let theirs = payload.split_whitespace().next().and_then(|h| u64::from_str_radix(h, 16).ok());
        if theirs != Some(sk_sim::SIM_HASH) {
            self.refused += 1;
            out.push(Out::Refuse(player, format!("{} the plugin's sim ({}) is not this server's: update the plugin", sk_sim::sim_hash_hex(), payload.trim())));
            return;
        }
        let entity = *self.players.entry(player).or_insert(PLAYER_ENTITY_BASE + player as EntityId);
        if !self.state.entities.contains_key(&entity) {
            // the player enters the sim through the log (a Join stamped for that player), so every predictor has it too
            let (_, pos) = self.poses.get(&player).copied().unwrap_or((0, [0.0; 3]));
            let i = self.seq.stamp(self.state.tick, None, player as u32, InputKind::Join { entity, form: 0x14, pos: Vec3::new(pos[0], pos[1], pos[2]), yaw: 0.0 });
            self.pending.insert((i.tick, i.seq), i.clone());
            self.relay(out, &i, 0, 0);
        }
        out.push(Out::ToGame(player, "ok".into(), format!("{entity} {} {:016x} {player} {:x}", self.state.tick, self.world.identity(), self.world.gates())));
        out.push(Out::ToGame(player, "cells".into(), self.cells_payload()));
        out.push(Out::ToGame(player, "snap".into(), hex(&self.state.encode())));
        self.tell_pending(player, out);
        // which entities the server drives: the game predicts and shows only these through the sim (the rest stay legacy)
        out.push(Out::ToGame(player, "driven".into(), self.driven.keys().map(|f| format!("{f:08X}")).collect::<Vec<_>>().join(" ")));
        self.tell_bodies(player, out);
    }

    /// After a snapshot, to that game alone: every input the server holds for a tick it hasn't run (stamped at or after the
    /// snapshot's tick, so not in it). They were relayed when stamped, but only to the games in the region then: a game whose
    /// space the server didn't know yet (its first pose lost or behind its hello: 1% loss in the simserver suite) or that was
    /// elsewhere missed them, its own Join among them, and its sim parted from the server's for good (a hash mismatch in every
    /// check after). A game that did get one applies it once (Predictor::apply is idempotent by tick and seq). Sent as from 0,
    /// local 0: the snapshot cleared the game's own pending predictions, so none of these is one to swap.
    fn tell_pending(&self, player: u16, out: &mut Vec<Out>) {
        for i in self.pending.values() {
            let mut w = sk_sim::codec::W::default();
            i.encode(&mut w);
            out.push(Out::ToGame(player, "relay".into(), format!("{} 0 0", hex(&w.b))));
        }
    }

    /// The body stream's state for one game: the skeletons' bone names, then every ragdoll and loose item as told.
    fn tell_bodies(&mut self, player: u16, out: &mut Vec<Out>) {
        for sk in &self.skels.list {
            out.push(Out::BodyTo(player, bodies::message(bodies::MSG_SKEL, bodies::skel_payload(sk).as_bytes())));
        }
        let f = self.streamer.sync(&self.state, &self.skels);
        if self.body_log {
            for b in &f.bodies {
                println!("body: sync #{player} {} {} {:016x}", b.entity, f.tick, bodies::digest(b));
            }
        }
        out.push(Out::BodyTo(player, bodies::message(bodies::MSG_SYNC, &f.encode())));
    }

    /// A game entered the region: send it the region's state again (`ok` re-anchors its clock, `snap` its sim), since it
    /// got no relays while it was elsewhere. (The first in-game run: games that said hello outside the inn missed every
    /// relay until they came in, and every hash check mismatched.)
    pub fn resync(&mut self, player: u16, out: &mut Vec<Out>) {
        let Some(&entity) = self.players.get(&player) else { return };
        out.push(Out::ToGame(player, "ok".into(), format!("{entity} {} {:016x} {player} {:x}", self.state.tick, self.world.identity(), self.world.gates())));
        out.push(Out::ToGame(player, "cells".into(), self.cells_payload()));
        out.push(Out::ToGame(player, "snap".into(), hex(&self.state.encode())));
        self.tell_pending(player, out);
        out.push(Out::ToGame(player, "driven".into(), self.driven.keys().map(|f| format!("{f:08X}")).collect::<Vec<_>>().join(" ")));
        self.tell_bodies(player, out);
    }

    /// A game's `resync <its tick>`: its sim got a relayed input it could not place (older than its history: it ran far ahead of
    /// the server), so it asks for the region again rather than part from the server's sim for good (sk-sim client.rs `ask_resync`;
    /// mq-run round 30, the host's every hash check mismatched in sim-ragdoll-knock). Answered as `resync` on entering the region
    /// is, at most once a second per game (a snapshot is the region's whole state: a modified client can't flood the channel).
    pub fn resync_asked(&mut self, player: u16, payload: &str, out: &mut Vec<Out>) -> bool {
        if !self.players.contains_key(&player) {
            return false;
        }
        let now = self.state.tick;
        if self.resynced.get(&player).is_some_and(|&t| now < t + sk_sim::sim::TICK_HZ as Tick) {
            return false;
        }
        self.resynced.insert(player, now);
        println!("sim: #{player} asked for the region again at its tick {} (the server's {now}): an input it could not place", payload.trim());
        self.resync(player, out);
        true
    }

    /// A game's `in <input hex> <local id>`: its own player's input.
    pub fn input(&mut self, player: u16, payload: &str, out: &mut Vec<Out>) {
        let mut it = payload.split_whitespace();
        let (Some(h), local) = (it.next(), it.next().and_then(|l| l.parse::<u64>().ok()).unwrap_or(0)) else { return };
        let Some(&entity) = self.players.get(&player) else { return };
        let Some(bytes) = unhex(h) else { return };
        let mut r = sk_sim::codec::R::new(&bytes);
        let Ok(inp) = Input::decode(&mut r) else { return };
        if self.refuse_actions {
            // the slow vote hold (pause.rs): moving and blocking go on; anything that acts on the world is refused, never queued
            let acts = match &inp.kind {
                InputKind::Move { .. } => false,
                k => k.get::<combat::op::Block>().is_none(),
            };
            if acts {
                println!("sim: #{player}'s input refused: the party is voting (tick {})", inp.tick);
                return;
            }
        }
        // only its own player's actions; the client id and entity are the server's, never the game's claim
        let kind = match inp.kind {
            InputKind::Activate { target, .. } => InputKind::Activate { entity, target },
            InputKind::Move { fwd, strafe, yaw, run, .. } => InputKind::Move { entity, fwd, strafe, yaw, run },
            k => {
                use combat::op::{Attack, Block, Cast, Shout, Swing};
                if let Some(&Swing { target, .. }) = k.get::<Swing>() {
                    Swing { entity, target }.into()
                } else if let Some(&Shout { shout, held_ms, yaw, pitch, .. }) = k.get::<Shout>() {
                    Shout { entity, shout, held_ms, yaw, pitch }.into()
                } else if let Some(&Attack { target, kind, left, .. }) = k.get::<Attack>() {
                    Attack { entity, target, kind, left }.into()
                } else if let Some(&Block { on, .. }) = k.get::<Block>() {
                    Block { entity, on }.into()
                } else if let Some(&Cast { spell, target, hand, .. }) = k.get::<Cast>() {
                    Cast { entity, spell, target, hand }.into()
                } else if let Some(&ragdoll::op::Grip { hand, kind, target, body, point, pos, vel, .. }) = k.get::<ragdoll::op::Grip>() {
                    // a VR hand's grab, hold or release (input 28; the sim validates reach, strength and the target, and
                    // its gate --sim-grip). A protected story NPC is grabbed like anyone: the story guard keeps it, below
                    ragdoll::op::Grip { entity, hand, kind, target, body, point, pos, vel }.into()
                } else {
                    return;
                }
            }
        };
        if self.blow_seen_rule {
            if let Some(target) = Self::melee_target(&kind).filter(|&t| !self.party_foe(t)) {
                // (mq-run round 125) a swing at a server-driven NPC that is no foe of the party: the sim's hit only once this player's
                // game reports its own engine struck that NPC (`blow_seen`). The game's pick (Sim.cpp SwingTarget) was the nearest
                // server-driven actor and saw no other: leg 6 (batch-1130-0338), Freya's blows at a Cultist her game ran landed on
                // Delphine (entity 2001) in the sim, one of them (03:43:00.877, power, 30.4) with no engine hit on her at all.
                let now = self.state.tick;
                self.expire_blows(out);
                if self.seen_blows.remove(&(player, target)).is_some_and(|t| now <= t + BLOW_SEEN_TICKS) {
                    println!("sim: #{player}'s swing at {target} (no foe of the party): its game's engine struck it already: applied");
                } else {
                    if let Some((_, _, _, old)) = self.held_blows.insert((player, target), (now, inp.tick, kind, local)) {
                        self.blow_dropped(player, target, old, "a newer swing at it", out);
                    }
                    return;
                }
            }
        }
        if let InputKind::Activate { target, .. } = kind {
            // (r1138, doorpress.rs rule 2) a use of a door made before its last move was over: no game's sim has it
            let now = self.state.tick;
            if let Some((form, open, until)) = self.state.entities.get(&target).filter(|e| e.kind == Kind::Door).map(|e| (e.form, e.has(flag::OPEN), e.ai.until)) {
                if self.door_press.drops(player, form, inp.tick, inp.tick.max(now), until) {
                    // (what the door is once the ledger's change of this tick has run)
                    let open = self.pending.values().rev().find_map(|i| match i.kind { InputKind::Flag { entity, flag: flag::OPEN, on } if entity == target => Some(on), _ => None }).unwrap_or(open);
                    println!("sim: #{player}'s use of door {form:08X} at tick {} is no new one: the door was already moving ({}; SK_DOOR_ONE_USE)", inp.tick, if open { "open" } else { "shut" });
                    self.door_press.by_player(player, form, open, now);
                    self.refused += 1;
                    out.push(Out::ToGame(player, "drop".into(), format!("{local}")));
                    return;
                }
            }
        }
        let stamped = self.seq.stamp(self.state.tick, Some(inp.tick), player as u32, kind);
        self.pending.insert((stamped.tick, stamped.seq), stamped.clone());
        self.relay(out, &stamped, player, local);
    }

    /// (r1138, doorpress.rs rule 3) Whether `player`'s game saying driven door `form` is `open` only repeats a use already carried out,
    /// after someone else moved the door since.
    pub fn door_echo(&self, player: u16, form: u32, open: bool) -> bool {
        let have = self.driven.get(&form).and_then(|id| self.state.entities.get(id)).filter(|e| e.kind == Kind::Door).map(|e| e.has(flag::OPEN));
        have.is_some_and(|h| self.door_press.echo(player, form, open, h, self.state.tick))
    }

    /// A player's melee input's target (Attack, or Swing its alias), when it is an NPC of this region; None for anything else.
    fn melee_target(kind: &InputKind) -> Option<EntityId> {
        use combat::op::{Attack, Swing};
        kind.get::<Attack>().map(|a| a.target).or_else(|| kind.get::<Swing>().map(|s| s.target))
    }

    /// Is `target` a foe of the party in the sim: a player (their bodies are their own games': not this rule's), or an NPC whose sim
    /// fight is with a player (the sim's combat target). An NPC the sim does not have is no target of the sim's at all.
    fn party_foe(&self, target: EntityId) -> bool {
        let Some(e) = self.state.entities.get(&target) else { return true };
        if e.kind != sk_sim::state::Kind::Npc {
            return true;
        }
        self.combat.target(target).is_some_and(|t| self.players.values().any(|&p| p == t))
    }

    /// (mq-run round 125, `SK_BLOW_SEEN`) A player's game reports its own engine struck `form` (main.rs `on_hit`: the `hit` its HitSync
    /// sends the frame after the blow). A swing of that player's held for it (`input`) is applied now, stamped at this tick (a stand-in:
    /// the sim's swing starts at the report, about a hit frame after the game's; the client's own copy is moved there by the relay);
    /// with none held, the strike is noted for a swing that comes within BLOW_SEEN_TICKS. False when `form` is not one of the region's.
    pub fn blow_seen(&mut self, player: u16, form: u32, out: &mut Vec<Out>) -> bool {
        if !self.blow_seen_rule || !self.players.contains_key(&player) {
            return false;
        }
        let Some(&target) = self.driven.get(&form) else { return false };
        self.expire_blows(out);
        let now = self.state.tick;
        if let Some((_, asked, kind, local)) = self.held_blows.remove(&(player, target)) {
            println!("sim: #{player}'s swing at {form:08X} ({target}, no foe of the party): its game's engine struck it: applied");
            let stamped = self.seq.stamp(now, Some(asked), player as u32, kind);
            self.pending.insert((stamped.tick, stamped.seq), stamped.clone());
            self.relay(out, &stamped, player, local);
        } else {
            if self.seen_blows.len() > 256 {
                self.seen_blows.clear(); // (bounded: only the last moment matters)
            }
            self.seen_blows.insert((player, target), now);
        }
        true
    }

    /// The held swings whose game never reported a strike within BLOW_SEEN_TICKS: dropped (`blow_dropped`).
    fn expire_blows(&mut self, out: &mut Vec<Out>) {
        let now = self.state.tick;
        let old: Vec<((u16, EntityId), u64)> = self.held_blows.iter().filter(|(_, (t, _, _, _))| now > t + BLOW_SEEN_TICKS).map(|(k, (_, _, _, l))| (*k, *l)).collect();
        for ((player, target), local) in old {
            self.held_blows.remove(&(player, target));
            self.blow_dropped(player, target, local, "its game's engine never struck it", out);
        }
    }

    /// A held swing dropped: nothing of it reaches the sim. That game predicted it (its local copy waits for the relay), so it is told
    /// `drop <local>` and takes its copy out of its sim (sk-sim client.rs: the re-run undoes what the prediction showed). Not the region
    /// again (mq-run round 188, melee-orgnar on f50c0bb3): a snapshot replaced the game's sim, but the outcomes its abandoned run held
    /// for their settle (the dropped swing's predicted hit) were then said as the server's: a hit only the swinger's game showed.
    fn blow_dropped(&mut self, player: u16, target: EntityId, local: u64, why: &str, out: &mut Vec<Out>) {
        let form = self.driven.iter().find(|(_, &e)| e == target).map_or(0, |(&f, _)| f);
        println!("sim: #{player}'s swing at {form:08X} ({target}, no foe of the party) dropped: {why} (local {local}; SK_BLOW_SEEN=0 applies every swing)");
        self.refused += 1;
        if self.players.contains_key(&player) {
            out.push(Out::ToGame(player, "drop".into(), format!("{local}")));
        }
    }

    /// Held swings and noted strikes (tests).
    pub fn blows_waiting(&self) -> (usize, usize) {
        (self.held_blows.len(), self.seen_blows.len())
    }

    /// A game's player shouted inside the region (`shieldkin.voice shout <SHOU> <word 0..2> <yaw> <pitch>`, the word its
    /// game fired: ServerShouts' cast sink, Sim.cpp). The game's VoiceSpellFireHandler hold-back (input 24 from the game)
    /// never fired in a gym run (batch-1109-0956), so the voice's message is the player's shout: stamped here as that
    /// player's Shout input, with the hold the game's charge rule gives the word (0 / 500 / 900 ms), and relayed like any
    /// other input, so the sim fires it for every game. False when the player is not in the region or the line is junk.
    pub fn shout(&mut self, player: u16, payload: &str, out: &mut Vec<Out>) -> bool {
        let Some(&entity) = self.players.get(&player) else { return false };
        let mut it = payload.split_whitespace();
        let (Some(shout), Some(word), yaw, pitch) = (
            it.next().and_then(|s| u32::from_str_radix(s, 16).ok()),
            it.next().and_then(|w| w.parse::<u32>().ok()).filter(|&w| w < 3),
            it.next().and_then(|v| v.parse::<f32>().ok()).filter(|v| v.is_finite()).unwrap_or(0.0),
            it.next().and_then(|v| v.parse::<f32>().ok()).filter(|v| v.is_finite()).unwrap_or(0.0),
        ) else {
            return false;
        };
        if shout == 0 {
            return false;
        }
        let held_ms = [0, 500, 900][word as usize];
        let kind: InputKind = combat::op::Shout { entity, shout, held_ms, yaw, pitch }.into();
        let stamped = self.seq.stamp(self.state.tick, None, player as u32, kind);
        self.pending.insert((stamped.tick, stamped.seq), stamped.clone());
        self.relay(out, &stamped, player, 0);
        true
    }

    /// The region's resumable state: the sim's state, each NPC's package, and the Travel runs (SKREG1; the campaign's
    /// sim.bin). Sandbox NPCs re-decide from their package after a restore.
    pub fn snapshot(&self) -> Vec<u8> {
        let mut text = String::new();
        for (id, pkg) in &self.active {
            text.push_str(&format!("A {id} {pkg:08X}\n"));
        }
        for (id, pkg, run, done) in self.ai.travel_runs() {
            let t = run.travel.arrived as u8;
            text.push_str(&format!("T {id} {pkg:08X} {t} {} {} {}\n", run.unequipped as u8, run.prefer_preferred_path as u8, done as u8));
        }
        let st = self.state.encode();
        let mut b = b"SKREG1".to_vec();
        b.extend((st.len() as u32).to_le_bytes());
        b.extend(st);
        b.extend(text.as_bytes());
        b
    }

    /// Resume from `snapshot()`: the same state (entities where they were, mid-walk), packages and Travel runs.
    pub fn restore(&mut self, b: &[u8]) -> Result<(), String> {
        let rest = b.strip_prefix(b"SKREG1").ok_or("not a region snapshot")?;
        let n = u32::from_le_bytes(rest.get(..4).ok_or("short")?.try_into().unwrap()) as usize;
        let st = State::decode(rest.get(4..4 + n).ok_or("short")?).map_err(|e| format!("{e:?}"))?;
        let text = std::str::from_utf8(&rest[4 + n..]).map_err(|e| e.to_string())?;
        self.state = st;
        // players join again (their games say hello): the snapshot's player entities are gone
        self.state.entities.retain(|_, e| e.kind != Kind::Player);
        self.players.clear();
        self.pending.clear();
        self.active.clear();
        let mut travels = Vec::new();
        for l in text.lines() {
            let v: Vec<&str> = l.split_whitespace().collect();
            let (Some(id), Some(pkg)) = (v.get(1).and_then(|x| x.parse::<EntityId>().ok()), v.get(2).and_then(|x| u32::from_str_radix(x, 16).ok())) else { continue };
            match (v[0], v.len()) {
                ("A", _) => {
                    self.active.insert(id, pkg);
                }
                ("T", 7) => travels.push((id, pkg, v[3] == "1", v[4] == "1", v[5] == "1", v[6] == "1")),
                _ => {}
            }
        }
        for (id, pkg, arrived, unequipped, prefer, done) in travels {
            let (loc, tloc, _) = self.travel_location(pkg)?;
            let run = sk_sim::ai::travel::TravelRun { travel: sk_sim::ai::travel::TravelState { arrived }, unequipped, prefer_preferred_path: prefer };
            let req = self.state.entities.get(&id).and_then(|e| self.bases.get(&e.form).and_then(|b| self.world_data.actor_req(*b, Some(e.form)))).unwrap_or_default();
            self.ai.restore_travel(id, pkg, loc, tloc, run, done, req);
        }
        // Sandbox NPCs: their package is re-applied on the next decision (forgotten here, so it's added again)
        let sandboxed: Vec<EntityId> = self.active.keys().copied().filter(|id| !self.ai.has_travel(*id)).collect();
        for id in sandboxed {
            self.active.remove(&id);
        }
        Ok(())
    }

    /// (`travel_retry`, mq-run round 67) The scene's quest's fill for package `pkg`'s reference alias was just read again (`old`: what it
    /// was before). Every NPC a scene holds on `pkg` is put on its Travel again when (a) it is not walking (its Location did not resolve when
    /// it was put on the package: the alias was empty or its reference in another space) and now resolves, the engine's Travel leaf
    /// re-starting while its Location is not valid (docs/re/AI.md 7.4, Func12 0x140435E80 -> vfunc +0x90); or (b) it walks to an actor
    /// that is now more than fAIMoveDistanceToRecalcTravelToActor (100) from where it walks (AI.md 7, the re-path rule). Leg 9
    /// (batch-1127-2321): Delphine's MQ203DelphineRiverwoodSceneHoldPosition 00037BE0 started while Esbern (alias 52) was outside with
    /// the host; she held her pose for good and scene 00037BDF's phase 0 never ended, MQ203 30 to the cap. An arrived Travel is left.
    pub fn retravel(&mut self, pkg: u32, old: Option<(u32, [f32; 3])>) {
        const RECALC_TO_ACTOR: f32 = 100.0; // fAIMoveDistanceToRecalcTravelToActor (no master overrides it)
        let Some(&(r, at)) = self.alias_dest.get(&pkg) else { return };
        let actor_ref = !matches!(self.world_data.ref_base.get(&r), Some(0x3B | 0x34));
        let moved = old.is_some_and(|(o, p)| o != r || (actor_ref && ((p[0] - at[0]).powi(2) + (p[1] - at[1]).powi(2) + (p[2] - at[2]).powi(2)).sqrt() > RECALC_TO_ACTOR));
        let held: Vec<(u32, EntityId)> = self.scene_held.iter().filter(|(_, &p)| p == pkg).filter_map(|(&f, _)| self.driven.get(&f).map(|&id| (f, id))).collect();
        for (form, id) in held {
            if self.hold.contains(&form) || self.active.get(&id) != Some(&pkg) || !self.bases.contains_key(&form) {
                continue;
            }
            let walking = self.ai.has_travel(id);
            if walking && (!moved || self.ai.package_done(id) == Some(true)) {
                continue;
            }
            let Ok((loc, tloc, prefer)) = self.travel_location(pkg) else { continue };
            let req = self.world_data.actor_req(self.bases[&form], Some(form)).unwrap_or_default();
            self.ai.add_travel(id, pkg, loc, tloc, prefer, req);
            println!(
                "sim: {form:08X} on {pkg:08X} (Travel): {} its alias's reference {r:08X} at ({:.0}, {:.0}, {:.0}): the decompiled Travel walks it there (within {:.0})",
                if walking { "re-pathed to" } else { "resolved now:" },
                at[0],
                at[1],
                at[2],
                tloc.radius
            );
        }
    }

    /// A Travel package's Location as Travel sees it, from the package and world exports.
    pub fn travel_location(&self, pkg: u32) -> Result<(sk_sim::ai::sandbox::Location, sk_sim::ai::travel::TravelLocation, Option<bool>), String> {
        self.travel_location_for(pkg, 0)
    }

    /// (r989, SK_TRAVEL_PLACES) Whether the Travel package `pkg` goes to the player (PLDT 0 with reference 00000014, or an alias the player
    /// fills): the goal moves, so its tree runs it (runner.rs re-aims at the nearest party member here: `Ctx::ref_pos`), not a walk to
    /// where he was when the package began.
    fn travels_to_player(&self, pkg: u32) -> bool {
        crate::interiors::travel_places_on()
            && match self.packages.travel_inputs(pkg).map(|t| t.0) {
                Some((0, v, _)) => v == 0x14,
                Some((8, v, _)) => self.pkg_alias_refs.get(&(pkg, v as i32)) == Some(&0x14),
                _ => false,
            }
    }

    /// (r850) `travel_location` for the actor `form` that runs it (0: none named): a place only the actor gives too (`own_location`).
    pub fn travel_location_for(&self, pkg: u32, form: u32) -> Result<(sk_sim::ai::sandbox::Location, sk_sim::ai::travel::TravelLocation, Option<bool>), String> {
        use sk_sim::ai::travel::{travel_location, RefBase};
        let ((kind, value, radius), _ride, prefer) = self.packages.travel_inputs(pkg).ok_or("its Place to Travel isn't in the export")?;
        // (a reference alias, PLDT 8: the reference the scene's quest had in it when the scene put the actor on this package; the
        // engine's PackageLocation resolves the alias to its reference and travels near it, as type 0)
        if kind == 8 {
            if let (None, Some(&r), true) = (self.alias_dest.get(&pkg), self.pkg_alias_refs.get(&(pkg, value as i32)), crate::interiors::story_leaves_on()) {
                return self.resolve_ref_location(r, radius).map(|(l, t)| (l, t, prefer)); // (r850: an alias package in a region: the story's fill)
            }
            let Some(&(r, at)) = self.alias_dest.get(&pkg) else {
                return Err(format!("Place to Travel type 8 (alias {value} of its quest) has no reference here: not a scene's package, the alias is empty, or its reference is in another space"));
            };
            if matches!(self.world_data.ref_base.get(&r), Some(0x3B | 0x34)) {
                let (loc, tloc) = self.resolve_location(0, r, radius)?; // (a marker: its heading and floors, as near a reference)
                return Ok((loc, tloc, prefer));
            }
            // (an actor, MQ203's Esbern: near where the story has it; the default floors)
            let s = &sk_sim::ai::settings::ENGINE;
            let resolved = sk_sim::ai::location::Resolved::Reference { id: r, pos: Vec3::new(at[0], at[1], at[2]), space: self.cell };
            let loc = sk_sim::ai::location::allocate(kind, radius, resolved, s).ok_or("the Location doesn't allocate")?;
            return Ok((loc, travel_location(&loc, RefBase::Other, 0.0, s), prefer));
        }
        let (loc, tloc) = self
            .resolve_location(kind, value, radius)
            .or_else(|e| self.own_location(kind, value, radius, form).ok_or(e))
            // (r989, SK_TRAVEL_PLACES) near his editor location (PLDT 3: where the data places him), as a Sandbox's (`sandbox_at`)
            .or_else(|e| if kind == 3 && form != 0 && crate::interiors::travel_places_on() { self.sandbox_at(pkg, form, (kind, value, radius)).map(|l| (l, travel_location(&l, RefBase::Other, 0.0, &sk_sim::ai::settings::ENGINE))) } else { Err(e) })?;
        Ok((loc, tloc, prefer))
    }

    /// A package Location (PLDT kind, value, radius) in the region, as allocated and as Travel sees it.
    fn resolve_location(&self, kind: i32, value: u32, radius: u32) -> Result<(sk_sim::ai::sandbox::Location, sk_sim::ai::travel::TravelLocation), String> {
        use sk_sim::ai::travel::{travel_location, RefBase};
        if kind != 0 {
            return Err(format!("Place to Travel type {kind} isn't resolved by the server yet (only near a reference)"));
        }
        let (Some(&pos), Some(&base)) = (self.world_data.ref_pos.get(&value), self.world_data.ref_base.get(&value)) else {
            return Err(format!("{value:08X} isn't a reference in the region's export"));
        };
        let s = &sk_sim::ai::settings::ENGINE;
        // (r628b) a reference placed in another space (`place_ref`): its space by the navmesh's name, so the route crosses the doors
        // (its own space by the same name as the brain's: `set_nav_window` names Tamriel 00000D74)
        let space = self.nav_space(self.ref_space.get(&value).copied().unwrap_or(self.cell));
        let loc = sk_sim::ai::location::allocate(kind, radius, sk_sim::ai::location::Resolved::Reference { id: value, pos, space }, s).ok_or("the Location doesn't allocate")?;
        let rb = match base {
            0x3B => RefBase::XMarker,
            0x34 => RefBase::XMarkerHeading,
            _ if !crate::interiors::story_leaves_on() => RefBase::Other,
            // (r850) the floors by the base's class (travel.rs): a furniture, an idle marker, any other reference
            b => match self.world_data.base_kind.get(&b) {
                Some(sk_sim::worlddata::BaseKind::Furniture) => RefBase::Furniture,
                Some(sk_sim::worlddata::BaseKind::IdleMarker) => RefBase::IdleMarker,
                _ => RefBase::Other,
            },
        };
        if rb == RefBase::Other && !crate::interiors::story_leaves_on() {
            return Err(format!("{value:08X}'s base {base:08X} (furniture or idle marker radius floors) isn't classified by the server yet"));
        }
        let angle = self.world_data.ref_angle.get(&value).copied().unwrap_or(0.0);
        Ok((loc, travel_location(&loc, rb, angle, s)))
    }

    /// (r852) Tell the region the store's load doors (once: they do not change), for `cell_location`.
    pub fn set_load_doors(&mut self, store: &sk_sim::nav::store::Store) {
        if self.load_doors.0.is_empty() && !store.doors.is_empty() {
            let mut worlds = store.worlds.clone();
            worlds.entry(0x3C).or_insert(0xD74);
            self.load_doors = std::sync::Arc::new((store.doors.clone(), worlds));
        }
    }

    /// (r852, SK_CELL_LOCATION) A Location that is a cell (PLDT 1, InteriorCell; docs/re/AI.md 7.1) for the actor `form`: that cell,
    /// wherever he is now (`at`; None: where the region has him). He is there when it is this region's; else its goal is where the load door into it comes out, the door the one
    /// the engine's TeleportDoorSearch takes from where he stands (`door_chain_in`: the least sum of straight distances between doors; AI.md
    /// 7.2), a locked one at the engine's extra cost (r854, `set_locked_doors`). Err: no chain of doors leads to it.
    fn cell_location(&self, cell: u32, form: u32, at: Option<Vec3>) -> Result<(sk_sim::ai::sandbox::Location, sk_sim::ai::travel::TravelLocation), String> {
        let s = &sk_sim::ai::settings::ENGINE;
        let here = at.or_else(|| self.driven.get(&form).and_then(|id| self.state.entities.get(id)).map(|e| e.pos)).or_else(|| self.world_data.ref_pos.get(&form).copied());
        let (space, centre) = if cell == self.cell {
            (self.region.space, here.unwrap_or(Vec3::ZERO))
        } else {
            let (doors, worlds) = &*self.load_doors;
            let from = here.ok_or_else(|| format!("{form:08X} has no place here to look for a way to cell {cell:08X} from"))?;
            let chain = sk_sim::nav::route::door_chain_in(doors, worlds.get(&self.cell).copied().unwrap_or(self.cell), [from.x, from.y, from.z], cell, &|d| self.region.locked_doors.contains(&d));
            let door = chain.as_ref().and_then(|c| c.last()).and_then(|d| doors.get(d)).ok_or_else(|| format!("no load doors known lead from {:08X} to its Location, cell {cell:08X}", self.cell))?;
            (cell, Vec3::new(door.dest_pos[0], door.dest_pos[1], door.dest_pos[2]))
        };
        let mut loc = sk_sim::ai::location::allocate(1, 0, sk_sim::ai::location::Resolved::Cell { space }, s).ok_or("the Location doesn't allocate")?;
        loc.centre = centre;
        Ok((loc, sk_sim::ai::travel::travel_location(&loc, sk_sim::ai::travel::RefBase::Other, 0.0, s)))
    }

    /// (r850, SK_STORY_LEAVES) A Location only the actor gives (`form`): near where its package starts (PLDT 2) or itself (12): a point where
    /// it is now; near its linked reference (6, by keyword). None: another type, or no place for it here.
    fn own_location(&self, kind: i32, value: u32, radius: u32, form: u32) -> Option<(sk_sim::ai::sandbox::Location, sk_sim::ai::travel::TravelLocation)> {
        use sk_sim::ai::travel::{travel_location, RefBase};
        if kind == 1 && crate::interiors::cell_location_on() {
            return self.cell_location(value, form, None).ok();
        }
        if form == 0 || !crate::interiors::story_leaves_on() {
            return None;
        }
        match kind {
            6 => self.resolve_ref_location(self.linked_ref(form, value)?, radius).ok(),
            2 | 12 => {
                let s = &sk_sim::ai::settings::ENGINE;
                let pos = self.driven.get(&form).and_then(|id| self.state.entities.get(id)).map(|e| e.pos).or_else(|| self.world_data.ref_pos.get(&form).copied())?;
                let loc = sk_sim::ai::location::allocate(2, radius, sk_sim::ai::location::Resolved::Point { pos, space: self.region.space }, s)?;
                Some((loc, travel_location(&loc, RefBase::Other, 0.0, s)))
            }
            _ => None,
        }
    }

    /// (r716) A Location near reference `r` (PLDT 0, or 8 resolved to the alias's reference) of written radius `radius`, as Travel sees it:
    /// a marker or another reference by `resolve_location`'s rule, and an actor (a placed ACHR, an NPC base, or a body this region
    /// simulates) by the default floors (travel.rs `RefBase::Other`: fAIDistanceRadiusMinLocation), centred where the region has it now
    /// (`place_ref`: the story's place). Err: the region has no place for it.
    fn resolve_ref_location(&self, r: u32, radius: u32) -> Result<(sk_sim::ai::sandbox::Location, sk_sim::ai::travel::TravelLocation), String> {
        use sk_sim::ai::travel::{travel_location, RefBase};
        // (r850) near the player: near a party member here (the runner follows the nearest one: `Ctx::ref_pos`)
        if r == 0x14 && crate::interiors::story_leaves_on() {
            let (space, pos) = self.region.party.iter().find(|p| p.0 == self.region.space).copied().ok_or("no party member in this space")?;
            let s = &sk_sim::ai::settings::ENGINE;
            let loc = sk_sim::ai::location::allocate(0, radius, sk_sim::ai::location::Resolved::Reference { id: r, pos, space }, s).ok_or("the Location doesn't allocate")?;
            return Ok((loc, travel_location(&loc, RefBase::Other, 0.0, s)));
        }
        let actor = self.world_data.types.get(&r) == Some(&0x3E) || self.world_data.ref_base.get(&r).is_some_and(|b| self.world_data.base_kind.get(b) == Some(&sk_sim::worlddata::BaseKind::Npc)) || self.driven.contains_key(&r);
        if !actor {
            return self.resolve_location(0, r, radius);
        }
        let pos = self.driven.get(&r).and_then(|id| self.state.entities.get(id)).map(|e| e.pos).or_else(|| self.world_data.ref_pos.get(&r).copied()).ok_or_else(|| format!("{r:08X} has no place in the region"))?;
        let space = self.nav_space(self.ref_space.get(&r).copied().unwrap_or(self.cell));
        let s = &sk_sim::ai::settings::ENGINE;
        let loc = sk_sim::ai::location::allocate(0, radius, sk_sim::ai::location::Resolved::Reference { id: r, pos, space }, s).ok_or("the Location doesn't allocate")?;
        Ok((loc, travel_location(&loc, RefBase::Other, 0.0, s)))
    }

    /// (mq-run round 369) A Patrol package's route in this region (AI.md 17.4): the start reference and its linked references
    /// (world.txt's R lines, the default keyword), each node placed and classified from the region's data; its patrol idle time where
    /// the export has it (`PI` lines: none does yet). None: not a Patrol package, or a node the region cannot place.
    /// (r850: one a Patrol leaf, by the input its start is; a leaf whose route is not whole here has none)
    fn patrol_specs(&self, pkg: u32, form: u32) -> BTreeMap<u8, aibrain::PatrolSpec> {
        self.patrol_starts_of(pkg, form).into_iter().filter_map(|s| Some((s.input, self.patrol_spec(&s)?))).collect()
    }

    /// (r850) `patrol_starts` with this region's alias fills.
    fn patrol_starts_of(&self, pkg: u32, form: u32) -> Vec<PatrolStart> {
        patrol_starts(&self.packages, &self.world_data, pkg, form, &|a| self.pkg_alias_refs.get(&(pkg, a)).copied())
    }

    fn patrol_spec(&self, s: &PatrolStart) -> Option<aibrain::PatrolSpec> {
        use sk_sim::ai::patrol::{build, NodeKind};
        let PatrolStart { start, radius, repeat: repeatable, nearest, .. } = *s;
        let w = &self.world_data;
        let route = build(start, &|r| w.ref_link.get(&r).copied(), repeatable);
        let nodes = route
            .nodes
            .iter()
            .map(|&id| {
                let base = w.ref_base.get(&id).copied()?;
                let furniture = matches!(self.region.objects.get(&id).map(|o| o.kind), Some(aibrain::ObjKind::Furniture { .. }));
                let kind = match (base, w.base_kind.get(&base)) {
                    (0x3B, _) => NodeKind::XMarker,
                    (0x34, _) => NodeKind::XMarkerHeading,
                    (_, Some(sk_sim::worlddata::BaseKind::IdleMarker)) => NodeKind::IdleMarker,
                    _ if furniture => NodeKind::Furniture,
                    _ => NodeKind::Other,
                };
                let pos = self.region.objects.get(&id).map(|o| o.pos).or_else(|| w.ref_pos.get(&id).copied())?;
                Some(aibrain::PatrolNode { id, pos, kind, idle: w.patrol_idle.get(&id).copied().or(w.patrol_idle_known.then_some(0.0)) })
            })
            .collect::<Option<Vec<_>>>()?;
        Some(aibrain::PatrolSpec { route, nodes, radius, repeatable, nearest })
    }

    /// (r611) A Patrol's route as the export has it, for the story actors' index (`route_index`): its start (`patrol_start`: a reference
    /// input, or the actor's linked reference) and every node along the default-keyword links (`sk_sim::ai::patrol::build`) is a placed
    /// reference of the export (its R line: a cell and a base). Where on the route the actor is, and whether a region can walk it, is
    /// the region's to say when it takes the actor (`patrol_spec`).
    pub fn patrol_route_in_export(&self, pkg: u32, form: u32) -> Result<(), String> {
        let starts = self.patrol_starts_of(pkg, form);
        let mut why = "no start reference".to_string();
        for s in &starts {
            match self.route_in_export(s) {
                Ok(()) => return Ok(()),
                Err(e) => why = e,
            }
        }
        Err(why)
    }

    /// (r850) One Patrol leaf's route, every node a placed reference of the export.
    fn route_in_export(&self, s: &PatrolStart) -> Result<(), String> {
        let w = &self.world_data;
        let route = sk_sim::ai::patrol::build(s.start, &|r| w.ref_link.get(&r).copied(), s.repeat);
        match route.nodes.iter().find(|n| !(w.ref_cell.contains_key(n) && w.ref_base.contains_key(n))) {
            Some(n) => Err(format!("node {n:08X} has no placed record")),
            None => Ok(()),
        }
    }

    /// (round 369) The node a patrolling NPC is at or walking to, and whether it has stopped there (tests, diagnosis).
    pub fn patrol_node(&self, form: u32) -> Option<(u32, bool)> {
        self.ai.patrol_node(form as sk_sim::state::EntityId)
    }

    /// (r945) The path a patrolling NPC is walking, for a diagnosis (tests).
    pub fn patrol_walk(&self, form: u32) -> Option<String> {
        self.ai.patrol_walk(form as sk_sim::state::EntityId, self.state.tick)
    }

    /// (r636) A guarding NPC (its package's Guard leaves run): Some(the actor inside its area it could not judge, if any).
    pub fn guard_undecided(&self, form: u32) -> Option<Option<u32>> {
        self.ai.guard_undecided(form as sk_sim::state::EntityId)
    }

    /// (round 369) A reference's patrol idle time, as a `PI` line of world.txt would give it (tests: no export carries XPRD yet).
    pub fn set_patrol_idle(&mut self, node: u32, seconds: f32) {
        self.world_data.patrol_idle.insert(node, seconds);
    }

    /// The nodes' conditions (TC lines) against the server's facts; what it can't decide is said, not guessed (package_spec's, and
    /// (r640) the hand-over's walk of the tree, `tree_runs`).
    fn node_verdicts(&self, tree: &sk_sim::ai::tree::Tree, pkg: u32, form: u32) -> BTreeMap<usize, Result<bool, String>> {
        let mut node_conditions = BTreeMap::new();
        let hour = self.game_hour();
        // (r792, SK_CROSS_WORLD_NPCS) an NPC whose greeting the forced greets decide: its greeting's nodes never run here, and its other
        // nodes' GetNumericPackageData (612, 0x1402F1D40: the package's own data) reads the package's inputs as the export lists them (the
        // generic ForceGreet's Sandbox node 7 reads 28 "Sandbox While Waiting?"; before, every such node read as unknown)
        let greeting = self.greeting_nodes(tree, form);
        // (r851) every package's, greeting or not: its data is the same for every NPC (Jofthor's, Boti's, the night guards' Travel, LockDoors,
        // UnlockDoors and Guard nodes read it)
        let data = if greeting.is_empty() && !package_data_on() && !sandbox_anywhere_on() { BTreeMap::new() } else { self.package_data(pkg) };
        for i in 0..tree.nodes.len() {
            if greeting.contains(&i) {
                node_conditions.insert(i, Ok(false));
                continue;
            }
            if sandbox_anywhere_on() && !self.procedure_applies(&tree.nodes[i], pkg, form) {
                node_conditions.insert(i, Ok(false)); // (r849)
                continue;
            }
            let (conditions, mut items) = (tree.conditions(i), tree.items(i)); // (r852: a branch's too)
            if conditions.is_empty() {
                continue;
            }
            if sandbox_anywhere_on() {
                // (r849) "run on package data": the input's reference for this actor (its linked reference, itself ...); none: no subject
                for it in items.iter_mut().filter(|it| it.run_on == 6) {
                    it.reference = self.input_ref(pkg, form, it.p3 as u8).unwrap_or(0);
                    it.run_on = 2;
                }
                // IsLinkedTo's "package data" parameter: the same
                for it in items.iter_mut().filter(|it| it.func == 650 && it.op_flags & 0x08 != 0) {
                    it.p1 = self.input_ref(pkg, form, it.p1 as u8).unwrap_or(0);
                    it.op_flags &= !0x08;
                }
            }
            let cells: BTreeMap<u32, u32> = [(form, self.cell_of(form))].into_iter().collect();
            let env = CondWorld { data: &self.world_data, stages: &self.stages, hour, day_of_week: weekday_now(), raining: None, snowing: None, cells: &cells, missing: Default::default(), facts: None };
            let mut rolls = sk_sim::rng::Rolls { seed: 0x5eed_133c6, entity: form, stream: sk_sim::rng::stream::AI, tick: self.state.tick, n: 0 };
            let sol = sk_sim::ai::conditions::Solution { subject: form, package: pkg, ..Default::default() };
            let mut lacked: Vec<String> = Vec::new();
            let listed = if data.is_empty() {
                sk_sim::ai::conditions::list_true(&items, &sol, &env, &mut rolls)
            } else {
                sk_sim::ai::conditions::list_true_with(&items, &mut |it| match (it.func, data.get(&(it.p1 as u8))) {
                    (612, Some(&v)) => {
                        // (r851) a comparison value that is a global is the story's; not known: a named miss, never a made-up one
                        let cmp = if it.op_flags & 0x04 != 0 && it.value_bits != 0 {
                            sk_sim::ai::conditions::CondEnv::note_function(&env, it.func);
                            if it.value_bits == 0x38 { hour } else { sk_sim::ai::conditions::CondEnv::global(&env, it.value_bits).unwrap_or(0.0) } // (38: GameHour)
                        } else {
                            f32::from_bits(it.value_bits)
                        };
                        Ok(sk_sim::ai::conditions::compare(it.op(), v, cmp))
                    }
                    _ => {
                        let r = sk_sim::ai::conditions::list_true(std::slice::from_ref(it), &sol, &env, &mut rolls);
                        // (r849) what the server lacks is an unknown of this item alone: a later false item still decides the list
                        let lacks = env.missing();
                        if sandbox_anywhere_on() && !lacks.is_empty() {
                            env.forget_missing();
                            lacked.extend(lacks);
                            return Err(sk_sim::ai::conditions::Unsupported { func: it.func, run_on: it.run_on, form: 0 });
                        }
                        r
                    }
                })
            };
            let verdict = match listed {
                _ if items.len() != conditions.len() => Err("a condition the export's format doesn't carry".to_string()),
                Ok(b) if env.missing().is_empty() => Ok(b),
                Ok(_) => Err(env.missing().join(", ")),
                Err(_) if !lacked.is_empty() => Err(lacked.join(", ")),
                Err(u) => Err(format!("{u:?}")),
            };
            node_conditions.insert(i, verdict);
        }
        node_conditions
    }

    /// (r851) `mixed_nodes` with this region's verdicts: each condition judged alone, as a node of its own.
    fn mixed_live(&self, tree: &sk_sim::ai::tree::Tree, pkg: u32, form: u32) -> BTreeMap<usize, Vec<sk_sim::ai::conditions::Item>> {
        mixed_nodes(tree, |conditions| {
            let alone = |c: &String| sk_sim::ai::tree::Node::Procedure { name: String::new(), completes_package: false, params: Vec::new(), conditions: vec![c.clone()] };
            let one = sk_sim::ai::tree::Tree { nodes: conditions.iter().map(alone).collect(), branch_conditions: Default::default() };
            let mut v = self.node_verdicts(&one, pkg, form);
            (0..conditions.len()).map(|i| v.remove(&i).unwrap_or_else(|| Err("not judged".into()))).collect()
        })
    }

    /// (r792) `greet_sequence_nodes` of `tree` for an NPC in `greet_decided` (the forced greets decide its greeting); none for any other.
    fn greeting_nodes(&self, tree: &sk_sim::ai::tree::Tree, form: u32) -> std::collections::BTreeSet<usize> {
        if self.greet_decided.contains(&form) || crate::forcegreet::greet_fallback_on() {
            greet_sequence_nodes(tree)
        } else {
            Default::default()
        }
    }

    /// (r792) A package's numeric data as GetNumericPackageData reads it (an input id -> its value: a Bool 1 or 0, an Int, a Float), its
    /// own inputs first, then its template's for an input it does not list (the export carries a package's public inputs only).
    fn package_data(&self, pkg: u32) -> BTreeMap<u8, f32> {
        let mut out = BTreeMap::new();
        let Some(p) = self.packages.by_form.get(&pkg) else { return out };
        let template = self.packages.by_form.get(&p.template).map(|t| t.inputs.clone()).unwrap_or_default();
        for (id, ty, val) in p.inputs.iter().chain(template.iter()) {
            let v = match ty.as_str() {
                "Bool" => Some(if val == "b1" { 1.0 } else { 0.0 }),
                "Int" => val.trim_start_matches('i').parse::<i64>().ok().map(|i| i as f32),
                "Float" => val.trim_start_matches('f').parse::<f32>().ok(),
                _ => None,
            };
            if let Some(v) = v {
                out.entry(*id).or_insert(v);
            }
        }
        out
    }

    /// (r849) The engine's applicability of a tree's procedure (BGSProcedureTreeProcedure vfunc +0x50 -> BGSProcedure +0x30 0x14040A040: every
    /// required parameter (+0xA0: the procedure's parameter table) exists and resolves for the actor; else a Stacked goes on to its next
    /// child). Judged here for the first parameter (required in each of these) when it is the actor's linked reference: the data says
    /// whether it has one. An NPC with no package of its own runs the default package 0003EAB9: with no link its Follow, Travel, Guard
    /// and Patrol nodes do not apply and it lives on the Sandbox at the end.
    fn procedure_applies(&self, node: &sk_sim::ai::tree::Node, pkg: u32, form: u32) -> bool {
        let sk_sim::ai::tree::Node::Procedure { name, params, .. } = node else { return true };
        let Some(&id) = params.first().filter(|_| matches!(name.as_str(), "Follow" | "Travel" | "Patrol" | "Guard" | "Sandbox" | "Escort" | "HoldPosition" | "Activate" | "Sit")) else { return true };
        // (r863, SK_CREATED_APPLIES) a reference the story created is known too: it has no linked reference (`created_unlinked`)
        let known = self.world_data.ref_cell.contains_key(&form) || created_applies_on() && self.world_data.created_unlinked(form);
        let Some(p) = self.packages.by_form.get(&pkg).filter(|_| known) else { return true };
        let t = self.packages.by_form.get(&p.template);
        let Some((_, ty, val)) = p.inputs.iter().chain(t.into_iter().flat_map(|t| t.inputs.iter())).find(|(i, _, _)| *i == id) else { return true };
        let v: Vec<&str> = val.split('=').nth(1).unwrap_or("").split(',').collect();
        let keyword = v.get(1).and_then(|x| u32::from_str_radix(x, 16).ok()).unwrap_or(0);
        match (ty.as_str(), v.first().copied()) {
            ("SingleRef", Some("3")) | ("Location", Some("6")) => self.linked_ref(form, keyword).is_some(),
            _ => true,
        }
    }

    /// (r849) The reference a SingleRef input of `pkg` names for `form` (PTDA: 0 a reference, 3 its linked reference by keyword, 4 the
    /// package's quest's alias, 6 itself; docs/re/AI.md 4.3.2). None: it names none here, or is another kind.
    fn input_ref(&self, pkg: u32, form: u32, id: u8) -> Option<u32> {
        let p = self.packages.by_form.get(&pkg)?;
        let t = self.packages.by_form.get(&p.template);
        let (_, _, val) = p.inputs.iter().chain(t.into_iter().flat_map(|t| t.inputs.iter())).find(|(i, ty, _)| *i == id && ty == "SingleRef")?;
        let v: Vec<&str> = val.trim_start_matches("tgt=").split(',').collect();
        let x = u32::from_str_radix(v.get(1)?, 16).ok()?;
        match v.first()?.parse::<i32>().ok()? {
            0 => Some(x),
            3 => self.linked_ref(form, x),
            4 => self.pkg_alias_refs.get(&(pkg, x as i32)).copied(),
            6 => Some(form),
            _ => None,
        }
        .filter(|&r| r != 0)
    }

    /// (r849, SK_SANDBOX_ANYWHERE) A Sandbox's Location for `form` (docs/re/AI.md 1.8, 0x1404429F0's classes): near a reference (0), the cell
    /// (1), the actor's package start (2: where it is now), its editor location (3: its placed spot), its linked reference by keyword (6),
    /// an alias's reference (8), itself (12). Err: what the server cannot place.
    pub fn sandbox_at(&self, pkg: u32, form: u32, (kind, value, radius): (i32, u32, u32)) -> Result<sk_sim::ai::sandbox::Location, String> {
        use sk_sim::ai::location::{allocate, Resolved};
        let here = self.driven.get(&form).and_then(|id| self.state.entities.get(id));
        let space = self.region.space;
        // the index region places nothing (`route_index`): there a reference the export has is enough, the place is the running region's
        let at = |r: u32| {
            self.driven.get(&r).and_then(|id| self.state.entities.get(id)).map(|e| e.pos).or_else(|| self.region.objects.get(&r).map(|o| o.pos)).or_else(|| self.world_data.ref_pos.get(&r).copied()).or_else(|| (self.route_index && self.world_data.ref_cell.contains_key(&r)).then_some(Vec3::ZERO))
        };
        let near = |r: Option<u32>, what: &str| {
            let r = r.filter(|&r| r != 0).ok_or_else(|| format!("its Sandbox Location's {what} does not resolve for {form:08X}"))?;
            if self.ref_space.get(&r).is_some_and(|&s| s != self.cell) {
                return Err(format!("its Sandbox Location's reference {r:08X} is in another space"));
            }
            at(r).map(|pos| Resolved::Reference { id: r, pos, space }).ok_or_else(|| format!("its Sandbox Location's reference {r:08X} has no place in this region"))
        };
        let (kind, res) = match kind {
            0 => (0, near(Some(value), "reference")?),
            // (r852, SK_CELL_LOCATION) a cell that is not this region's is that cell, not the space he is in: outside it, the Sandbox's
            // update takes him back to its centre (AI.md 1, 0x14042C0E0), where its load door comes out (`cell_location`)
            1 if value != 0 && value != self.cell && crate::interiors::cell_location_on() => return self.cell_location(value, form, None).map(|l| l.0),
            1 => (1, Resolved::Cell { space }),
            2 | 12 => (2, Resolved::Point { pos: here.map_or(Vec3::ZERO, |e| e.pos), space }),
            3 => (3, Resolved::Point { pos: self.editor_pos(form).or(here.map(|e| e.ai.home)).unwrap_or(Vec3::ZERO), space }),
            6 => (6, near(self.linked_ref(form, value), "linked reference")?),
            8 => (8, near(self.pkg_alias_refs.get(&(pkg, value as i32)).copied(), "alias")?),
            k => return Err(format!("its Sandbox Location is type {k}, which the server does not resolve")),
        };
        allocate(kind, radius, res, &sk_sim::ai::settings::ENGINE).ok_or_else(|| "its Sandbox Location does not allocate".into())
    }

    /// (r849) This space's package references (WorldData `places`) the region has no position of: their places.
    pub fn add_places(&mut self, places: &BTreeMap<u32, Vec<(u32, Vec3, f32)>>) {
        for &(f, pos, rz) in places.get(&self.cell).into_iter().flatten() {
            self.world_data.ref_pos.entry(f).or_insert(pos);
            self.world_data.ref_angle.entry(f).or_insert(rz);
        }
    }

    /// (r849) The Sandbox Location `pkg` runs at for `form`, and why it is not the package's own when that does not resolve here (an alias
    /// not filled: Galmar 0001B133 in Helgen's keep; a reference in another space). Then he sandboxes round where he is, the server's: a
    /// place the server lacks is named (`doing`), never a reason to leave him to a player's game.
    fn sandbox_or_here(&self, pkg: u32, form: u32, loc: (i32, u32, u32)) -> (sk_sim::ai::sandbox::Location, Option<String>) {
        match self.sandbox_at(pkg, form, loc) {
            Ok(l) => (l, None),
            Err(why) => (self.sandbox_at(pkg, form, (12, 0, loc.2)).expect("where he is always allocates"), Some(why)),
        }
    }

    /// (r849) The way to a Sandbox's Location in another space (Alvor in his house, his forge outdoors): the place as Travel sees it, by
    /// the shared resolvers (a placed reference's space, `ref_space`; a cell's load door, r852's `cell_location`). The engine's Sandbox
    /// walks its actor to the Location first; here he travels, and the region behind the door runs the Sandbox.
    fn sandbox_elsewhere(&self, pkg: u32, form: u32, (kind, value, radius): (i32, u32, u32)) -> Option<(sk_sim::ai::sandbox::Location, sk_sim::ai::travel::TravelLocation)> {
        let r = match kind {
            0 => value,
            1 if self.nav_space(value) != self.nav_space(self.cell) && self.world_data.cell_interior.get(&value) == Some(&true) => return self.cell_location(value, form, None).ok(),
            6 => self.linked_ref(form, value)?,
            8 => *self.pkg_alias_refs.get(&(pkg, value as i32))?,
            _ => return None,
        };
        self.ref_space.get(&r).filter(|&&s| self.nav_space(s) != self.nav_space(self.cell))?; // (an exterior cell is its worldspace's)
        self.resolve_ref_location(r, radius).ok()
    }

    /// (r849) Why `form`'s running Sandbox is not at its package's own place (`sandbox_or_here`).
    fn not_at_its_place(&self, form: u32) -> Option<String> {
        let pkg = *self.active.get(self.driven.get(&form)?)?;
        if self.packages.template_name(pkg).starts_with("Sandbox") {
            let at = self.packages.sandbox_inputs(pkg)?.location;
            if sandbox_door_on() && self.sandbox_elsewhere(pkg, form, at).is_some() {
                return None; // (on his way there through its door)
            }
            return self.sandbox_or_here(pkg, form, at).1;
        }
        // (r989) a tree that runs no Sandbox now has no Sandbox place to be at: the fort soldiers 0005290F and 00052912 patrol
        // (CWFortSoldierMasterPackage's Sandbox needs a linked reference they do not have), and were said to be out of its place
        if self.ai.tree_sandboxes_now(*self.driven.get(&form)?) == Some(false) {
            return None;
        }
        let t = self.packages.tree(pkg)?;
        t.nodes.iter().find_map(|n| match n {
            sk_sim::ai::tree::Node::Procedure { name, params, .. } if name == "Sandbox" => {
                let at = self.location_input(pkg, *params.first()?)?;
                if sandbox_node_door_on() && self.sandbox_elsewhere(pkg, form, at).is_some() {
                    return None; // (r983: on his way there through its door)
                }
                self.sandbox_or_here(pkg, form, at).1
            }
            _ => None,
        })
    }

    /// (r849) The actor's editor location in this region's space: where the data places it, when that is here (an actor its schedule or the
    /// story brought from another space has none here: where the region took it stands for it).
    fn editor_pos(&self, form: u32) -> Option<Vec3> {
        let pos = self.world_data.ref_pos.get(&form).copied()?;
        let cell = self.world_data.ref_cell.get(&form).copied()?;
        let interior = |c: u32| self.world_data.cell_interior.get(&c).copied().unwrap_or(false);
        let here = if interior(self.cell) { cell == self.cell } else { !interior(cell) && self.driven.get(&form).and_then(|id| self.state.entities.get(id)).is_none_or(|e| e.ai.home.sub(pos).len_xy() < 3.0 * 4096.0) };
        here.then_some(pos)
    }

    /// (r849) The tree's Sandbox nodes for `form`: each node's parameters, by its PKC2 order (0 Location, 1 eat, 2 sleep, 3 conversation,
    /// 4 idle markers, 5 furniture, 6 wander, 7 preferred path only, 8 energy, 9 special furniture, 10 minimum wander distance: AI.md 1.2).
    fn tree_sandboxes(&self, tree: &sk_sim::ai::tree::Tree, pkg: u32, form: u32) -> BTreeMap<usize, Result<(sk_sim::ai::sandbox::Params, sk_sim::ai::sandbox::Location), String>> {
        use sk_sim::ai::sandbox::{allow, Params};
        let mut out = BTreeMap::new();
        if !sandbox_anywhere_on() {
            return out;
        }
        let data = self.package_data(pkg);
        for (i, n) in tree.nodes.iter().enumerate() {
            let sk_sim::ai::tree::Node::Procedure { name, params, .. } = n else { continue };
            if name != "Sandbox" {
                continue;
            }
            let p = |k: usize| params.get(k).copied().filter(|&x| x != 0xFF).and_then(|x| data.get(&x).copied());
            let bits = [(1, allow::EAT), (2, allow::SLEEP), (4, allow::IDLE_MARKERS), (5, allow::SIT), (6, allow::WANDER), (9, allow::SPECIAL_FURNITURE)];
            let allowed = bits.iter().filter(|(k, _)| p(*k) == Some(1.0)).fold(0, |a, (_, b)| a | b);
            let loc = params.first().and_then(|&id| self.location_input(pkg, id)).ok_or_else(|| "its Sandbox Location isn't in the export".to_string()).map(|l| self.sandbox_or_here(pkg, form, l).0);
            out.insert(i, loc.map(|l| (Params { allow: allowed, preferred_path_only: p(7) == Some(1.0), energy: p(8).unwrap_or(50.0), wander_min_dist: p(10) }, l)));
        }
        out
    }

    /// (r983) The tree's Sandbox nodes whose Location is in another space, with the way there (`sandbox_elsewhere`).
    fn tree_sandbox_ways(&self, tree: &sk_sim::ai::tree::Tree, pkg: u32, form: u32) -> BTreeMap<usize, (sk_sim::ai::sandbox::Location, sk_sim::ai::travel::TravelLocation)> {
        if !sandbox_node_door_on() {
            return BTreeMap::new();
        }
        let way = |n: &sk_sim::ai::tree::Node| match n {
            sk_sim::ai::tree::Node::Procedure { name, params, .. } if name == "Sandbox" => self.sandbox_elsewhere(pkg, form, self.location_input(pkg, *params.first()?)?),
            _ => None,
        };
        tree.nodes.iter().enumerate().filter_map(|(i, n)| Some((i, way(n)?))).collect()
    }

    /// (r849) Location input `id` of `pkg` (its own, else its template's): (PLDT type, value, radius).
    fn location_input(&self, pkg: u32, id: u8) -> Option<(i32, u32, u32)> {
        let p = self.packages.by_form.get(&pkg)?;
        let t = self.packages.by_form.get(&p.template);
        let (_, _, val) = p.inputs.iter().chain(t.into_iter().flat_map(|t| t.inputs.iter())).find(|(i, ty, _)| *i == id && ty == "Location")?;
        let v: Vec<&str> = val.trim_start_matches("loc=").split(',').collect();
        Some((v.first()?.parse().ok()?, u32::from_str_radix(v.get(1)?, 16).ok()?, v.get(2)?.parse().ok()?))
    }

    /// (r662, SK_ADOPT_RUNS) Does this region run `pkg` for `form`, as `put_on` would put it on: a Travel template its Place to Travel
    /// (`travel_location`), a Sandbox template its inputs and Location in the region (`aibrain::sandbox_location`), any other its
    /// procedure tree (`package_spec`) and, with SK_HANDOVER_TREE, every leaf it may reach (`tree_runs`, r640). Err: what `put_on` would
    /// print before "it holds its placed pose", with the package.
    pub fn runs_package(&self, pkg: u32, form: u32) -> Result<(), String> {
        let template = self.packages.template_name(pkg);
        let r = if template == "Travel" {
            self.travel_location_for(pkg, form).map(|_| ())
        } else if template.starts_with("Sandbox") {
            match self.packages.sandbox_inputs(pkg) {
                Some(_) if sandbox_anywhere_on() => Ok(()),
                Some(si) => aibrain::sandbox_location(&si, &self.region).map(|_| ()),
                None => Err("its inputs aren't in the export".into()),
            }
        } else {
            self.package_spec(pkg, form).map(|_| ()).and_then(|_| if crate::interiors::handover_tree_on() { self.tree_runs(pkg, form).map(|_| ()) } else { Ok(()) })
        };
        r.map_err(|why| format!("it would hold its placed pose on {pkg:08X} ({template}): {why}"))
    }

    /// A package run as its template's procedure tree (brain runner.rs): the tree, its Location and TargetSelector
    /// inputs resolved, its nodes' conditions decided from the server's data.
    fn package_spec(&self, pkg: u32, form: u32) -> Result<aibrain::PackageSpec, String> {
        let tree = self.packages.tree(pkg).ok_or("its template's procedure tree isn't in the export (T lines)")?;
        let p = &self.packages.by_form[&pkg];
        let mut locations = BTreeMap::new();
        let mut selectors = BTreeMap::new();
        let (mut floats, mut bools) = (BTreeMap::new(), BTreeMap::new());
        for (id, ty, val) in &p.inputs {
            // (mq-run round 278) "I <pkg> <id> Float f<value>" / "Bool b<0|1>": Wait's inputs
            match ty.as_str() {
                "Float" => {
                    if let Ok(f) = val.trim_start_matches('f').parse::<f32>() {
                        floats.insert(*id, f);
                    }
                }
                "Bool" => {
                    bools.insert(*id, val == "b1");
                }
                "Int" => {
                    if let Ok(i) = val.trim_start_matches('i').parse::<i32>() {
                        floats.insert(*id, i as f32); // (r850: Activate's "Number to Activate")
                    }
                }
                _ => {}
            }
            let v: Vec<&str> = val.splitn(2, '=').nth(1).unwrap_or("").split(',').collect();
            match ty.as_str() {
                "Location" if v.len() == 3 => {
                    if let (Ok(k), Ok(x), Ok(r)) = (v[0].parse(), u32::from_str_radix(v[1], 16), v[2].parse()) {
                        if let Ok(l) = self.resolve_location(k, x, r).or_else(|e| self.own_location(k, x, r, form).ok_or(e)) {
                            locations.insert(*id, l);
                        } else if sandbox_anywhere_on() && matches!(k, 1 | 2 | 3 | 6 | 12) {
                            // (r849) a Location by the actor (its editor location, its linked reference ...), as Travel and Find see it
                            if let Ok(l) = self.sandbox_at(pkg, form, (k, x, r)) {
                                locations.insert(*id, (l, sk_sim::ai::travel::travel_location(&l, sk_sim::ai::travel::RefBase::Other, 0.0, &sk_sim::ai::settings::ENGINE)));
                            }
                        }
                    }
                }
                "TargetSelector" if v.len() >= 2 => {
                    if let (Ok(k), Ok(x)) = (v[0].parse(), u32::from_str_radix(v[1], 16)) {
                        selectors.insert(*id, (k, x));
                    }
                }
                _ => {}
            }
        }
        // (r716) SingleRef inputs (target types 0 a specific reference, 4 the package's quest's alias) and Location inputs near a reference
        // (PLDT 0) or an alias (PLDT 8), the reference followed where it is now
        let (mut refs, mut location_refs) = (BTreeMap::new(), BTreeMap::new());
        {
            for (id, ty, val) in &p.inputs {
                let v: Vec<&str> = val.splitn(2, '=').nth(1).unwrap_or("").split(',').collect();
                let (Some(Ok(k)), Some(Ok(x))) = (v.first().map(|k| k.parse::<i32>()), v.get(1).map(|x| u32::from_str_radix(x, 16))) else { continue };
                match ty.as_str() {
                    "SingleRef" => {
                        let r = match k {
                            0 => Some(x),
                            4 => self.pkg_alias_refs.get(&(pkg, x as i32)).copied(),
                            // (r722; SK_PACKAGE_OWN_TREE productionized by r760) the actor's linked reference by the keyword `x` (0: the default link): the engine's
                            // PackageTarget resolve, 0x140453040 type 3 (docs/re/AI.md 4.3.2); Arvel's web 00046E90, a draugr's alcove
                            3 => self.linked_ref(form, x),
                            _ => None,
                        };
                        if let Some(r) = r.filter(|&r| r != 0) {
                            refs.insert(*id, r);
                            // (r850) a tree's Travel to a SingleRef input (CarryAndDropItem 00079ABF: to the pile, to the drop): the Location at it
                            if crate::interiors::story_leaves_on() {
                                if let Ok(l) = self.resolve_ref_location(r, 0) {
                                    locations.entry(*id).or_insert(l);
                                }
                            }
                        }
                    }
                    "Location" if k == 0 || k == 8 => {
                        let r = if k == 0 { Some(x) } else { self.pkg_alias_refs.get(&(pkg, x as i32)).copied() };
                        let radius = v.get(2).and_then(|r| r.parse::<u32>().ok()).unwrap_or(0);
                        if let Some(r) = r.filter(|&r| r != 0) {
                            location_refs.insert(*id, (r, radius as f32));
                            if let (false, Ok(l)) = (locations.contains_key(id), self.resolve_ref_location(r, radius)) {
                                locations.insert(*id, l);
                            }
                        }
                    }
                    _ => {}
                }
            }
        }
        let sandboxes = self.tree_sandboxes(&tree, pkg, form).into_iter().filter_map(|(n, s)| Some((n, s.ok()?))).collect(); // (r849)
        let sandbox_ways = self.tree_sandbox_ways(&tree, pkg, form); // (r983)
        let mut live = live_nodes(&tree);
        live.extend(self.mixed_live(&tree, pkg, form)); // (r851)
        let greeting = self.greeting_nodes(&tree, form); // (r792: the forced greets', never judged live here)
        live.retain(|n, _| !greeting.contains(n));
        let node_conditions = self.node_verdicts(&tree, pkg, form);
        let base = self.bases.get(&form).copied().unwrap_or(0);
        let req = self.world_data.actor_req(base, Some(form)).unwrap_or_default();
        let wait = crate::interiors::wait_leaf_on();
        let patrol = if crate::interiors::patrol_leaf_on() { self.patrol_specs(pkg, form) } else { BTreeMap::new() };
        let guard = crate::interiors::guard_leaf_on();
        let interior = self.world_data.cell_interior.get(&self.cell).copied().unwrap_or(false);
        let escort = crate::interiors::escort_leaf_on(); // (r757)
        let story_leaves = crate::interiors::story_leaves_on(); // (r850)
        // (r898, SK_UNLOCK_AT_START) PKDT 0x40: the package-start unlock (0x1405E38D0)
        let unlock_at_start = crate::interiors::unlock_at_start_on() && self.packages.by_form.get(&pkg).is_some_and(|p| p.flags & 0x40 != 0);
        Ok(aibrain::PackageSpec { package: pkg, tree, locations, selectors, floats, bools, wait, eat: crate::interiors::eat_leaf_on(), patrol, guard, refs, location_refs, live, interior, escort, story_leaves, lock: crate::interiors::lock_leaf_on(), hold: crate::interiors::hold_leaf_on(), use_weapon: crate::interiors::use_weapon_leaf_on(), door_owners: door_owners(base), unlock_at_start, node_conditions, form, owners: seat_owners(base), req, sandboxes, sandbox_ways })
    }

    /// (r722) `form`'s linked reference by `keyword` (0: the default one), as world.txt's R line has it (`<keyword>:<ref>`: `ref_link`,
    /// `ref_link_kw`); the engine's GetLinkedRef (0x1402B9880 -> the ExtraLinkedRef pairs, 0x140127780). None: no such link.
    pub fn linked_ref(&self, form: u32, keyword: u32) -> Option<u32> {
        if keyword == 0 { self.world_data.ref_link.get(&form) } else { self.world_data.ref_link_kw.get(&(form, keyword)) }.copied().filter(|&r| r != 0)
    }

    /// (r722, SK_PACKAGE_OWN_TREE) Why this region could not seat `form` where `pkg`'s tree sits or lays it, if it could not: every Sit /
    /// Sleep leaf whose target (its first parameter) is a SingleRef input must name, as the engine resolves it for this actor (0 a
    /// reference, 3 its linked reference by keyword, 4 its quest's alias's fill: `package_spec`'s refs), a furniture of this region with an
    /// enabled marker (FURN MNAM bits 0-23: brain `from_world`; the engine's free-marker search 0x1402BB3C0 tries only those, 0x14022B1E0).
    /// Else the runner's leaf fails at once (runner.rs: "has no usable furniture") and the NPC stands on every screen where the engine
    /// has it seated or lying: the region must not take it. A leaf whose target is another kind (a Find's ObjectList) is not judged here.
    /// Only a template-less package's own tree is judged: those actors were all their games' before r722 (the "procedure 00000000"
    /// class), so taking one the region cannot seat would turn the engine's pose into a standing NPC; a template instance's Sit (SitTarget
    /// 000A9277 ...) keeps the hand-over it had (a class of its own, named in out/reports/r722/NOTES.md). None: every such leaf can be
    /// entered (or the package has none, or has a template).
    /// `at`: where the actor stands now ((r868) one already at a marker is seated with no walk: `furniture::in_place`).
    pub fn seat_refusal(&self, pkg: u32, form: u32, at: Option<[f32; 3]>) -> Option<String> {
        use sk_sim::ai::tree::Node;
        let p = self.packages.by_form.get(&pkg).filter(|p| p.template == 0)?;
        let tree = self.packages.tree(pkg)?;
        for n in &tree.nodes {
            let Node::Procedure { name, params, .. } = n else { continue };
            if name != "Sit" && name != "Sleep" {
                continue;
            }
            let Some(&id) = params.first() else { continue };
            let Some((_, _, val)) = p.inputs.iter().find(|(i, ty, _)| *i == id && ty == "SingleRef") else { continue };
            let v: Vec<&str> = val.trim_start_matches("tgt=").split(',').collect();
            let (Some(Ok(k)), Some(Ok(x))) = (v.first().map(|k| k.parse::<i32>()), v.get(1).map(|x| u32::from_str_radix(x, 16))) else { continue };
            let target = match k {
                0 => Some(x).filter(|&r| r != 0),
                3 => self.linked_ref(form, x),
                4 => self.pkg_alias_refs.get(&(pkg, x as i32)).copied().filter(|&r| r != 0),
                _ => continue, // (an object id, an object type ...: not one reference)
            };
            let Some(r) = target else {
                return Some(format!("its {name}'s target (package {pkg:08X} input {id:02X}, PackageTarget type {k} value {x:X}) does not resolve for {form:08X} on the server"));
            };
            match self.region.objects.get(&r).map(|o| o.kind) {
                Some(aibrain::ObjKind::Furniture { markers, .. }) if markers > 0 => {}
                Some(aibrain::ObjKind::Furniture { .. }) => {
                    return Some(format!("its {name}'s target {r:08X} (package {pkg:08X}) is a furniture with no enabled marker the server knows (its base's FURN MNAM: the catalogue's world.txt has no FM lines; SK_FURN_MNAM=1 reads them from furn_mnam.txt beside the activate-parents file)"))
                }
                _ => return Some(format!("its {name}'s target {r:08X} (package {pkg:08X}) is not a furniture this region has")),
            }
            // (r727) and one the runner's walk into it is ever done with (`seat_walk`): else the actor, taken, stands under or beside the
            // furniture on every screen where the engine has it seated or lying (leg 00's two cave spiders under their ceiling ambushes in
            // r722's both-switch replay: "Travel (0009448B) stalled")
            let Some((_, walks)) = self.seat_walk(r) else {
                return Some(format!("its {name}'s target {r:08X} (package {pkg:08X}): no navmesh, so the runner cannot walk the actor into it"));
            };
            // (r868, SK_SEAT_IN_PLACE) an actor already at one of its markers goes into it with no walk (slot 11): no walk to judge
            let placed = at.is_some_and(|a| sk_sim::nav::furniture::seat_in_place_on() && walks.iter().any(|w| sk_sim::nav::furniture::in_place(a, [w.0.x, w.0.y, w.0.z], sk_sim::ai::settings::ENGINE.ai_marker_destination_radius)));
            if !placed && !walks.iter().any(|w| w.1.is_ok()) {
                use sk_sim::nav::furniture::WalkEnd;
                let why = match walks.first().map(|w| (w.0, w.1)) {
                    Some((m, Err(WalkEnd::OffTheMesh(dz)))) => format!("its marker ({:.0}, {:.0}, {:.0}) is {dz:.0} in height off the navmesh under it, where the walk ends, and the follower is done only within {:.0} (FUN_141153240)", m.x, m.y, m.z, sk_sim::nav::mover::ARRIVE_DZ),
                    Some((m, _)) => format!("no walkable entry point within {:.0} of its marker ({:.0}, {:.0}, {:.0}), so the path fails", sk_sim::nav::furniture::ENTRY_SEARCH, m.x, m.y, m.z),
                    None => "no marker to walk to".into(),
                };
                return Some(format!("its {name}'s target {r:08X} (package {pkg:08X}): the runner's walk into it never arrives: {why}; the engine seats such an actor with no walk when its cell loads (docs/re/AI.md 4.3.2; SK_LOAD_POSE), which this one is past (or the switch is off)"));
            }
        }
        None
    }

    /// (r983, `load_pose_on`) The furniture `form` is in from its cell's load, on a template-less package whose Sit / Sleep no walk ends in
    /// (`seat_refusal` said so of `e`'s place): the package's one target, with a marker free for it, and the actor still where the data
    /// places it. One the story or a fight moved is loaded already: the engine poses no such actor, and neither does this (None).
    fn load_pose(&self, pkg: u32, form: u32, e: &Entity) -> Option<u32> {
        if !load_pose_on() || self.hold.contains(&form) || self.packages.by_form.get(&pkg)?.template != 0 {
            return None;
        }
        let home = self.world_data.ref_pos.get(&form)?;
        // (its plan place exactly; its height is the ground's under it, where the region stood it)
        if e.pos.sub(*home).len_xy() > 1.0 || (e.pos.z - home.z).abs() >= sk_sim::nav::mover::ARRIVE_DZ {
            return None;
        }
        let (seat, _) = crate::seatdata::package_seat(&self.packages, pkg, &|kw| self.linked_ref(form, kw))?;
        let (_, p) = self.seat_spot(seat, form).ok()?;
        self.seat_refusal(pkg, form, Some([p.x, p.y, p.z])).is_none().then_some(seat)
    }

    /// (r983) The navmesh floor under marker `m` of furniture `seat` when that hangs over it (nav::furniture `walk_end` OffTheMesh); else None.
    fn floor_under_seat(&self, seat: u32, m: u8) -> Option<Vec3> {
        match self.seat_walk(seat)?.1.get(m as usize)? {
            (p, Err(sk_sim::nav::furniture::WalkEnd::OffTheMesh(dz))) => Some(Vec3::new(p.x, p.y, p.z - dz)),
            _ => None,
        }
    }

    /// (r983, `load_pose_on`) One that got out of furniture hanging over the navmesh stands on the floor under it. In the engine its exit
    /// clip's root motion lets it down there. STAND-IN: the clip is not on the server (catalog/anim_root.txt has no creature exits), so it
    /// is there at once, straight under the marker; left to the sim's gravity it stopped on the cave's ceiling collision (Helgen's 00091657
    /// 111 under its web, 1,070 above the floor), where nobody reaches it.
    fn land_the_woken(&mut self, out: &mut Vec<Out>) {
        let down: Vec<(EntityId, Vec3, f32)> = self
            .hung
            .iter()
            .filter_map(|(&id, &(seat, floor))| self.state.entities.get(&id).filter(|e| !(e.has(flag::SEATED) && e.ai.target == seat)).map(|e| (id, floor, e.yaw)))
            .collect();
        for (id, floor, yaw) in down {
            self.hung.remove(&id);
            println!("sim: {:08X} is out of its hanging furniture: down on the floor under it, ({:.0}, {:.0}, {:.0}) (SK_LOAD_POSE)", self.state.entities[&id].form, floor.x, floor.y, floor.z);
            let i = self.stamp_server(InputKind::Place { entity: id, pos: floor, yaw });
            self.relay(out, &i, 0, 0);
        }
    }

    /// (r983) A fight is about to take `form` out of its hanging furniture: it stands on the floor under it, as one that woke.
    pub fn land_for_a_fight(&mut self, form: u32) {
        let Some((_, floor)) = self.driven.get(&form).copied().and_then(|id| self.hung.remove(&id)) else { return };
        if let Some(e) = self.driven.get(&form).and_then(|id| self.state.entities.get_mut(id)) {
            e.pos = floor;
            e.set(flag::SEATED, false);
        }
    }

    /// (r727, SK_PACKAGE_OWN_TREE: `seat_refusal`) The runner's walk into furniture `r`, judged before an actor is taken for it: where `r` is,
    /// and for each marker the walk may take (runner.rs `furniture_walk`: the first free of the furniture's enabled markers, at its model's
    /// place, else the furniture's own; with no enabled marker, the furniture's own) where that marker is and where the walk is done, or
    /// why it never is (sk-sim nav::furniture `walk_end`: the path goes to the marker's walkable entry point, and the follower is done only
    /// within 50 of it in plan and under 180 in height, FUN_141153240, the engine's arrival into furniture: AI.md 15.1). None: no navmesh
    /// (or no such reference). The FrostSpiderAmbush01 a frostbite spider sleeps in hangs on a cave's ceiling about 1,170 above the floor
    /// with its model's one marker at the furniture's own place: the walk ends on the floor beneath it and is never done.
    pub fn seat_walk(&self, r: u32) -> Option<(Vec3, Vec<(Vec3, Result<[f32; 3], sk_sim::nav::furniture::WalkEnd>)>)> {
        let nav = self.nav.as_ref()?;
        let o = self.region.objects.get(&r)?;
        let n = match o.kind {
            aibrain::ObjKind::Furniture { markers, .. } => markers.min(255) as usize,
            _ => 1,
        };
        let model = self.region.markers.get(&r);
        let ms: Vec<Vec3> = if n == 0 { vec![o.pos] } else { (0..n).map(|m| model.and_then(|v| v.get(m)).map_or(o.pos, |p| p.0)).collect() };
        Some((o.pos, ms.into_iter().map(|m| (m, sk_sim::nav::furniture::walk_end(nav, self.region.space, [m.x, m.y, m.z]))).collect()))
    }

    /// The navmesh cache (tools/re/navmesh_export.py's .sknav) Travel paths over.
    pub fn with_nav(mut self, path: Option<&std::path::Path>) -> Region {
        match path.map(sk_sim::nav::sknav::load) {
            Some(Ok(n)) => self.nav = Some(n),
            Some(Err(e)) => println!("sim: the navmesh didn't load ({e}): Travel can't ask for paths"),
            None => println!("sim: no navmesh cache (riverwood.sknav): Travel can't ask for paths"),
        }
        self
    }

    /// detection.txt (tools/re/detection_export.py): the driven NPCs' auto-calc data, the inn's lighting and imagespace.
    pub fn with_detection(mut self, text: Option<&str>) -> Region {
        if let Some(t) = text {
            self.detect_data = DetectData::parse(t, &self.bases.values().copied().collect::<Vec<_>>());
        }
        self
    }

    /// A game's `pstate <sneaking 0|1> <running 0|1> <Sneak skill> <equipped weight> <level> <race> <female 0|1>`: its player's state, stamped into
    /// the sim when it changes (NPCs' detection reads it).
    pub fn player_state(&mut self, player: u16, payload: &str, out: &mut Vec<Out>) {
        // (r894) the skills are kept for a player the sim has no entity for too (the server's pickpocket reads them: pickpocket.rs)
        if !self.players.contains_key(&player) {
            if let Some(sk) = payload.split_whitespace().find_map(|x| x.strip_prefix("s=")) {
                let vals: Vec<f32> = sk.split(',').filter_map(|x| x.parse().ok()).filter(|x: &f32| x.is_finite()).collect();
                if let Ok(arr) = <[f32; 18]>::try_from(vals) {
                    self.skills.insert(player, arr);
                }
            }
            return;
        }
        let Some(&entity) = self.players.get(&player) else { return };
        let v: Vec<&str> = payload.split_whitespace().collect();
        if v.len() < 7 {
            return;
        }
        let Ok(level) = v[4].parse::<u16>() else { return };
        let Ok(race) = u32::from_str_radix(v[5], 16) else { return };
        let female = v[6] == "1";
        self.body_of.insert(player, (race, female));
        // the 18 skills (actor values 6..23 in order), when the game sends them: `s=<f>,<f>,..`
        if let Some(sk) = v.iter().find_map(|x| x.strip_prefix("s=")) {
            let vals: Vec<f32> = sk.split(',').filter_map(|x| x.parse().ok()).filter(|x: &f32| x.is_finite()).collect();
            if let Ok(arr) = <[f32; 18]>::try_from(vals) {
                if self.skills.get(&player) != Some(&arr) {
                    self.skills.insert(player, arr);
                    self.restat(player, out);
                }
            }
        }
        // the player's state only its game knows, which condition functions read (the dialogue's env): optional
        // `ar=<0|1>` arrested, `ws=<weapon state>`, `ek=<keyword,..|->` its active magic effects' keywords, `wk=<keyword,..|->`
        // its worn items' keywords, `di=<0|1>` diseased, `sk=<left>/<right>/<voice>/<instant>` each `<keyword,..|->` the keywords of
        // its selected spell there (MagicItem::HasKeyword's: the spell's and its effects' base effects'; SpellHasKeyword); `gd=<gold>`
        // (GetGoldAmount), `cg=<faction>:<total>:<violent>:<non-violent>,..|-` its bounties, `me=<effect,..|->` its active effects' base
        // effects (HasMagicEffect), `hw=<0|1><0|1>` a weapon in a hand / a spell selected (IsWeaponOut), `dj=<days>` days in jail,
        // `lc=<location>` its current location (0 none), `mk=<marker>:<flags>,..|-` the map markers its map shows (MapMarkerData flags:
        // 1 visible, 2 can travel to; sent when it changed and every 20 s, kept until the next), `wx=<current>:<flags>:<last>:<flags>:<share>`
        // its sky (the weathers' DATA flags; the current weather's share of the transition)
        {
            let f = self.facts.entry(player).or_default();
            f.body = Some((race, female));
            // (mq-run round 217) the asker's own level and skills for the dialogue's conditions (model.rs PlayerFacts `level`, `skills`)
            f.level = Some(level);
            f.skills = self.skills.get(&player).copied();
            for x in &v[7..] {
                if let Some(a) = x.strip_prefix("ar=") {
                    f.arrested = Some(a == "1");
                } else if let Some(w) = x.strip_prefix("ws=") {
                    f.weapon_state = w.parse().ok();
                } else if let Some(k) = x.strip_prefix("ek=") {
                    f.effect_keywords = hex_list(k);
                } else if let Some(k) = x.strip_prefix("wk=") {
                    f.worn_keywords = hex_list(k);
                } else if let Some(d) = x.strip_prefix("di=") {
                    f.disease = Some(d == "1");
                } else if let Some(k) = x.strip_prefix("sk=") {
                    f.spell_keywords = spell_keywords(k);
                } else if let Some(g) = x.strip_prefix("gd=") {
                    f.gold = g.parse().ok();
                } else if let Some(c) = x.strip_prefix("cg=") {
                    f.crime_gold = crime_gold(c);
                } else if let Some(k) = x.strip_prefix("me=") {
                    f.effects = hex_list(k);
                } else if let Some(h) = x.strip_prefix("hw=") {
                    f.hands = match h.as_bytes() {
                        [w @ (b'0' | b'1'), s @ (b'0' | b'1')] => Some((*w == b'1', *s == b'1')),
                        _ => None,
                    };
                } else if let Some(d) = x.strip_prefix("dj=") {
                    f.days_in_jail = d.parse().ok();
                } else if let Some(l) = x.strip_prefix("lc=") {
                    f.location = u32::from_str_radix(l, 16).ok();
                } else if let Some(k) = x.strip_prefix("mk=") {
                    f.map_markers = map_markers(k);
                } else if let Some(w) = x.strip_prefix("wx=") {
                    f.sky = sky_state(w);
                }
            }
        }
        let (sneaking, running) = (v[0] == "1", v[1] == "1");
        let (Ok(sneak_skill), Ok(equipped_weight)) = (v[2].parse::<f32>(), v[3].parse::<f32>()) else { return };
        let same = self.state.entities.get(&entity).is_some_and(|e| {
            e.has(sk_sim::state::flag::STATE_KNOWN) && e.has(sk_sim::state::flag::SNEAKING) == sneaking && e.has(flag::RUN) == running && self.state.ext.players.get(&entity) == Some(&sk_sim::features::players::Reported { sneak_skill: sneak_skill.clamp(0.0, 100.0), equipped_weight: equipped_weight.max(0.0), level, race, female })
        });
        if !same {
            let i = self.stamp_server(players::op::PlayerState { entity, sneaking, running, sneak_skill, equipped_weight, level, race, female }.into());
            self.relay(out, &i, 0, 0);
        }
    }

    /// A game's `pfighter v1 ...` (its player's equipment: see `parse_gear`): kept, and the player's `Stats` rebuilt from it
    /// with its skills (pstate's `s=`) by the loadout loader (sk_sim::combat::loadout::player_stats); a changed loadout is
    /// stamped as a Fighter input (the pools carry over).
    pub fn player_gear(&mut self, player: u16, payload: &str, out: &mut Vec<Out>) {
        match parse_gear(payload) {
            Some(g) => {
                self.gear.insert(player, g);
                self.restat(player, out);
            }
            None => println!("sim: player {player}'s pfighter didn't parse: {}", &payload[..payload.len().min(120)]),
        }
    }

    /// (r887, SK_SERVER_DAMAGE) A player's fighter as the server built it from its `pfighter` and skills (`restat`), and whether its
    /// last state report has it sneaking: the attacker's side of the server's damage for its blows (main.rs `server_damage`). None
    /// until both are reported.
    pub fn player_fighter(&self, player: u16) -> Option<(sk_sim::combat::Stats, bool)> {
        let entity = *self.players.get(&player)?;
        let stats = self.state.ext.combat.fighters.get(&entity).filter(|_| self.armed.contains(&entity))?.stats;
        Some((stats, self.state.entities.get(&entity).is_some_and(|e| e.has(flag::SNEAKING))))
    }

    /// (r971) What the server's damage for player `player`'s spell needs from its reported kit: whether it knows or holds the spell, its
    /// perks' multiplier on that element's magnitude (entry 0x1D), and how long its magicka holds a stream of it (s).
    pub fn player_spell(&self, player: u16, form: u32, element: sk_sim::combat::Element) -> Option<(bool, f32, f64)> {
        let g = self.gear.get(&player)?;
        let has = g.spells.contains(&form) || g.right_spell == form || g.left_spell == form;
        // (the spell's stored cost, no skill term: the shorter hold is never less than half the engine's; the regen pauses while it runs)
        let cost = self.loadout?.spell_cost(form).unwrap_or(0.0).max(1.0);
        Some((has, sk_sim::combat::magic::augment(&g.perks, element), 2.0 * g.magicka as f64 / cost as f64))
    }

    /// (r979) Does player `player` know or hold the spell, by the kit its game reported?
    pub fn player_knows(&self, player: u16, form: u32) -> bool {
        self.gear.get(&player).is_some_and(|g| g.spells.contains(&form) || g.right_spell == form || g.left_spell == form)
    }

    /// (r971) A spell record's cost, 0 when the catalogue has none.
    pub fn spell_cost(&self, form: u32) -> f32 {
        self.loadout.and_then(|c| c.spell_cost(form)).unwrap_or(0.0)
    }

    /// (r971) An aimed bolt as player `player` throws it, in a hand now or not.
    pub fn player_bolt(&self, player: u16, form: u32) -> Option<sk_sim::combat::Spell> {
        let skills = self.skills.get(&player)?;
        self.loadout?.damage_spell(form, &|av| skills.get((av as usize).wrapping_sub(6)).copied().unwrap_or(0.0))
    }

    /// (r887) A weapon record as player `player` wields it (its reported skills): the left hand's for the server's damage.
    pub fn player_weapon(&self, player: u16, form: u32) -> Option<sk_sim::combat::Weapon> {
        self.loadout?.weapon(form, self.skills.get(&player)?)
    }

    /// (r891, SK_WEAPON_CRIT) The critical of player `player`'s blow with weapon record `form` (its CRDT, the player's reported
    /// CriticalChance): (chance per mille, damage). (0, 0) with the switch off.
    pub fn player_weapon_crit(&self, player: u16, form: u32) -> Option<(f32, f32)> {
        if !weapon_crit_on() {
            return Some((0.0, 0.0));
        }
        let (cat, g) = (self.loadout?, self.gear.get(&player)?);
        // (r892, SK_CRIT_PERKS) then its perks' entries 1 and 2 (the `pfighter perks=` it reported)
        Some(cat.player_crit_with_perks(cat.weapon_crit(form, g.crit_av)?, &g.perks, form).0)
    }

    /// (r894) A player's skill `av` (6..23) as its game reported it (`pstate s=`); None: not reported.
    pub fn player_skill(&self, player: u16, av: u8) -> Option<f32> {
        let i = (av as usize).checked_sub(6).filter(|i| *i < 18)?;
        self.skills.get(&player).map(|s| s[i])
    }

    /// (r894) A player's perks as its game reported them (`pfighter perks=`); None: no report yet.
    pub fn player_perks(&self, player: u16) -> Option<&[u32]> {
        self.gear.get(&player).map(|g| &g.perks[..])
    }

    /// (r887) The difficulty a player's game reported (`pfighter diff=`): what its engine's DamageHealth multiplies by.
    pub fn player_difficulty(&self, player: u16) -> Option<u8> {
        self.gear.get(&player).map(|g| g.difficulty.min(5))
    }

    /// Rebuild a player's `Stats` from its reported gear and skills; stamp it when it changed.
    fn restat(&mut self, player: u16, out: &mut Vec<Out>) {
        let (Some(&entity), Some(gear), Some(skills), Some(cat)) = (self.players.get(&player), self.gear.get(&player), self.skills.get(&player), self.loadout) else { return };
        let Some(&(race, female)) = self.body_of.get(&player) else { return };
        if gear.health <= 0.0 {
            return; // (no maxima reported yet)
        }
        let Some(mut stats) = sk_sim::combat::loadout::player_stats(cat, gear, skills, race, female) else {
            println!("sim: player {player}'s loadout can't be built (race {race:08X} not in loadout.txt)");
            return;
        };
        if !weapon_crit_on() {
            (stats.crit_chance, stats.crit_damage) = (0.0, 0.0); // (r891 off: no critical, as before)
        }
        if !sk_sim::combat::stats_ok(&stats) {
            println!("sim: player {player}'s loadout refused (a number out of range)");
            return;
        }
        if self.state.ext.combat.fighters.get(&entity).is_some_and(|f| f.stats == stats) {
            return;
        }
        self.armed.insert(entity);
        let i = self.stamp_server(combat::op::Fighter { entity, stats: Box::new(stats) }.into());
        self.relay(out, &i, 0, 0);
    }

    /// A game's pose (its pose stream): sampled into the sim as `Place` inputs.
    pub fn pose(&mut self, player: u16, space: u32, pos: [f32; 3]) {
        self.poses.insert(player, (space, pos));
    }

    pub fn leave(&mut self, player: u16, out: &mut Vec<Out>) {
        self.poses.remove(&player);
        self.rtts.remove(&player);
        if let Some(entity) = self.players.remove(&player) {
            self.placed.remove(&entity);
            if self.state.entities.contains_key(&entity) {
                let i = self.stamp_server(InputKind::Leave { entity });
                self.relay(out, &i, 0, 0);
            }
        }
    }

    /// The script-facing sim events since the last call, in (tick, seq) order.
    pub fn take_events(&mut self) -> Vec<sk_sim::input::Event> {
        std::mem::take(&mut self.script_events)
    }

    /// The script variables the region's package conditions name (GetVMQuestVariable / GetVMScriptVariable: (form, variable
    /// lower-case)), for the story to answer (`set_vm_vars`).
    pub fn vm_var_wants(&self) -> Vec<(u32, String)> {
        // (round 526) the subjects GetInFaction / GetFactionRank on the subject ask about: every NPC the region decides packages for
        let subjects: std::collections::BTreeSet<u32> = self.driven.keys().chain(self.bases.keys()).chain(self.alias_packages.keys()).chain(self.cond_subjects.iter()).copied().collect();
        let subjects: Vec<u32> = subjects.into_iter().collect();
        let own = |f: &u32| self.facts_for.as_ref().is_none_or(|o| o.contains(f)); // (r1136)
        let mut v: Vec<(u32, String)> = self.packages.by_form.iter().filter(|(f, _)| own(f)).flat_map(|(_, p)| p.conds.iter()).flat_map(|c| cond_wants(c, &subjects)).collect();
        // (r851) and the condition functions the story answers, the trees' nodes' too
        v.extend(self.cond_items.iter().flat_map(|(_, c)| cond_wants(c, &subjects)));
        v.extend(fn_wants(&self.cond_items, &subjects, &self.world_data));
        // (r1126, SK_SEAT_ITEM) what the furniture here asks its user to hold (Riverwood's bucket seat): GetItemCount of every body here, and of those about
        // to be taken (`cond_subjects`), so none is seated before the answer
        if seat_item_on() {
            let items: std::collections::BTreeSet<u32> = self.region.objects.values().map(|o| o.asks_item).filter(|&i| i != 0).collect();
            v.extend(items.iter().flat_map(|&i| subjects.iter().map(move |&f| (f, sk_sim::worlddata::fn_var(47, i as u64, 0, 0)))));
        }
        v.sort();
        v.dedup();
        v
    }

    /// (r861) The story's fills of the package quests' aliases that `stack`'s package inputs name (`pkg_alias_refs`), as the interiors'
    /// `hand_story` sets them for its regions; an alias the story has not filled is taken out.
    pub fn hand_alias_fills(&mut self, st: &crate::story::Story, stack: &[u32]) {
        let (aliases, _) = self.package_alias_inputs(stack);
        for (pkg, alias) in aliases {
            let q = st.model().package_quest(pkg);
            match if q == 0 { 0 } else { st.model().start_fill(q, alias) } {
                0 => self.pkg_alias_refs.remove(&(pkg, alias)),
                fill => self.pkg_alias_refs.insert((pkg, alias), fill),
            };
        }
    }

    /// (r861) What the conditions read of the story's references: the package quests' alias fills (`pkg_alias_refs`, for a package input
    /// naming an alias: sk-sim `WorldData::package_value`) and the subjects the story created at run time (no linked reference).
    /// `subjects`: the actors the region decides for. A created one, and a created alias fill, is also given its record type (an actor's
    /// ACHR) where the region's data has none: GetIsReference on a fill (`is_ref`) read it from world.txt's T lines, which no created
    /// reference has.
    pub fn set_story_refs(&mut self, st: &crate::story::Story, subjects: impl IntoIterator<Item = u32>) {
        self.world_data.alias_fills = self.pkg_alias_refs.clone();
        let created: std::collections::BTreeSet<u32> = subjects.into_iter().chain(self.pkg_alias_refs.values().copied()).filter(|&r| st.model().is_created(r)).collect();
        for &r in &created {
            if st.is_actor(r) {
                self.world_data.types.entry(r).or_insert(sk_sim::ai::conditions::ftype::ACHR);
            }
        }
        self.world_data.created = created;
    }

    /// (r1136, interiors.rs `SK_DROP_OFF_TICK`) The region is over: its copy of the world's facts is freed on a thread of its own.
    pub fn end(mut self) {
        crate::interiors::free_off_tick(std::mem::take(&mut self.world_data));
    }

    /// (r1136) From now on the story's facts are asked for these packages alone: the ones `stack` and `base`'s own lists let the next decision pick
    /// (a condition and a package's data are read by their own package: `CondWorld`'s `sol.package`). None: for every package read so far.
    pub fn facts_for(&mut self, who: Option<(&[u32], u32)>) {
        let of = who.map(|(stack, base)| stack.iter().copied().chain(self.packages.selectable(base)).collect());
        if of != self.facts_for {
            self.facts_for = of;
            self.cond_items_of = usize::MAX; // (another set than the one read)
        }
    }

    /// (r851) The packages' conditions and data, read again when a package was added.
    fn read_package_conditions(&mut self) {
        if !sk_sim::worlddata::story_conditions_on() || self.cond_items_of == self.packages.by_form.len() {
            return;
        }
        self.cond_items_of = self.packages.by_form.len();
        let pk = &self.packages;
        let of: Vec<u32> = match self.facts_for.as_ref() {
            Some(own) => own.iter().copied().filter(|p| pk.by_form.contains_key(p)).collect(),
            None => pk.by_form.keys().copied().collect(),
        };
        self.world_data.package_refs = of.iter().flat_map(|&p| package_refs(pk, p)).collect();
        self.world_data.package_links = of.iter().flat_map(|&p| package_links(pk, p)).collect();
        self.world_data.package_aliases = of.iter().flat_map(|&p| package_alias_targets(pk, p)).collect();
        self.cond_items = of.iter().flat_map(|&p| package_items(pk, p)).collect();
        // what the packages' object-id targets name (a Find's prey): asked of the story as a faction, for every body here
        self.find_ids = of.iter().flat_map(|&p| target_ids(pk, p)).collect();
        // (r855) a Guard's selector may name a form list (0x1403F4EA0, recursive): its entries' members are asked for too
        let lists = sk_sim::packages::form_lists();
        let mut todo: Vec<u32> = self.find_ids.iter().copied().collect();
        while let Some(x) = todo.pop() {
            todo.extend(lists.get(&x).into_iter().flatten().copied().filter(|&m| self.find_ids.insert(m)));
        }
        self.cond_items.extend(self.find_ids.iter().map(|&f| (0, sk_sim::ai::conditions::Item { op_flags: 0, value_bits: 0, func: 71, p1: f, p2: 0, run_on: 0, reference: 0, p3: 0, text: Default::default() })));
    }

    /// (r851) `brain::Region::of_id` from the facts just renewed: who of this region's bodies is in each named faction (the story's ranks),
    /// and which references have the named base. A form list is not judged (the engine's test 0x140416A20 has no case for it).
    fn renew_targets(&mut self) {
        let lists = sk_sim::packages::form_lists();
        let mut of_id: BTreeMap<u32, std::collections::BTreeSet<u32>> = BTreeMap::new();
        for &x in self.find_ids.iter().filter(|x| !lists.contains_key(x)) {
            let var = sk_sim::worlddata::faction_rank_var(x);
            let member = |f: u32| self.world_data.vm_vars.as_ref().and_then(|v| v.get(&(f, var.clone()))).is_some_and(|&r| r >= 0.0);
            let bodies = self.driven.keys().copied().filter(|&f| member(f) || self.bases.get(&f) == Some(&x));
            let objects = self.region.objects.keys().copied().filter(|r| self.world_data.ref_base.get(r) == Some(&x));
            of_id.insert(x, bodies.chain(objects).collect());
        }
        if self.region.of_id != of_id {
            self.region.of_id = of_id;
        }
    }

    /// (r1126, SK_SEAT_ITEM) `brain::Region::lacks` from the facts just renewed: the bodies the story knows to hold none of an item a furniture
    /// here asks for. One the story does not know is not in it (it is seated, as before).
    fn renew_lacks(&mut self) {
        let items: std::collections::BTreeSet<u32> = self.region.objects.values().map(|o| o.asks_item).filter(|&i| i != 0 && seat_item_on()).collect();
        let count = |f: u32, i: u32| self.world_data.vm_vars.as_ref().and_then(|v| v.get(&(f, sk_sim::worlddata::fn_var(47, i as u64, 0, 0)))).copied();
        let lacks: std::collections::BTreeSet<(u32, u32)> = items.iter().flat_map(|&i| self.driven.keys().chain(self.cond_subjects.iter()).map(move |&f| (f, i))).filter(|&(f, i)| count(f, i) == Some(0.0)).collect();
        if self.region.lacks.is_empty() && !lacks.is_empty() {
            println!("sim: {} bodies hold none of {items:08X?}: a furniture here whose every entry asks for one refuses them, and their Sandbox picks again (SK_SEAT_ITEM)", lacks.len());
        }
        self.region.lacks = lacks;
    }

    /// The story's answers for `vm_var_wants` (Story::vm_vars: its VM's Conditional scripts, as the engine reads them), for the
    /// package conditions (MQ106DelphineToRoom: GetVMQuestVariable(MQ106, ::playerInRoom_var) == 1); without them such a package is
    /// undecidable and the NPC keeps its old one. `vars` is asked at most once a sim second (the package decisions' rate).
    /// `done` is the story's done stages per quest (GetStageDone in the same conditions: MQ104IrilethToFortExterior's). `force`: now,
    /// whatever the rate (a test's step).
    pub fn set_vm_vars(&mut self, force: bool, vars: impl FnOnce(&[(u32, String)]) -> BTreeMap<(u32, String), f32>, done: impl FnOnce() -> BTreeMap<u32, std::collections::BTreeSet<u16>>) {
        if !force && self.world_data.vm_vars.is_some() && self.state.tick < self.vm_vars_tick + TICK_HZ as Tick {
            return;
        }
        self.vm_vars_tick = self.state.tick;
        self.read_package_conditions();
        let v = vars(&self.vm_var_wants());
        if self.world_data.vm_vars.as_ref() != Some(&v) {
            self.world_data.vm_vars = Some(v);
        }
        self.renew_targets();
        self.renew_lacks();
        let d = done();
        if self.world_data.stages_done.as_ref() != Some(&d) {
            self.world_data.stages_done = Some(d);
        }
    }

    /// (r1137, walkbody.rs `SK_AWAY_FACTS_NOW`) The story's facts the package conditions read, as they are now: before each away look
    /// (`alias_walks`, `away_packages`), whatever `set_vm_vars`' own second.
    pub fn away_facts(&mut self, st: &crate::story::Story, stages: impl FnOnce() -> BTreeMap<u32, u16>) {
        if !crate::walkbody::away_facts_now_on() {
            return;
        }
        self.stages = stages();
        self.set_completed(|| st.completed_quests());
        self.set_vm_vars(true, |w| st.vm_vars(w), || st.stages_done());
    }

    /// (r900, sk-sim `SK_REGION_QUEST_COMPLETED`) The story's completed quests (`Story::completed_quests`) for this region's own package
    /// conditions (GetQuestCompleted 543), handed beside `set_vm_vars` wherever the story's facts are: before, only the schedule's asks
    /// had them, and a streamed region refused Faendal 0001348C for good (build 457, delivery-chest-elsewhere).
    pub fn set_completed(&mut self, completed: impl FnOnce() -> std::collections::BTreeSet<u32>) {
        if !sk_sim::worlddata::region_quest_completed_on() {
            return;
        }
        let c = completed();
        if self.world_data.quests_completed.as_ref() != Some(&c) {
            self.world_data.quests_completed = Some(c);
        }
    }

    /// The package begins, completions and changes since the last call (form, package, when), in order: each package's fragment
    /// for it runs in the story's VM (the engine's PackageBegin / PackageEnd / PackageChange events on the PF_ script).
    pub fn take_package_events(&mut self) -> Vec<(u32, u32, crate::papyrus::model::PackageWhen)> {
        std::mem::take(&mut self.package_events)
    }

    /// A story NPC the sim does not drive (its owner's game runs its AI; the server has its live position): which of its quest
    /// aliases' packages applies now (`stack`, the first valid one, as `decide_packages` chooses), and when that package is a Travel,
    /// its Location (type, value, radius). Err: undecidable now. Packages not yet read are parsed from packages.txt on demand.
    /// Parses the packages of `stacks` that are not parsed yet, in one pass over packages.txt (each pass reads the whole export: one per
    /// actor stalled the server's pump for seconds when `alias_walks` first met every story actor; mq-run round 38).
    pub fn ensure_alias_packages(&mut self, stacks: &[u32]) {
        let mut missing: Vec<u32> = stacks.iter().copied().filter(|p| !self.packages.by_form.contains_key(p) && !self.alias_parsed.contains(p)).collect();
        missing.sort_unstable();
        missing.dedup();
        self.alias_parsed.extend(missing.iter().copied());
        if let (false, Some(text)) = (missing.is_empty(), self.packages_text.as_ref()) {
            let p = sk_sim::packages::parsed(text);
            if sk_sim::nav::store::ready_off_tick_on() {
                p.add_to(&mut self.packages, &[], &missing); // (r948, SK_READY_OFF_TICK) the same, no copy of every package's names
            } else {
                let more = p.parse_with(&missing);
                self.packages.by_form.extend(more.by_form);
                self.packages.names.extend(more.names);
                self.packages.tree_lines.extend(more.tree_lines);
            }
        }
        self.add_cond_forms();
    }

    /// (r757, `SK_ALIAS_COND_FORMS`) The whole world index the region takes the later packages' condition forms from (`add_cond_forms`);
    /// the packages it has parsed already get theirs now.
    pub fn set_cond_index(&mut self, index: std::sync::Arc<WorldData>) {
        self.cond_index = Some(index);
        self.add_cond_forms();
    }

    /// (r757) Whether the region has the whole world index (`set_cond_index`).
    pub fn has_cond_index(&self) -> bool {
        self.cond_index.is_some()
    }

    /// (r757, `SK_ALIAS_COND_FORMS`) Every parsed package not given its condition forms yet: the forms its conditions name (each item's
    /// two parameters and its reference, as `inn_full` keeps them for the region's own NPCs) that the region's world data lacks get their
    /// record type and, for a placed reference, its cell, base object and default link, from the whole index. Returns how many forms
    /// were added. Nothing without the switch or the index.
    pub fn add_cond_forms(&mut self) -> usize {
        if !crate::interiors::alias_cond_forms_on() {
            return 0;
        }
        // (r1039) asked for every away actor of a look, up to three times each: `cond_formed` holds only packages of `by_form`, which never
        // loses one, so equal counts mean none is new and the walk of every parsed package is not made
        if self.cond_formed.len() == self.packages.by_form.len() {
            return 0;
        }
        let Some(ix) = self.cond_index.clone() else { return 0 };
        let new: Vec<u32> = self.packages.by_form.keys().copied().filter(|p| !self.cond_formed.contains(p)).collect();
        if new.is_empty() {
            return 0;
        }
        let forms: std::collections::BTreeSet<u32> = new.iter().filter_map(|p| self.packages.by_form.get(p)).flat_map(|p| p.conds.iter().flat_map(|c| [c.p1, c.p2, c.reference])).filter(|&f| f != 0).collect();
        self.cond_formed.extend(new);
        let mut n = 0;
        for f in forms {
            if !self.world_data.types.contains_key(&f) {
                if let Some(&t) = ix.types.get(&f) {
                    self.world_data.types.insert(f, t);
                    n += 1;
                }
            }
            if !self.world_data.ref_cell.contains_key(&f) {
                if let (Some(&c), Some(&b)) = (ix.ref_cell.get(&f), ix.ref_base.get(&f)) {
                    self.world_data.ref_cell.insert(f, c);
                    self.world_data.ref_base.insert(f, b);
                    if let Some(&l) = ix.ref_link.get(&f) {
                        self.world_data.ref_link.entry(f).or_insert(l);
                    }
                }
            }
        }
        n
    }

    /// (r584, `moved_away`) `base`'s own package list and its packages, from packages.txt, when the region's parse lacks them (the
    /// region parsed only its own NPCs' lists): asked once per base.
    pub fn ensure_own_list(&mut self, base: u32) {
        if self.packages.has_lists(base) || !self.own_lists_tried.insert(base) {
            return;
        }
        let Some(text) = self.packages_text.clone() else { return };
        let p = sk_sim::packages::parsed(&text);
        if sk_sim::packages::template_packages_on() {
            // (r660) the lists after the engine's template pass (AI.md 4.1.1), as `Packages::parse` resolves them
            match p.resolved_lists(base) {
                Ok((list, d)) => {
                    if let Some(d) = d.cloned() {
                        self.ensure_alias_packages(&d);
                        self.packages.defaults.insert(base, d);
                    }
                    if !list.is_empty() {
                        self.ensure_alias_packages(&list);
                        self.packages.lists.insert(base, list);
                    }
                }
                Err(_) => {
                    // (r849) with the lists of every NPC its template can give (`pick_lists`)
                    self.packages.merge(p.packages_for(&[base]));
                }
            }
            return;
        }
        // (r637) and its default package list (AI.md 4.1 step 3)
        if let Some(d) = p.default_of(base).cloned() {
            self.ensure_alias_packages(&d);
            self.packages.defaults.insert(base, d);
        }
        let Some(list) = p.list_of(base).cloned() else { return };
        self.ensure_alias_packages(&list);
        self.packages.lists.insert(base, list);
    }

    /// (r628) The references the Location inputs of `stack`'s packages and `base`'s own list name (`loc=<kind>,<ref>,<radius>`),
    /// those packages parsed first: an exterior region of the interiors places them from the story (the world index has no positions).
    pub fn package_location_refs(&mut self, stack: &[u32], base: u32) -> Vec<u32> {
        self.ensure_alias_packages(stack);
        self.ensure_own_list(base);
        let own: Vec<u32> = self.packages.selectable(base).collect();
        let mut v: Vec<u32> = stack
            .iter()
            .chain(own.iter())
            .filter_map(|p| self.packages.by_form.get(p))
            .flat_map(|p| p.inputs.iter().filter(|i| i.1 == "Location").filter_map(|i| i.2.trim_start_matches("loc=").split(',').nth(1).and_then(|x| u32::from_str_radix(x, 16).ok())))
            .filter(|&f| f != 0)
            .collect();
        v.sort_unstable();
        v.dedup();
        v
    }

    /// (r628) Place reference `form` at `pos` in the region's world facts (an exterior region of the interiors: the story's place).
    /// (r628b) `space`: where the story has it (another space than the region's: its Location is reached through load doors).
    pub fn place_ref(&mut self, form: u32, space: u32, pos: [f32; 3]) {
        self.world_data.ref_pos.insert(form, Vec3::new(pos[0], pos[1], pos[2]));
        if space != self.cell {
            self.ref_space.insert(form, space);
        } else {
            self.ref_space.remove(&form);
        }
        // (r716) and for the runner, which follows a package's reference where it is now (a Travel's moving target, GetWithinPackageLocation,
        // a Flee's threat): in the brain's space naming (`nav_space`)
        let s = if space == self.cell { self.region.space } else { self.nav_space(space) };
        self.region.placed.insert(form, (s, Vec3::new(pos[0], pos[1], pos[2])));
    }

    /// (r716) The (package, alias) pairs of `stack`'s packages that name their quest's alias (a Location input of PLDT type 8, a SingleRef
    /// input of target type 4), and the specific references of their SingleRef inputs (target type 0): what `Interiors::hand_story` resolves
    /// and places for `package_spec`.
    pub fn package_alias_inputs(&mut self, stack: &[u32]) -> (Vec<(u32, i32)>, Vec<u32>) {
        self.ensure_alias_packages(stack);
        let (mut aliases, mut refs) = (Vec::new(), Vec::new());
        for &pkg in stack {
            let Some(p) = self.packages.by_form.get(&pkg) else { continue };
            for (_, ty, val) in &p.inputs {
                let v: Vec<&str> = val.splitn(2, '=').nth(1).unwrap_or("").split(',').collect();
                let (Some(Ok(k)), Some(Ok(x))) = (v.first().map(|k| k.parse::<i32>()), v.get(1).map(|x| u32::from_str_radix(x, 16))) else { continue };
                match (ty.as_str(), k) {
                    ("Location", 8) | ("SingleRef", 4) => aliases.push((pkg, x as i32)),
                    ("SingleRef", 0) if x != 0 && x != 0x14 => refs.push(x),
                    _ => {}
                }
            }
            // (r989, SK_PACKAGE_ALIAS_CONDS) and the aliases its conditions run on
            if sk_sim::worlddata::package_alias_conds_on() {
                aliases.extend(p.conds.iter().filter(|c| c.run_on == 5).map(|c| (pkg, c.p3 as i32)));
            }
        }
        aliases.sort_unstable();
        aliases.dedup();
        refs.sort_unstable();
        refs.dedup();
        (aliases, refs)
    }

    /// (r757, `SK_ESCORT_LEAF`) The NPCs this region drives on an escort now (their package's tree has an Escort procedure: the runner's
    /// leaf), where it has them: (form, position).
    pub fn escort_driven(&self) -> Vec<(u32, [f32; 3])> {
        self.driven
            .iter()
            .filter(|(_, id)| self.active.get(id).is_some_and(|&pkg| self.packages.with_tree(pkg, |t| t.nodes.iter().any(|n| matches!(n, sk_sim::ai::tree::Node::Procedure { name, .. } if matches!(name.as_str(), "Escort" | "Follow" | "FollowTo")))).unwrap_or(false))) // (r850: a follower's place is the region's too)
            .filter_map(|(&f, id)| self.state.entities.get(id).map(|e| (f, [e.pos.x, e.pos.y, e.pos.z])))
            .collect()
    }

    /// (r757, `SK_ESCORT_LEAF`) The party's players where the server has them (space, position): the runner's player (`tgt=0,14`) for a
    /// region with no player bodies of its own (the interiors' regions: an Escort's followers, its GetWithinDistance on the player), in
    /// the brain's naming of their spaces (`nav_space`; the region's own space is the brain's).
    pub fn set_party(&mut self, party: &[(u32, [f32; 3])]) {
        let v: Vec<(u32, Vec3)> = party.iter().map(|&(sp, p)| (if sp == self.cell { self.region.space } else { self.nav_space(sp) }, Vec3::new(p[0], p[1], p[2]))).collect();
        self.region.party = v;
    }

    /// (r628b) Where the region has a reference placed (`place_ref`): (space, position).
    pub fn placed_ref(&self, form: u32) -> Option<(u32, [f32; 3])> {
        let p = self.world_data.ref_pos.get(&form)?;
        Some((self.ref_space.get(&form).copied().unwrap_or(self.cell), [p.x, p.y, p.z]))
    }

    /// (r628b) The navmesh's name for a space: a worldspace's persistent cell (all.sknav's doors and infos name exterior spaces so:
    /// Tamriel 0000003C is 00000D74), else the space itself (an interior cell; a region whose navmesh has no worlds table).
    pub fn nav_space(&self, space: u32) -> u32 {
        let worlds = self.nav.as_ref().map(|n| &n.worlds);
        worlds.and_then(|w| w.get(&space).copied()).or_else(|| (space == 0x3C && worlds.is_some_and(|w| w.len() > 1)).then_some(0xD74)).unwrap_or(space)
    }

    /// (r628b) The interiors' exterior regions' navmesh: the meshes of `grids` ((worldspace, grid x, grid y)) and of `cells` (interior
    /// cells), with the store's load doors and worlds, so a Travel's route may cross load doors (sk-sim route.rs `route`, AI.md 7.2). The
    /// brain's space is the region's worldspace by the navmesh's name (`nav_space`). Returns the meshes.
    pub fn set_nav_window(&mut self, store: &sk_sim::nav::store::Store, grids: &std::collections::BTreeSet<(u32, i32, i32)>, cells: &std::collections::BTreeSet<u32>) -> usize {
        let _w = sk_sim::worklog::span("nav window", || format!("{:08X}: {} grid cells, {} interiors", self.cell, grids.len(), cells.len())); // (r988: a measure)
        let mut forms: Vec<u32> = grids.iter().flat_map(|&(w, x, y)| store.of_grid(w, x as i16, y as i16).iter().copied()).collect();
        forms.extend(cells.iter().flat_map(|&c| store.of_cell(c).iter().copied()));
        forms.sort_unstable();
        forms.dedup();
        self.set_load_doors(store);
        let mut worlds = store.worlds.clone();
        worlds.entry(0x3C).or_insert(0xD74);
        // (r809, SK_NAV_WINDOW_REUSE) the meshes the window held already are kept (the store's own parse of the same records), not asked
        // of the store again: its cache holds 512, and Helgen's window holds ~6,400 (every change read and parsed them all again)
        let set = match self.nav.as_ref().filter(|_| crate::interiors::nav_window_reuse_on()) {
            Some(old) => sk_sim::nav::NavSet::from_arcs(forms.iter().filter_map(|&f| old.set.index(f).map(|i| old.set.meshes[i].clone()).or_else(|| store.mesh(f))).collect()),
            None => store.set_of(&forms),
        };
        self.nav = Some(sk_sim::nav::sknav::NavData { set, infos: BTreeMap::new(), doors: self.load_doors.0.clone(), worlds });
        let old = self.region.space;
        self.region.space = self.nav_space(self.cell);
        // (r716) the references placed in the region's own space follow its new name
        let new = self.region.space;
        for v in self.region.placed.values_mut().filter(|v| v.0 == old) {
            v.0 = new;
        }
        // (r854) and those of another space, placed before this navmesh had the worlds' names
        if let Some(n) = self.nav.as_ref() {
            for v in self.region.placed.values_mut().filter(|v| v.0 != new) {
                v.0 = n.worlds.get(&v.0).copied().unwrap_or(v.0);
            }
        }
        // (r757) and the party told to its runner (`set_party`)
        for v in self.region.party.iter_mut().filter(|v| v.0 == old) {
            v.0 = new;
        }
        // (r993) and the places its actors were given before
        if crate::interiors::nav_renames_walks_on() {
            if let Some(n) = self.nav.as_ref() {
                self.ai.rename_spaces(&|s| if s == old { new } else { n.worlds.get(&s).copied().unwrap_or(s) });
            }
        }
        self.nav.as_ref().map_or(0, |n| n.set.meshes.len())
    }

    /// (r632) The region's navmesh set (shared meshes: a cheap clone), for a ground built over it (sk-sim nav::ground). None: no navmesh.
    pub fn nav_set(&self) -> Option<sk_sim::nav::NavSet> {
        self.nav.as_ref().map(|n| n.set.clone())
    }

    /// (r948) The navmesh's height at `at` in `space` (sk-sim ground `height_in`), without a copy of the set. None: no navmesh there.
    pub fn nav_height(&self, space: u32, at: [f32; 3]) -> Option<f32> {
        self.nav.as_ref().and_then(|n| sk_sim::nav::ground::height_in(&n.set, space, at))
    }

    /// (r968) The height of the region's collision at `at`: the first surface down from `lift` over it, no deeper than `depth`.
    pub fn collision_floor(&self, at: [f32; 3], lift: f32, depth: f32) -> Option<f32> {
        self.world.floor_under(Vec3::new(at[0], at[1], at[2]), lift, depth)
    }

    /// (r968) The collision came in under the actors driven here that are in the grid cells `came`: each stands on it now (`lift`, `depth`
    /// as `collision_floor`). One in a furniture keeps the furniture's place.
    pub fn stand_on_collision(&mut self, came: &std::collections::BTreeSet<(i32, i32)>, lift: f32, depth: f32) {
        for id in self.driven.values() {
            let Some(e) = self.state.entities.get_mut(id) else { continue };
            let cell = ((e.pos.x / 4096.0).floor() as i32, (e.pos.y / 4096.0).floor() as i32);
            if e.kind != Kind::Npc || e.has(sk_sim::state::flag::SEATED) || !came.contains(&cell) {
                continue;
            }
            if let Some(z) = self.world.floor_under(e.pos, lift, depth) {
                e.pos.z = z;
            }
        }
    }

    /// (r850) The activations the driven actors' Activate procedures made since the last call: (actor, target, count).
    /// (r855) who its NPCs' Guards confront (the predators' prey): (the guard, the actor).
    pub fn take_hunts(&mut self) -> Vec<(u32, u32)> {
        self.ai.take_hunts()
    }
    pub fn take_activations(&mut self) -> Vec<(u32, u32, i32)> {
        self.ai.take_activations()
    }

    /// (r850) Every reference `form`'s packages (its alias stack `stack`, its base's own list) go by: their SingleRef and Location inputs'
    /// (the reference itself or the actor's linked one) and the whole of a Patrol's route. `Interiors::hand_story` places each where the
    /// story has it before the region judges the actor: a region's own data places its cell's references alone, an exterior's none.
    pub fn package_places(&mut self, form: u32, stack: &[u32], base: u32) -> Vec<u32> {
        self.ensure_alias_packages(stack);
        self.ensure_own_list(base);
        let own: Vec<u32> = self.packages.selectable(base).collect();
        let pkgs: Vec<u32> = stack.iter().chain(own.iter()).copied().collect();
        self.places_of(form, &pkgs)
    }

    /// (r850) The actors driven here whose package now goes by a place in another space: (actor, where it is, those places). What an
    /// interior's navmesh window must reach (the load doors of the way there).
    pub fn active_ways_out(&self) -> Vec<(u32, [f32; 3], Vec<(u32, [f32; 3])>)> {
        let mut out = Vec::new();
        // (r989, SK_TRAVEL_PLACES) and the fills of the aliases the package names (Farkas and Ria: C00GiantAttack's giant, two doors away)
        let aliases = |pkg: u32| self.pkg_alias_refs.iter().filter(move |((p, _), _)| *p == pkg && crate::interiors::travel_places_on()).map(|(_, &r)| r);
        for (&f, id) in &self.driven {
            let (Some(&pkg), Some(e)) = (self.active.get(id), self.state.entities.get(id)) else { continue };
            let mut v: Vec<(u32, [f32; 3])> = self.places_of(f, &[pkg]).into_iter().chain(aliases(pkg)).filter_map(|r| Some((*self.ref_space.get(&r)?, self.world_data.ref_pos.get(&r)?))).map(|(s, p)| (s, [p.x, p.y, p.z])).collect();
            v.extend(self.cells_of(f, &[pkg], None)); // (r852)
            if !v.is_empty() {
                out.push((f, [e.pos.x, e.pos.y, e.pos.z], v));
            }
        }
        out
    }

    /// (r852) The other cells these packages' Locations name for `form` (PLDT 1), each with the place its load door comes out
    /// (`cell_location`, from `at`).
    fn cells_of(&self, form: u32, pkgs: &[u32], at: Option<Vec3>) -> Vec<(u32, [f32; 3])> {
        if !crate::interiors::cell_location_on() {
            return Vec::new();
        }
        let inputs = pkgs.iter().filter_map(|p| self.packages.by_form.get(p)).flat_map(|p| p.inputs.iter()).filter(|i| i.1 == "Location");
        let cells: std::collections::BTreeSet<u32> = inputs.filter_map(|i| u32::from_str_radix(i.2.strip_prefix("loc=1,")?.split(',').next()?, 16).ok()).filter(|&c| c != self.cell).collect();
        cells.into_iter().filter_map(|c| self.cell_location(c, form, at).ok()).map(|(_, t)| (t.space, [t.centre.x, t.centre.y, t.centre.z])).collect()
    }

    /// (r852) `cells_of` the packages an exterior region may put `form` on (its alias packages `stack`, its base's own list), from `at`:
    /// what the region's navmesh window must reach.
    pub fn package_cells(&self, stack: &[u32], base: u32, form: u32, at: [f32; 3]) -> Vec<(u32, [f32; 3])> {
        let own: Vec<u32> = self.packages.selectable(base).collect();
        self.cells_of(form, &stack.iter().chain(own.iter()).copied().collect::<Vec<_>>(), Some(Vec3::new(at[0], at[1], at[2])))
    }

    /// (r850) `package_places` of these packages (parsed already).
    fn places_of(&self, form: u32, pkgs: &[u32]) -> Vec<u32> {
        let mut v: Vec<u32> = Vec::new();
        for &pkg in pkgs {
            let Some(p) = self.packages.by_form.get(&pkg) else { continue };
            for PatrolStart { start, repeat, .. } in self.patrol_starts_of(pkg, form) {
                v.extend(sk_sim::ai::patrol::build(start, &|r| self.world_data.ref_link.get(&r).copied(), repeat).nodes.iter().copied());
            }
            // (a Location near a reference, PLDT 0, or near the linked one, 6: its centre, as the SingleRefs' target types 0 and 3)
            for (_, ty, val) in p.inputs.iter().filter(|i| i.1 == "SingleRef" || i.1 == "Location") {
                let loc = ty == "Location";
                let mut t = val.trim_start_matches("tgt=").trim_start_matches("loc=").split(',');
                let (Some(Ok(k)), Some(Ok(x))) = (t.next().map(|k| k.parse::<i32>()), t.next().map(|x| u32::from_str_radix(x, 16))) else { continue };
                v.extend(match k {
                    0 => Some(x),
                    3 if !loc => self.linked_ref(form, x),
                    6 if loc => self.linked_ref(form, x),
                    _ => None,
                });
            }
        }
        v.retain(|&r| r != 0 && r != 0x14);
        v.sort_unstable();
        v.dedup();
        v
    }

    /// (r850) `r`, a furniture `place_ref` placed here, as an object of the region `form` may get into: its enabled markers by MNAM (one
    /// where the server has no MNAM for its base), at the furniture's place. Nothing for a reference that is no furniture.
    pub fn place_seat(&mut self, form: u32, r: u32) {
        let w = &self.world_data;
        let (Some(&pos), Some(base)) = (w.ref_pos.get(&r), w.ref_base.get(&r)) else { return };
        let kind = match w.base_kind.get(base) {
            Some(sk_sim::worlddata::BaseKind::Furniture) => {
                let mnam = w.furn_mnam.get(base).copied().unwrap_or(1);
                aibrain::ObjKind::Furniture { mnam, markers: (mnam & 0x00FF_FFFF).count_ones() }
            }
            Some(sk_sim::worlddata::BaseKind::IdleMarker) => aibrain::ObjKind::IdleMarker { base: *base },
            _ => return,
        };
        let owner = w.owner.get(&r).copied().unwrap_or(0);
        let keyword = w.users.keyword(*base);
        if matches!(kind, aibrain::ObjKind::Furniture { markers: 1.., .. }) {
            self.placed_seats.insert(form);
        }
        self.region.objects.entry(r).or_insert(aibrain::Object { pos, owner, kind, keyword, asks_item: sk_sim::worlddata::entry_item(*base) });
    }

    /// (r1007) The furniture `form` may not use, by its base's (a leveled actor's pick's) and its race's keywords: a wolf at a miner's
    /// marker. Set as the region takes it, before its first pick; the engine asks the same (docs/re/AI.md 1.3). `on`: `furn_keyword_on`.
    pub fn bar_furniture(&mut self, form: u32, base: u32, on: bool) {
        let barred = if on { self.world_data.users.barred(sk_sim::packages::picked(form).unwrap_or(base)) } else { Default::default() };
        if barred.is_empty() {
            self.region.barred.remove(&form);
        } else if self.region.barred.get(&form) != Some(&barred) {
            // (said once a taking: a refused one is asked again and again)
            println!("sim: {form:08X} may not use furniture that asks for {}: neither its base nor its race has the keyword (SK_FURN_KEYWORD)", barred.iter().map(|k| format!("{k:08X}")).collect::<Vec<_>>().join(", "));
            self.region.barred.insert(form, barred);
        }
    }

    /// (r850) Is a seat one of `form`'s packages names placed here (`place_seat`)?
    pub fn has_placed_seat(&self, form: u32) -> bool {
        self.placed_seats.contains(&form)
    }

    /// (r854) The load doors there are now (interiors.rs `hand_locks`): for a Location in another cell and for the routes.
    pub fn set_doors_now(&mut self, d: &std::sync::Arc<crate::interiors::LoadDoors>) {
        if !std::sync::Arc::ptr_eq(&self.load_doors, d) {
            self.load_doors = d.clone();
            if let Some(n) = self.nav.as_mut().filter(|n| !n.doors.is_empty()) {
                n.doors = d.0.clone();
            }
        }
    }

    /// (r854) The load doors locked now, for the routes' costs.
    pub fn set_locked_doors(&mut self, locked: &std::sync::Arc<std::collections::BTreeSet<u32>>) {
        self.region.locked_doors = locked.clone();
    }

    /// (r854) The references this region knows that stand in another space than its own (world.txt's cells), placed there (`place_ref`), so
    /// a route to one goes through the load doors: a streamed exterior had them all as its own space's.
    pub fn place_other_spaces(&mut self) {
        let w = &self.world_data;
        let far: Vec<(u32, u32, Vec3)> = w
            .ref_pos
            .iter()
            .filter_map(|(&r, &p)| {
                let c = *w.ref_cell.get(&r)?;
                let s = if w.cell_interior.get(&c).copied().unwrap_or(false) { c } else { *w.cell_world.get(&c)? };
                (s != self.cell).then_some((r, s, p))
            })
            .collect();
        for (r, s, p) in far {
            self.place_ref(r, s, [p.x, p.y, p.z]);
        }
    }

    /// (r1099, doorway.rs SK_DOOR_FACTS_FIRST) The story's facts for `who` (actor, base), about to be judged here: their own packages' conditions
    /// read, and the story asked with them among the subjects, as the streamed exteriors' queue asks for its newcomers (r849).
    pub fn newcomer_facts(&mut self, who: &[(u32, u32)], stack: &[u32], facts: &dyn Fn(&[(u32, String)]) -> Option<sk_sim::worlddata::StoryFacts>) {
        for &(form, base) in who {
            let _ = self.prepare_procedure(base, stack); // (no export: the adoption says so)
            self.cond_subjects.insert(form);
        }
        self.read_package_conditions();
        let Some(f) = facts(&self.vm_var_wants()) else { return };
        if let Some(c) = f.completed {
            self.set_completed(|| c);
        }
        self.set_vm_vars(true, |_| f.vm_vars, || f.stages_done);
    }

    /// (r1099, doorway.rs SK_DOOR_GOAL) The places in other spaces the package `form` runs now goes by: where its tree's Patrols start
    /// first, then the rest (`active_ways_out`).
    pub fn ways_of(&self, form: u32) -> Vec<(u32, [f32; 3])> {
        let Some(pkg) = self.package_now(form) else { return Vec::new() };
        let at = |r: u32| Some((*self.ref_space.get(&r)?, self.world_data.ref_pos.get(&r)?)).map(|(s, p)| (s, [p.x, p.y, p.z]));
        let mut v: Vec<(u32, [f32; 3])> = self.patrol_starts_of(pkg, form).into_iter().filter_map(|s| at(s.start)).collect();
        v.extend(self.active_ways_out().into_iter().filter(|o| o.0 == form).flat_map(|o| o.2));
        v
    }

    /// (r628b) The driven actors whose Travel reached a load door since the last call: (form, door reference).
    pub fn take_door_crossings(&mut self) -> Vec<(u32, u32)> {
        std::mem::take(&mut self.door_crossings)
    }

    pub fn away_package(&mut self, form: u32, base: u32, cell: u32, stack: &[u32]) -> Result<(u32, Option<(i32, u32, f32)>), String> {
        self.ensure_alias_packages(stack);
        // (only its alias stack: the NPC's own lists are its owner's; an alias package is what a story stage waits on)
        let wanted: Vec<u32> = stack.iter().copied().filter(|p| self.packages.by_form.contains_key(p)).collect();
        if wanted.is_empty() {
            return Err("its alias packages aren't in packages.txt".into());
        }
        let pkg = choose_alias(&self.packages, &self.world_data, &self.stages, base, form, cell, &wanted, self.game_hour(), self.clock)
            // (r1070) this pass's table holds the alias packages only: with none of them valid now the selection goes on to a list that is
            // not here (`own_walk_package` asks it next). Build 469's log said "no package list for <base> in the export" of 77 actors,
            // 66 of whose bases have their list there: not an extractor gap
            .map_err(|e| if e.starts_with("no package list for") { "none of its alias packages applies now (its own list is asked next)".into() } else { e })?;
        if !wanted.contains(&pkg) {
            return Err("none of its alias packages applies".into());
        }
        let tmpl = self.packages.by_form.get(&pkg).map_or(0, |p| p.template);
        let loc = match self.packages.travel_inputs(pkg) {
            Some(((t, v, r), _, _)) if tmpl == TRAVEL_TEMPLATE => Some((t, v, r as f32)),
            _ if tmpl == GROUP_MOVEMENT_TEMPLATE && group_movement_walks() => group_destination(&self.packages, pkg),
            // (mq-run round 151, SK_ALIAS_ESCORT_WALKS) an alias Escort's Destination: the server's walk there, waiting for the party
            // (`alias_walks`, the walk's `wait`): MQ106DelphineEscortPlayerToKynesgrove 000A56D5 (EscortPlayerWhenNear, alias 45, 512)
            _ if tmpl == FLEE_TO_TEMPLATE && flee_to_walks() => self.packages.location_input(pkg, FLEE_TO_INPUT).map(|(t, v, r)| (t, v, r as f32)),
            _ if alias_escort_walks() => self.escort_of(pkg).map(|((t, v, r), _)| (t, v, r)),
            _ => None,
        };
        Ok((pkg, loc))
    }

    /// (mq-run round 151) An Escort package's (Destination, the distance it waits for the escorted within): its template's tree runs
    /// the Escort procedure and both inputs are there (sk-sim `escort_inputs`). None for any other package.
    pub fn escort_of(&self, pkg: u32) -> Option<((i32, u32, f32), f32)> {
        if !self.packages.with_tree(pkg, |t| t.nodes.iter().any(|n| matches!(n, sk_sim::ai::tree::Node::Procedure { name, .. } if name == "Escort"))).unwrap_or(false) {
            return None;
        }
        let ((t, v, r), wait) = self.packages.escort_inputs(pkg)?;
        Some(((t, v, r as f32), wait))
    }

    /// (mq-run round 153) Where an away actor's package with no Travel Location walks it: a Sandbox's input 00 Location (its walk-in
    /// Travel, docs/re/AI.md 1.1), (round 406) a ForceGreet's NPC Wait Location (input 08), or a Follow's Target to Follow (a reference, PTDA type 0, or the package quest's alias, type 4:
    /// returned as the Location types `walk_dest` reads, 0 and 8) with its Max Radius (input 02, default 256). None otherwise.
    pub fn hold_location(&self, pkg: u32) -> Option<(i32, u32, f32)> {
        let p = self.packages.by_form.get(&pkg)?;
        if SANDBOX_TEMPLATES.contains(&p.template) {
            return self.packages.location_input(pkg, 0).map(|(t, v, r)| (t, v, r as f32));
        }
        // (mq-run round 406) a ForceGreet package's own wait location (a package that lists none keeps the template's "near the
        // package's start": it waits where it is, and `walk_dest` resolves no such place)
        if p.template == FORCEGREET_TEMPLATE && greet_wait_walks() {
            return self.packages.location_input(pkg, FORCEGREET_WAIT_INPUT).map(|(t, v, r)| (t, v, r as f32));
        }
        if p.template != FOLLOW_TEMPLATE {
            return None;
        }
        let input = |id: u8| p.inputs.iter().find(|(i, _, _)| *i == id).map(|(_, _, v)| v.clone());
        let tgt = input(0)?;
        let mut it = tgt.strip_prefix("tgt=")?.split(',');
        let t: i32 = it.next()?.parse().ok()?;
        let v = u32::from_str_radix(it.next()?, 16).ok()?;
        let radius = input(2).and_then(|v| v.trim_start_matches('f').parse::<f32>().ok()).filter(|&r| r > 0.0).unwrap_or(256.0);
        match t {
            0 if v != 0 && v != 0x14 => Some((0, v, radius)), // (a reference; the player's follow is `alias_follows`')
            4 => Some((8, v, radius)),
            _ => None,
        }
    }

    /// (r945) Whether `pkg` is of a Patrol template.
    fn is_patrol(&self, pkg: u32) -> bool {
        self.packages.by_form.get(&pkg).is_some_and(|p| sk_sim::packages::PATROL_TEMPLATES.contains(&p.template))
    }

    /// (r945, `alias_patrol_walks_on`) An alias's Patrol for an actor no game reports, its route in another space than the story has him in:
    /// the walk to its start node, as his own list's Patrol has had since r578 (`own_walk_package`). None in the same space: he is on his
    /// route's ground, and the region that takes him there finds his node.
    fn alias_patrol_location(&self, st: &crate::story::Story, form: u32, pkg: u32) -> Option<(i32, u32, f32)> {
        if !alias_patrol_walks_on() || !self.is_patrol(pkg) {
            return None;
        }
        let PatrolStart { start, radius, .. } = *self.patrol_starts_of(pkg, form).first()?;
        let there = st.ref_place(start)?.0;
        st.ref_place(form).is_some_and(|(s, _)| s != there).then_some((0, start, radius.max(0.0)))
    }

    /// (mq-run round 153) Whether `pkg` is a Follow (template 00019B2C).
    pub fn is_follow(&self, pkg: u32) -> bool {
        self.packages.by_form.get(&pkg).is_some_and(|p| p.template == FOLLOW_TEMPLATE)
    }

    /// (`far_walks`) The package the engine runs for `form` from its own list when none of its alias packages applies, when it is a
    /// walk the server can follow away from every game: a Travel (its Place to Travel) or one of the Sandbox family (its walk-in
    /// Travel to input 00, docs/re/AI.md 1.1). None otherwise (undecidable, nothing fits, another procedure).
    pub fn own_walk_package(&mut self, form: u32, base: u32, cell: u32, stack: &[u32]) -> Option<(u32, Option<(i32, u32, f32)>)> {
        self.ensure_alias_packages(stack);
        let wanted: Vec<u32> = stack.iter().copied().filter(|p| self.packages.by_form.contains_key(p)).collect();
        let pkg = choose_alias(&self.packages, &self.world_data, &self.stages, base, form, cell, &wanted, self.game_hour(), self.clock).ok()?;
        let tmpl = self.packages.by_form.get(&pkg).map_or(0, |p| p.template);
        let loc = if tmpl == TRAVEL_TEMPLATE {
            self.packages.travel_inputs(pkg).map(|((t, v, r), _, _)| (t, v, r as f32))
        } else if SANDBOX_TEMPLATES.contains(&tmpl) {
            self.packages.location_input(pkg, 0).map(|(t, v, r)| (t, v, r as f32))
        } else if sk_sim::packages::PATROL_TEMPLATES.contains(&tmpl) && crate::interiors::patrol_other_space_on() {
            // (r578, SK_PATROL_OTHER_SPACE) a Patrol: the walk to its start node (a reference, Location type 0), as the engine's
            // virtual follower walks a low-process actor along its path (AI.md 22.1; the long catch-up hands a Patrol its start). The
            // route past the start is not walked here (where on it he is at an hour is OPEN, schedule.rs `spot`).
            patrol_start(&self.packages, &self.world_data, pkg, form).map(|(start, radius, _)| (0, start, radius.max(0.0)))
        } else {
            None
        };
        loc.map(|l| (pkg, Some(l)))
    }

    /// `away_package`'s outcome for `form` this second: `pkg` is its package, `arrived` whether its Travel has reached its Location by
    /// the owner's report. The package's End is told once per run (a new package starts a new run): Story::package_event runs its
    /// fragment (MQ104 48: Irileth's MQ104IrilethToFortExterior end, PF_MQ104IrilethToFortExterio_0005C9EB).
    /// A package's pace away from the sim (units a second): its preferred speed (PKDT byte 6 with flag 0x2000) as the engine moves it
    /// (scenes.rs `package_pace`), else NPC_Default_MT's walk.
    /// Each alias Travel the server walks now (`alias_walks`, not yet at its end): (actor, where it began, its destination, 0..1).
    pub fn alias_walks_now(&self, now: f64) -> Vec<(u32, (u32, [f32; 3]), u32, f32)> {
        self.alias_walks
            .iter()
            .filter(|(_, w)| !w.done)
            .map(|(&f, w)| {
                if w.wait > 0.0 {
                    return (f, w.at, w.dest, 0.0); // (an Escort's walk: where it has the actor now)
                }
                let frac = if w.done_at > w.started { ((now - w.started) / (w.done_at - w.started)).clamp(0.0, 1.0) } else { 1.0 };
                (f, w.from, w.dest, frac as f32)
            })
            .collect()
    }

    /// (mq-run round 144) Whether the server walks `form` on one of its alias packages now or walked it to its end (`alias_walks`): no
    /// game reports the actor, so the package's End is the server's (main.rs `stage_verdict` refuses a game's report of its stage).
    pub fn walks_alias(&self, form: u32) -> Option<u32> {
        self.alias_walks.get(&form).map(|w| w.pkg)
    }

    /// (mq-run round 144) Whether `alias_follows` has placed `form` beside the party (it follows the player on the server).
    pub fn follows_alias(&self, form: u32) -> bool {
        self.away_why.range((form, String::new())..(form + 1, String::new())).any(|(_, k)| k.starts_with("follow "))
    }

    /// (mq-run round 151) The actors on an alias Escort the server walks now (`escort_step`): the followers' rule leaves them to it
    /// (forcegreet.rs `place_followers`).
    pub fn escort_walkers(&self) -> std::collections::BTreeSet<u32> {
        // (arrived too: while its package applies the escort stands at its Destination, not beside the party)
        self.alias_walks.iter().filter(|(_, w)| w.wait > 0.0).map(|(&f, _)| f).collect()
    }

    /// (mq-run round 169) The actors the followers' rule (forcegreet.rs `place_followers`) leaves alone for the region's sake: the
    /// escort walkers, and (SK_SCENE_HOLD) the actors the region's sim runs a scene's package on (`held_by_scenes`' sim part; the
    /// story's part `place_followers` reads itself).
    pub fn not_followed(&self) -> std::collections::BTreeSet<u32> {
        let mut v = self.escort_walkers();
        if scene_hold_on() {
            v.extend(self.scene_held.keys().copied());
        }
        v
    }

    /// (round 144) Whether the server moves `form` itself: an alias walk or a follow (`alias_walks`, `alias_follows`).
    pub fn moves_alias(&self, form: u32) -> bool {
        self.alias_walks.contains_key(&form) || self.follows_alias(form)
    }

    /// (mq-run round 260) The package the engine runs for `form` now (its alias stack first, then its own list: the engine's selection,
    /// `choose_alias`, over the server's data at its `cell`) and that package's procedure (`procedure_name`). Err: undecidable now (a
    /// condition reads what the server does not know) or no package fits. Any actor, driven or not: the story actors' capability test.
    pub fn procedure_of(&mut self, form: u32, base: u32, cell: u32, stack: &[u32]) -> Result<(u32, String), String> {
        self.prepare_procedure(base, stack)?;
        let wanted: Vec<u32> = stack.iter().copied().filter(|p| self.packages.by_form.contains_key(p)).collect();
        let pkg = choose_alias(&self.packages, &self.world_data, &self.stages, base, form, cell, &wanted, self.game_hour(), self.clock)?;
        let mut name = self.procedure_name(pkg);
        if name == "ForceGreet" && crate::forcegreet::greet_fallback_on() {
            // (r852) what a region runs of a greeting package: its own fallback (none: a greeting alone, as before)
            name = self.greet_fallback(pkg).unwrap_or(name);
        }
        // (round 369) a Patrol whose route this region cannot place (a node outside it) is not one its runner runs
        // (r611) the story actors' index places nothing (no positions, no cell): there the route is judged by the export's records
        if name == "Patrol" && crate::interiors::patrol_leaf_on() {
            if self.route_index {
                if let Err(why) = self.patrol_route_in_export(pkg, form) {
                    return Err(format!("its Patrol {pkg:08X}'s route is not in the export ({why})"));
                }
            } else if self.patrol_specs(pkg, form).is_empty() {
                return Err(format!("its Patrol {pkg:08X}'s route cannot be placed in this region (no start reference, or a node outside it)"));
            }
        }
        // (r640) the tree the runner will run, not only its first name: every leaf it may reach is one the runner has, and every
        // condition on the way is one the server decides; else the actor stays its game's, the node and the reason said
        let by_name = crate::interiors::region_runs(&Ok(name.clone()), true).is_ok();
        if crate::interiors::handover_tree_on() && by_name {
            self.tree_runs(pkg, form)?;
        } else if crate::interiors::handover_tree_on() && sandbox_anywhere_on() {
            // (r849) its first procedure is one the runner lacks, but this actor's tree may never reach it (the default package's Follow nodes
            // need a linked reference): then the procedure it runs is the first it reaches
            match self.tree_runs(pkg, form) {
                Ok(reached) if !reached.is_empty() => {
                    let first = self.packages.with_tree(pkg, |t| reached.iter().find_map(|&n| if let Some(sk_sim::ai::tree::Node::Procedure { name, .. }) = t.nodes.get(n) { Some(name.clone()) } else { None })).flatten();
                    return Ok((pkg, first.unwrap_or(name)));
                }
                _ => {}
            }
        }
        Ok((pkg, name))
    }

    /// (r852) Tests: every node of `pkg`'s tree whose conditions no one decides for `form` now (not the story's facts, not the runner as it
    /// runs, not the greeting's): the node and what is not known.
    pub fn undecided_nodes(&self, pkg: u32, form: u32) -> Vec<(usize, String)> {
        let Some(tree) = self.packages.tree(pkg) else { return Vec::new() };
        let (live, greeting) = (live_nodes(&tree), self.greeting_nodes(&tree, form));
        self.node_verdicts(&tree, pkg, form).into_iter().filter(|(n, _)| !live.contains_key(n) && !greeting.contains(n)).filter_map(|(n, v)| Some((n, v.err()?))).collect()
    }

    /// (r852) The first procedure of a greeting package's tree outside its greeting (`greet_sequence_nodes`).
    fn greet_fallback(&self, pkg: u32) -> Option<String> {
        self.packages.with_tree(pkg, |t| {
            let greeting = greet_sequence_nodes(t);
            t.nodes.iter().enumerate().filter(|(i, _)| !greeting.contains(i)).find_map(|(_, n)| if let sk_sim::ai::tree::Node::Procedure { name, .. } = n { Some(name.clone()) } else { None })
        })?
    }

    /// (r640) The hand-over's walk of `pkg`'s tree (sk-sim tree.rs `Tree::reach`) for `form`: Ok when every leaf the runner may reach
    /// is one it runs (runner.rs `run`'s leaves with the server's switches: `tree_leaf`) and every condition on the way is decided from
    /// the server's data (`node_verdicts`, as `package_spec` gives the runner). Templates other code runs (Travel: the decompiled
    /// Travel; Sandbox*: the sandbox procedure, AI.md 1-16) are not walked. Err: "its tree ... reaches node N (Name), ..." (r636's
    /// finding: Riverwood's guard 0001B743 taken by his first procedure's name, Guard, and left standing: no node of his ran).
    pub fn tree_runs(&self, pkg: u32, form: u32) -> Result<Vec<usize>, String> {
        let template = self.packages.template_name(pkg);
        if template == "Travel" || template.starts_with("Sandbox") {
            return Ok(Vec::new());
        }
        let Some(tree) = self.packages.tree(pkg) else { return Ok(Vec::new()) }; // (package_spec refuses it: not the walk's to judge)
        let verdicts = self.node_verdicts(&tree, pkg, form);
        // (r850: a Patrol leaf by the input its start is: a tree may have several)
        let start = |n: usize| match &tree.nodes[n] {
            sk_sim::ai::tree::Node::Procedure { params, .. } => params.first().copied(),
            _ => None,
        };
        let sandboxes = self.tree_sandboxes(&tree, pkg, form); // (r849)
        let leaf = |n: usize, name: &str| match sandboxes.get(&n) {
            Some(s) => s.as_ref().map(|_| ()).map_err(|e| e.clone()),
            None => self.tree_leaf(name, start(n), pkg, form),
        };
        // (r716) a node the runner judges as it runs (GetWithinPackageLocation) may run or not: every leaf it may reach must be the runner's
        let mut live = live_nodes(&tree);
        live.extend(self.mixed_live(&tree, pkg, form)); // (r851)
        let greeting = self.greeting_nodes(&tree, form); // (r792: the forced greets', never judged live here)
        live.retain(|n, _| !greeting.contains(n));
        tree.reach_live(&|n| verdicts.get(&n).cloned(), &|n| live.contains_key(&n), &leaf).map_err(|(n, why)| {
            let name = match &tree.nodes[n] {
                sk_sim::ai::tree::Node::Procedure { name, .. } => name.clone(),
                _ => "a branch".into(),
            };
            format!("its tree (package {pkg:08X}, {template}) reaches node {n} ({name}): {why}")
        })
    }

    /// (r640) Does runner.rs have a leaf for procedure `name` (its `run`'s match with the server's switches)? Err: why not (it stands).
    /// (r722: the name's part is `runner_has_leaf`; a Patrol also needs its route placed here.)
    fn tree_leaf(&self, name: &str, start: Option<u8>, pkg: u32, form: u32) -> Result<(), String> {
        runner_has_leaf(name)?;
        if name == "Patrol" {
            let s = self.patrol_starts_of(pkg, form).into_iter().find(|s| !crate::interiors::patrol_leaf_inputs_on() || Some(s.input) == start);
            let placed = s.is_some_and(|s| if self.route_index { self.route_in_export(&s).is_ok() } else { self.patrol_spec(&s).is_some() });
            if !placed {
                return Err("its Patrol's route isn't placed by the server: the NPC would stand".into());
            }
        }
        Ok(())
    }

    /// (mq-run round 264) `procedure_of`'s first half: `base`'s own package list and the alias stack's packages parsed, so the
    /// script variables their conditions name are known (`vm_var_wants`) before the story is asked for them (`set_vm_vars`).
    pub fn prepare_procedure(&mut self, base: u32, stack: &[u32]) -> Result<(), String> {
        let Some(text) = self.packages_text.clone() else { return Err("no package export on this machine (packages.txt)".into()) };
        if !self.packages.lists.contains_key(&base) {
            if crate::interiors::background_builds_on() && sk_sim::nav::store::ready_off_tick_on() {
                sk_sim::packages::parsed(&text).add_to(&mut self.packages, &[base], &[]); // (r948, SK_READY_OFF_TICK)
            } else {
                let more = base_packages(&text, &[base]);
                self.packages.merge(more);
            }
            self.packages.lists.entry(base).or_default();
        }
        self.ensure_alias_packages(stack); // (r757: and every package's condition forms, `add_cond_forms`)
        Ok(())
    }

    /// (r763) The packages the selection may pick for `base` from its own lists, in order (tests: the lists `prepare_procedure` read).
    pub fn packages_selectable(&self, base: u32) -> Vec<u32> {
        self.packages.selectable(base).collect()
    }

    /// (mq-run round 264) The world facts the region's conditions read (tests).
    pub fn world_data_ref(&self) -> &WorldData {
        &self.world_data
    }

    /// (mq-run round 264) The story's cells for references and the party's (worlddata `cells_now`, `party_cells`), read by the conditions.
    pub fn set_cells_now(&mut self, cells: BTreeMap<u32, u32>, party: Vec<u32>) {
        self.world_data.party_cells = Some(party);
        self.world_data.cells_now = Some(cells);
    }

    /// (mq-run round 264) Every form the conditions of `stack`'s packages and `base`'s own list name (a run-on reference, the
    /// parameters): the references among them are the ones whose cells the conditions may read (GetInCell, GetInCurrentLoc ...).
    pub fn condition_refs(&self, stack: &[u32], base: u32) -> Vec<u32> {
        let own: Vec<u32> = self.packages.selectable(base).collect();
        let mut v: Vec<u32> = stack
            .iter()
            .chain(own.iter())
            .filter_map(|p| self.packages.by_form.get(p))
            .flat_map(|p| p.conds.iter().flat_map(|c| [c.reference, c.p1, c.p2]))
            .filter(|f| *f != 0)
            .collect();
        v.sort_unstable();
        v.dedup();
        v
    }

    /// (r849) The package data this region reads.
    pub fn packages(&self) -> &Packages {
        &self.packages
    }

    /// (mq-run round 260) A package's procedure: the first procedure of its template's tree that is not the walk-in Travel or a door
    /// step (docs/re/AI.md 1.1: Sandbox, Eat, Sleep are `Sequence[ Travel, UnlockDoors, <its own> ]`), else its Travel, else (no tree in
    /// the export) the template's name.
    pub fn procedure_name(&self, pkg: u32) -> String {
        let procs: Vec<String> = self
            .packages
            .with_tree(pkg, |t| t.nodes.iter().filter_map(|n| if let sk_sim::ai::tree::Node::Procedure { name, .. } = n { Some(name.clone()) } else { None }).collect())
            .unwrap_or_default();
        procs.iter().find(|p| !matches!(p.as_str(), "Travel" | "UnlockDoors" | "LockDoors")).or(procs.first()).cloned().unwrap_or_else(|| self.packages.template_name(pkg))
    }

    /// (bench irileth-walk-end, SK_PACKAGE_PACE) The speed byte a package's Travel goes at, where it names one. None too for a package with a
    /// Follow, an Escort or a Flee: their speeds are their own rules' (docs/re/AI.md 25.1, 25.2, 25.3), which run beside the region's 220.
    /// STAND-IN: nor for one with a Patrol, whose package's speed is the engine's too: r852_a_day's proofs of older switches walk patrols at 220.
    fn travel_speed(&self, pkg: u32) -> Option<u8> {
        let speed = self.packages.by_form.get(&pkg).filter(|p| p.flags & 0x2000 != 0)?.speed?;
        let own = |t: &sk_sim::ai::tree::Tree| t.nodes.iter().any(|n| matches!(n, sk_sim::ai::tree::Node::Procedure { name, .. } if matches!(name.as_str(), "Follow" | "FollowTo" | "Escort" | "Flee" | "Patrol")));
        (!self.packages.with_tree(pkg, own).unwrap_or(false)).then_some(speed)
    }

    /// (r1137, SK_ESCORT_ALONE_PACE) The speed byte an Escort's package names, for its Travel branch (`AiBrain::travels_alone`).
    fn escort_speed(&self, pkg: u32) -> Option<u8> {
        let speed = self.packages.by_form.get(&pkg).filter(|p| p.flags & 0x2000 != 0)?.speed?;
        let escort = |t: &sk_sim::ai::tree::Tree| t.nodes.iter().any(|n| matches!(n, sk_sim::ai::tree::Node::Procedure { name, .. } if name.as_str() == "Escort"));
        self.packages.with_tree(pkg, escort).unwrap_or(false).then_some(speed)
    }

    /// (bench irileth-walk-end, walkbody.rs) What this region has `form`'s body doing, for the story's walk of it.
    pub fn walk_body(&self, form: u32) -> Option<crate::walkbody::Body> {
        let id = self.driven.get(&form)?;
        let e = self.state.entities.get(id).filter(|e| e.kind == Kind::Npc)?;
        Some(crate::walkbody::Body { at: (self.cell, [e.pos.x, e.pos.y, e.pos.z]), pkg: self.active.get(id).copied().unwrap_or(0), done: self.ai.package_done(*id), held: self.hold.contains(&form) })
    }

    /// (bench irileth-walk-end) The story actors on a walk now that a region may have the body of (`walk_bodies` is asked for these).
    pub fn walkers(&self) -> Vec<u32> {
        self.alias_walks.iter().filter(|(_, w)| !w.done && w.wait <= 0.0).map(|(&f, _)| f).collect()
    }

    /// (bench irileth-walk-end) Each pass: the story has every walker whose walk is its body's where that body is (`place`: where its region
    /// has it). A place the story gave one itself since (a script's MoveTo) wins: the walk starts again from there and its region must let
    /// it go (`take_let_go`). The log.
    pub fn sync_walk_bodies(&mut self, st: &mut crate::story::Story, place: impl Fn(u32) -> Option<(u32, [f32; 3])>) -> Vec<String> {
        let mut log = Vec::new();
        for form in self.by_body.iter().filter(|(_, t)| !t.gave_up).map(|(&f, _)| f).collect::<Vec<_>>() {
            let Some(at) = place(form) else { continue };
            if self.by_body.get(&form).is_some_and(|t| t.moved_by_story(st.ref_place(form), at)) {
                self.by_body.remove(&form);
                let w = self.alias_walks.remove(&form);
                self.body_let_go.insert(form);
                log.push(moved_mid_walk(form, w.map_or(0, |w| w.pkg)));
                continue;
            }
            body_place(self, st, form, at);
        }
        log
    }

    /// (bench irileth-walk-end) The actors an interior or alias region must let go now: the story has them elsewhere (told once).
    pub fn take_let_go(&mut self) -> Vec<u32> {
        std::mem::take(&mut self.body_let_go).into_iter().collect()
    }

    /// (r1101) Are there any for `take_let_go`?
    pub fn any_let_go(&self) -> bool {
        !self.body_let_go.is_empty()
    }

    /// (r1101) `walk_gave_up`'s actors: no region is offered them, so the story actors hold them wherever a game may show them.
    pub fn gave_up_walkers(&self) -> impl Iterator<Item = u32> + '_ {
        self.by_body.iter().filter(|(_, t)| t.gave_up).map(|(&f, _)| f)
    }

    /// (bench irileth-walk-end) Is `form` on a walk whose body would not come? Its walk is the story's to its end: no region is offered it.
    pub fn walk_gave_up(&self, form: u32) -> bool {
        self.by_body.get(&form).is_some_and(|t| t.gave_up)
    }

    /// (bench irileth-walk-end, SK_WALK_BY_BODY) Where `form`, on a walk by the story's clock, is on its way now: where a region takes it, and
    /// not at the walk's start, where the story's place for it stays until the walk ends. None: no such walk, or the way is not known.
    pub fn walk_point_now(&self, st: &crate::story::Story, form: u32, now: f64) -> Option<(u32, [f32; 3])> {
        let w = self.alias_walks.get(&form).filter(|w| crate::walkbody::on() && !w.done && w.wait <= 0.0 && w.done_at.is_finite())?;
        if st.ref_place(form).is_none_or(|(s, p)| s != w.from.0 || dist3(&p, &w.from.1) > CUT_WALK_MOVED) {
            return None; // (moved since: where the story has it)
        }
        let frac = ((now - w.started) / (w.done_at - w.started).max(1e-3)).clamp(0.0, 1.0) as f32;
        let to = st.model().walk_to(form, w.dest).filter(|_| w.dest != 0).unwrap_or(w.to); // (r1123)
        crate::storyactors::cut_place(st, form, w.from, to, frac)
    }

    pub fn package_pace(&self, package: u32) -> f32 {
        match self.packages.by_form.get(&package).and_then(|p| if p.flags & 0x2000 != 0 { p.speed } else { None }) {
            Some(s) => crate::papyrus::scenes::package_pace(s),
            None => crate::papyrus::scenes::WALK,
        }
    }

    pub fn note_away_package(&mut self, form: u32, pkg: u32, arrived: bool) {
        use crate::papyrus::model::PackageWhen;
        let prev = self.away_runs.insert(form, (pkg, arrived));
        match prev {
            Some((p, done)) if p == pkg => {
                if arrived && !done {
                    self.package_events.push((form, pkg, PackageWhen::End));
                } else if done {
                    self.away_runs.insert(form, (pkg, true)); // (ended: told once, until a new package)
                }
            }
            _ => {
                if let Some((p, false)) = prev {
                    self.package_events.push((form, p, PackageWhen::Change));
                }
                self.package_events.push((form, pkg, PackageWhen::Begin));
                if arrived {
                    self.package_events.push((form, pkg, PackageWhen::End));
                }
            }
        }
    }

    /// (coordinator, 12-25, class AT; norun.rs `SK_REGION_LET_GO_WALKS`) The away look is due at the next ask, whatever the sim second: a
    /// region just let go of an actor the story's own walks may take (main.rs `tick_interiors_live`).
    pub fn away_asap(&mut self) {
        self.away_tick = 0;
    }

    /// Once a sim second: whether the away NPCs' packages are due a look (`away_package`).
    pub fn away_due(&mut self) -> bool {
        if self.state.tick < self.away_tick + TICK_HZ as Tick && self.away_tick != 0 {
            return false;
        }
        self.away_tick = self.state.tick.max(1);
        true
    }

    /// The driven NPCs whose current package has just completed (brain `package_done`): its End, once per run of the package.
    fn note_package_ends(&mut self) {
        use crate::papyrus::model::PackageWhen;
        let done: Vec<(u32, EntityId, u32)> = self
            .driven
            .iter()
            .filter_map(|(&f, &id)| self.active.get(&id).map(|&p| (f, id, p)))
            .filter(|(_, id, _)| !self.package_ended.contains(id) && self.ai.package_done(*id) == Some(true))
            .collect();
        for (form, id, pkg) in done {
            self.package_ended.insert(id);
            self.package_events.push((form, pkg, PackageWhen::End));
        }
    }

    /// (r817, 12-17) Has the region run no tick yet? (Its host clock, `ticks`, is still at 0: a region built while the server runs
    /// has its whole uptime due at its first `advance`.)
    pub fn clock_unstarted(&self) -> bool {
        self.ticks == 0 && !self.clock_set
    }

    /// (r817, 12-17, interiors.rs `SK_REGION_CLOCK_NOW`) Start a region that has run no tick yet at `elapsed` (seconds on the server's
    /// clock, `advance`'s): its next `advance` runs the one tick due now, not every tick since the server started (Helgen Keep opened
    /// 149 s into a run replayed 149 s of its NPCs in 75 catch-up passes of 108 ticks, r815; a Realm region opened after hours would
    /// replay hours). Only the host's count moves: the sim's own clock (`state.tick`: its cadences, the AI's clock) starts at 0 at
    /// the build as before, so the actors start where the build placed them and their packages run from there, in real time, as a
    /// streamed exterior's region runs from its start (streamnpcs.rs `now - r.started`); the batches stay stamped on the server's
    /// clock. -> the ticks not replayed (None: the region has run a tick already, its clock is its own).
    pub fn start_clock_at(&mut self, elapsed: f64) -> Option<Tick> {
        if !self.clock_unstarted() {
            return None;
        }
        let due = (elapsed * TICK_HZ as f64) as Tick;
        self.ticks = due.saturating_sub(1);
        self.clock_set = true;
        Some(self.ticks)
    }

    /// Run the ticks due by `elapsed` seconds since the server started.
    /// (Each tick's NPC batch is stamped with that tick's own time, `batch_stamp`: a catch-up call runs many ticks.)
    pub fn advance(&mut self, elapsed: f64, out: &mut Vec<Out>) {
        let due = (elapsed * TICK_HZ as f64) as Tick;
        // catch up, at most two seconds per call (a stalled server doesn't spiral), never dropping ticks: the games
        // estimate the server's tick from the wall clock, and a sim that fell behind it for good stamped their inputs
        // ever further ahead (two uses of a door in one moment landed a busy window apart, under load)
        let mut n = 0;
        while self.ticks < due && n < 108 {
            n += 1;
            self.tick(elapsed, out);
        }
    }

    fn tick(&mut self, elapsed: f64, out: &mut Vec<Out>) {
        let t = self.state.tick;
        if !self.held_blows.is_empty() {
            self.expire_blows(out);
        }
        if t % 3 == 0 {
            // players' poses at 18 Hz, in player order
            let places: Vec<(EntityId, [f32; 3])> = self.players.iter().filter_map(|(p, &e)| self.poses.get(p).filter(|(sp, _)| *sp == self.cell).map(|(_, pos)| (e, *pos))).collect();
            for (entity, pos) in places {
                // A game's report places its player when the report moved (PLACE_MOVE), or when the sim's player is far
                // from it (PLACE_DRIFT). Not on every difference: the character controller settles a placed capsule onto
                // the server's floor (a report a little in the floor is lifted out), and placing the same report again
                // every 3 ticks made a standing player creep ~1.3 units a tick forever (it re-woke a corpse at its
                // feet every rest, and the games ended on different corpse poses: simbody).
                let cur = self.state.entities.get(&entity).map(|e| e.pos);
                let moved = self.placed.get(&entity).is_none_or(|p| dist3(p, &pos) > PLACE_MOVE);
                let far = cur.is_some_and(|c| dist3(&[c.x, c.y, c.z], &pos) > PLACE_DRIFT);
                if cur.is_some_and(|c| c.x != pos[0] || c.y != pos[1] || c.z != pos[2]) && (moved || far) {
                    self.placed.insert(entity, pos);
                    let yaw = self.state.entities[&entity].yaw;
                    let i = self.stamp_server(InputKind::Place { entity, pos: Vec3::new(pos[0], pos[1], pos[2]), yaw });
                    self.relay(out, &i, 0, 0);
                }
            }
        }
        if t % 54 == 0 {
            self.decide_packages(out);
        }
        if t % 3 == 0 {
            // the procedures' decisions (18 Hz, the sim's AI cadence)
            let real = t as f32 / TICK_HZ as f32;
            // the game clock: the world clock's hour when the server has one; else a session clock from 10:00 at the
            // engine's timescale 20 (fTimeScale; the game's own start time isn't known to the server without it)
            let hour = self.hour.map_or(10.0 + real * 20.0 / 3600.0, |h| h as f32);
            let clock = Clock { hour: hour.rem_euclid(24.0), day: 3 + (10.0 + real * 20.0 / 3600.0) as u32 / 24, real };
            let (ai, state, region, world, wd, dd, bases) = (&mut self.ai, &self.state, &self.region, &mut self.world, &self.world_data, &self.detect_data, &self.bases);
            let mut detect = |npc: EntityId, player: EntityId| detect(state, world.as_mut(), wd, dd, bases, npc, player);
            let mut decisions = ai.tick_with(state, region, clock, &mut detect);
            ai.set_door_shut(sim_door_shut());
            decisions.extend(ai.travel_tick(state, region, self.nav.as_ref(), world.probe()));
            // a fighting NPC is the combat runtime's: its package's moves wait until the fight is over
            let combat = &self.combat;
            decisions.retain(|k| combat.target(k.entity()).is_none());
            let own_pace = crate::walkbody::package_pace_on();
            for mut k in decisions {
                // (bench irileth-walk-end, SK_PACKAGE_PACE) a Travel's step at its package's own speed, where that has one
                if let (true, InputKind::Activity { entity, kind: kind @ aibrain::KIND_TRAVEL, .. }) = (own_pace, &mut k) {
                    let alone = crate::walkbody::escort_alone_pace_on() && self.ai.travels_alone(*entity);
                    if let Some(s) = self.active.get(entity).and_then(|&p| self.travel_speed(p).or_else(|| self.escort_speed(p).filter(|_| alone))) {
                        *kind = aibrain::travel_kind_at(*kind, s);
                    }
                }
                // (r628b) a Travel at a load door (brain.rs: kind 255 with the door as its target): the caller crosses it
                if let InputKind::Activity { entity, kind: 255, target, .. } = &k {
                    if *target != 0 {
                        let form = self.state.entities.get(entity).map_or(0, |x| x.form);
                        self.door_crossings.push((form, *target));
                    }
                }
                let i = self.stamp_server(k);
                self.relay(out, &i, 0, 0);
            }
            for (e, note) in self.ai.take_notes() {
                let form = self.state.entities.get(&e).map_or(0, |x| x.form);
                println!("sim: {form:08X}: {note}");
            }
        }
        let secs = t as f64 / TICK_HZ as f64;
        // games in the region: said hello and their pose stream is in this cell (a game still elsewhere, loading or in
        // another cell, isn't there to see what happens here: the 2026-11-03 knock fired before anyone was in the inn)
        let here = self.players.keys().filter(|p| self.poses.get(p).is_some_and(|(sp, _)| *sp == self.cell)).count();
        for n in 1..=here {
            self.reached.entry(n).or_insert(secs);
        }
        // a game that left before the steps waiting on n games came (a hung game killed and relaunched): those steps wait for n
        // again, from when the n are back. batch-1122-1754 sim-ragdoll-knock (main 423b17e6): Bjorn and Freya hung after
        // melee-orgnar and were relaunched; the knock fired 30 s after their first hellos, with only the host in, before the
        // scene's window: no game's check saw it
        let waits = |n: usize| self.releases.iter().any(|r| r.2 == n) || self.knocks.iter().any(|k| k.2 == n) || self.strikes.iter().any(|k| k.2 == n);
        let gone: Vec<usize> = self.reached.keys().copied().filter(|n| *n > here && waits(*n)).collect();
        for n in gone {
            self.reached.remove(&n);
            println!("sim: {here} game(s) in the region, below the {n} the scene's steps wait for: their clock starts again when {n} are in");
        }
        let reached = &self.reached;
        let due_at = |at: f64, games: usize| if games == 0 { Some(at) } else { reached.get(&games).map(|t0| t0 + at) };
        let freed: Vec<u32> = self.releases.iter().filter(|(at, _, g)| due_at(*at, *g).is_some_and(|t| t <= secs)).map(|(_, f, _)| *f).collect();
        self.releases.retain(|(at, _, g)| !due_at(*at, *g).is_some_and(|t| t <= secs));
        for form in freed {
            self.hold.remove(&form);
            if let Some(id) = self.driven.get(&form) {
                self.active.remove(id);   // (the schedule puts it back on its package, run this time)
            }
        }
        let due: Vec<(u32, f32, f32)> = self.knocks.iter().filter(|(at, _, g, _, _)| due_at(*at, *g).is_some_and(|t| t <= secs)).map(|(_, f, _, from, force)| (*f, *from, *force)).collect();
        self.knocks.retain(|(at, _, g, _, _)| !due_at(*at, *g).is_some_and(|t| t <= secs));
        let strikes_due: Vec<(u32, u32, Option<f32>)> = self.strikes.iter().filter(|(at, _, g, _, _)| due_at(*at, *g).is_some_and(|t| t <= secs)).map(|(_, f, _, k, b)| (*f, *k, *b)).collect();
        self.strikes.retain(|(at, _, g, _, _)| !due_at(*at, *g).is_some_and(|t| t <= secs));
        for (form, from, force) in due {
            if let Some(&entity) = self.driven.get(&form) {
                // PushActorAway(akActor, force) from a point 100 units (a metre and a half) from it at bearing `from` (docs/re/RAGDOLL.md 2)
                let at = self.state.entities.get(&entity).map_or(Vec3::ZERO, |e| e.pos);
                let i = self.stamp_server(ragdoll::op::Knock { entity, from: knock_pusher(at, from), magnitude: force }.into());
                self.relay(out, &i, 0, 0);
                println!("sim: {form:08X} knocked down (--sim-knock) at ({:.0}, {:.0}, {:.0}), pushed from {from:.0} deg with force {force}", at.x, at.y, at.z);
            }
        }
        for (form, k, b) in strikes_due {
            self.play_strike(out, form, k, b);
        }
        for (who, preset) in self.fighters.clone() {
            let Some(stats) = sk_sim::combat::presets::preset(&preset) else { continue };
            let ids: Vec<EntityId> = if who == "player" {
                self.players.values().copied().collect()
            } else {
                u32::from_str_radix(who.trim_start_matches("0x"), 16).ok().and_then(|f| self.driven.get(&f).copied()).into_iter().collect()
            };
            for entity in ids {
                if self.state.entities.contains_key(&entity) && self.armed.insert(entity) {
                    let i = self.stamp_server(combat::op::Fighter { entity, stats: Box::new(stats) }.into());
                    self.relay(out, &i, 0, 0);
                    // an NPC held for another system's test (--sim-hold) stays out of combat, unless --sim-fight names it
                    let form = self.state.entities[&entity].form;
                    if who != "player" && (!self.hold.contains(&form) || self.fight.contains(&form)) {
                        self.combat.enlist(entity);
                    }
                }
            }
        }
        self.sync_kept(out);
        let due: Vec<u32> = self.tosses.iter().filter(|(at, _)| *at <= secs).map(|(_, f)| *f).collect();
        self.tosses.retain(|(at, _)| *at > secs);
        for form in due {
            // a loose item tossed across the inn's open west end (the golden inn-ragdoll scene's floor)
            let entity = 3000 + self.tossed;
            self.tossed += 1;
            let i = self.stamp_server(ragdoll::op::Toss { entity, form, pos: Vec3::new(-950.0, -40.0 + 30.0 * self.tossed as f32, 120.0), vel: Vec3::new(120.0, 0.0, 80.0) }.into());
            self.relay(out, &i, 0, 0);
        }
        // the NPCs' combat decisions (its own cadence: AI_EVERY ticks), stamped the reaction lead ahead (0: this tick, like the
        // procedures') and relayed now, so every game has them before its sim reaches their tick (round 451)
        let lead = self.react_lead();
        self.combat.set_lead(lead);
        let fights = self.combat.decide_all(&self.state, self.world.as_mut(), self.nav.as_ref());
        for k in fights {
            // (SK_SIM_COMBAT_LOG, 11-04, 1b1efe54: the combat runtime's first cut; a log switch, default off: the moves logged too)
            if !matches!(k, InputKind::Move { .. }) || std::env::var("SK_SIM_COMBAT_LOG").is_ok() {
                println!("sim: combat decides {k:?} at {t} for {}", t + lead);
            }
            let i = self.stamp_server_ahead(k, lead);
            self.relay(out, &i, 0, 0);
        }
        let these: Vec<Input> = self.pending.range((t, 0)..(t + 1, 0)).map(|(_, i)| i.clone()).collect();
        let mut events = Vec::new();
        if (t + 1) % 3 == 0 {
            // (r1086, SK_PLACE_AT_STAMP) the step a batch follows: where its NPCs are before it
            let (ents, cell) = (&self.state.entities, self.cell);
            let at = self.driven.values().filter_map(|id| ents.get(id)).map(|e| (e.form, cell, [e.pos.x, e.pos.y, e.pos.z], e.yaw));
            self.at_stamp.note(batch_secs(elapsed, self.ticks), at);
        }
        step(&mut self.state, self.world.as_mut(), self.brain.as_mut(), &these, &mut events);
        // (r534) a move the world refused over a void (phys.rs `VOID_DEPTH`): a hole in the region's collision data, named once an actor
        // and counted (`void_holds`: the census pins it at 0); the actor stays where it last stood, the server's still
        for (id, at) in self.world.void_holds() {
            let form = self.state.entities.get(&id).map_or(id as u32, |e| e.form);
            self.void_holds.push(form);
            println!("sim: {form:08X}: held at ({:.0}, {:.0}, {:.0}): no ground under its next step in the region's collision (a hole in the data: the void hold, not a fall)", at.x, at.y, at.z);
        }
        self.guard_story_npcs(out);
        self.combat.on_events(&self.state, &events);
        // (a kept story NPC's lethal blow was a knock-down in the sim itself: its fight is over, as fights.rs keep_down's)
        for e in &events {
            if let Some(r) = e.kind.get::<ragdoll::ev::Ragdoll>().filter(|r| r.knocked && self.story_guard.is_protected(r.entity)) {
                if self.combat.target(r.entity).is_some() && self.state.entities.get(&r.entity).is_some_and(|e| e.health <= self.state.ext.combat.fighters.get(&r.entity).map_or(0.0, |f| f.stats.health * sk_sim::combat::KEPT_HEALTH + 1.0)) {
                    self.combat.disengage(r.entity);
                }
            }
        }
        for &id in &self.armed {
            if self.state.entities.get(&id).is_none_or(|e| e.kind != Kind::Npc) {
                continue;
            }
            let now = (self.combat.target(id), self.combat.fleeing(id));
            if self.combat_seen.get(&id) != Some(&now) {
                let form = self.state.entities[&id].form;
                match now {
                    (Some(t), false) => println!("sim: combat {form:08X} fights {t}"),
                    (Some(t), true) => println!("sim: combat {form:08X} flees {t}"),
                    (None, _) => println!("sim: combat {form:08X} is out of the fight"),
                }
                self.combat_seen.insert(id, now);
            }
        }
        for e in &events {
            if let Some(&combat::ev::Hit { by, target, damage, health, kind, blocked, stagger }) = e.kind.get::<combat::ev::Hit>() {
                // (round 39: what the review's captions name: the attack, the stagger and the side it came from, `facing N here` in the
                // strike line's sense: his heading less the blow's bearing, 0 from behind, 180 from his front)
                let side = match (self.state.entities.get(&by), self.state.entities.get(&target)) {
                    (Some(a), Some(t)) => {
                        let bearing = (t.pos.x - a.pos.x).atan2(t.pos.y - a.pos.y);
                        format!(" (facing {:.0} here)", (t.yaw - bearing).to_degrees().rem_euclid(360.0))
                    }
                    _ => String::new(),
                };
                let what = ["light", "power", "bash", "power bash"].get(kind as usize).copied().unwrap_or("spell");
                println!("sim: combat hit {by} -> {target} {damage:.2} (health {health:.2}) at {} [{what}{}{}]{side}", e.tick, if blocked { ", blocked" } else { "" }, if stagger > 0.0 { format!(", stagger {stagger:.2}") } else { String::new() });
            } else if let Some(&combat::ev::Death { entity, by }) = e.kind.get::<combat::ev::Death>() {
                println!("sim: combat death {entity} by {by} at {}", e.tick);
            } else if let Some(&combat::ev::Miss { by, target }) = e.kind.get::<combat::ev::Miss>() {
                println!("sim: combat miss {by} -> {target} at {}", e.tick);
            } else if let EventKind::Refused { client, why, .. } = &e.kind {
                if *client != 0 {
                    println!("sim: refused client {client}: {why:?} at {}", e.tick);
                }
            }
        }
        self.pending.retain(|&(it, _), _| it > t);
        self.ticks += 1;
        self.stream_bodies(out);
        self.land_the_woken(out);
        // (and a spell or shout the sim fired that struck a placed reference: its OnHit, sk-papyrus host.rs)
        self.script_events.extend(events.iter().filter(|e| matches!(e.kind, EventKind::Activated { .. }) || e.kind.get::<zones::ev::Trigger>().is_some() || e.kind.get::<combat::ev::Struck>().is_some()).cloned());
        // (r871) what its NPCs' procedures showed (UseWeapon's draw, loose and arrow): the one presentation channel (present.rs)
        let shows = self.ai.take_shows();
        out.extend(shows.into_iter().filter(crate::present::runner_show_on).map(Out::Show));
        for (door, locked) in self.ai.take_locks() {
            out.push(Out::Fact("lock", door, locked as i32)); // (r852: an NPC's LockDoors / UnlockDoors, the same for every game)
            println!("sim: door {door:08X} {} by its owner's package", if locked { "locked" } else { "unlocked" });
        }
        for e in &events {
            if let EventKind::Door { door, open, by } = &e.kind {
                let form = self.state.entities.get(door).map_or(0, |d| d.form);
                out.push(Out::Relay("door".into(), format!("{form:08X} {} {by} {}", *open as u8, e.tick)));
                self.door_moved(form); // (r964)
                if let Some((&p, _)) = self.players.iter().find(|p| p.1 == by) {
                    self.door_press.by_player(p, form, *open, e.tick); // (r1138)
                }
                println!("sim: door {form:08X} {} by entity {by} at tick {}", if *open { "open" } else { "shut" }, e.tick);
            }
        }
        if self.state.tick % 3 == 0 {
            let mut npcs: Vec<(u32, [f32; 3], f32, u8, u32)> = self
                .driven
                .values()
                .filter_map(|id| self.state.entities.get(id))
                .filter(|e| e.kind == Kind::Npc)
                .map(|e| (e.form, [e.pos.x, e.pos.y, e.pos.z], e.yaw, if e.has(flag::DEAD) { NPC_DEAD } else { 0 }, if e.has(flag::SEATED) { e.ai.target } else { 0 }))
                .collect();
            if !npcs.is_empty() {
                // (r1086, SK_PLACE_AT_STAMP) their places at the stamp's own instant; off: this tick's
                let stamp = if self.at_stamp.on { self.at_stamp.stamp(batch_secs(elapsed, self.ticks), self.cell, &mut npcs) } else { batch_stamp(elapsed, self.ticks) };
                out.push(Out::Batch(encode_npc_batch(stamp, self.cell, &npcs)));
                self.batches_sent += 1;
            }
            self.tell_facts(&npcs, out);
        }
        if self.state.tick % 18 == 0 && !self.players.is_empty() {
            out.push(Out::Relay("hash".into(), format!("{} {:016x}", self.state.tick, self.state.hash())));
        }
    }

    /// A server-driven NPC's own state as state-pipeline facts (`Out::Fact`), whenever it changes: the furniture it uses (the batch's
    /// field, the same tick) and its right hand (its combat loadout's weapon; an NPC the sim gave no loadout keeps its own gear).
    /// Facts are ledgered and replayed: a game that joins late or reloads the cell shows the same seat and weapon (the batch
    /// alone is a stream: it never re-equips anything, and a game's engine was free to report its own flicker as the fact).
    /// Its life and whom it fights are the sim's too (the server's combat decides them; a game's copy never reports them, statepipe.rs
    /// SERVER_CLASSES): `death` 1 when it dies (0 when the sim has it alive again: the fact is retracted), `target` the player
    /// (`0x7F000000 | id`) or NPC it fights, 0 when out of the fight. Neither is told before it is news (no fact for every living NPC).
    fn tell_facts(&mut self, npcs: &[(u32, [f32; 3], f32, u8, u32)], out: &mut Vec<Out>) {
        for &(form, _, _, dead, furniture) in npcs {
            let id = self.driven.get(&form).copied();
            let hand = id.and_then(|id| self.state.ext.combat.fighters.get(&id)).map(|f| {
                let w = f.stats.weapon;
                if w.class == sk_sim::combat::Class::Unarmed { 0 } else { w.form as i32 }
            });
            let target = id.map(|id| match self.combat.target(id) {
                Some(t) => match self.players.iter().find(|p| *p.1 == t) {
                    Some((&player, _)) => (0x7F00_0000u32 | player as u32) as i32,
                    None => self.state.entities.get(&t).map_or(0, |e| e.form as i32),
                },
                None => 0,
            });
            let death = Some((dead & NPC_DEAD != 0) as i32);
            for (cls, v) in [("furn", Some(furniture as i32)), ("equip", hand), ("death", death), ("target", target)] {
                let Some(v) = v else { continue };
                let was = self.told_facts.insert((cls, form), v);
                if was != Some(v) && (v != 0 || was.is_some() || !matches!(cls, "death" | "target")) {
                    out.push(Out::Fact(cls, form, v));
                }
            }
        }
    }

    /// After each tick: the body stream (sk-sim bodies.rs).
    fn stream_bodies(&mut self, out: &mut Vec<Out>) {
        let tell = self.streamer.tick(&self.state, &self.skels);
        // (round 39: the strike's line forecasts "stays up" from the gauntlet's numbers; the sim may still lose the recovery and he falls,
        // as the entry scene's frontal warhammer did on every screen under a "keeps his feet" caption: the outcome is logged here)
        let tick = self.state.tick;
        for (id, r) in &self.state.ext.ragdolls {
            match (&r.recover, self.recovering.contains(id)) {
                (Some(_), false) => {
                    self.recovering.insert(*id);
                }
                (None, true) => {
                    self.recovering.remove(id);
                    let form = self.state.entities.get(id).map_or(0, |e| e.form);
                    println!("sim: recovery lost: {form:08X} falls at tick {tick} ({:.2} s after the blow)", tick.saturating_sub(r.since) as f32 * sk_sim::sim::DT);
                }
                _ => {}
            }
        }
        let ragdolls = &self.state.ext.ragdolls;
        self.recovering.retain(|id| ragdolls.get(id).is_some_and(|r| r.recover.is_some()));
        for (name, kind, frame, reliable) in [("pose", bodies::MSG_POSE, tell.pose, false), ("rest", bodies::MSG_REST, tell.rest, true)] {
            let Some(f) = frame else { continue };
            if self.body_log {
                for b in &f.bodies {
                    println!("body: {name} {} {} {:016x}", b.entity, f.tick, bodies::digest(b));
                }
            }
            self.bodies_sent += f.bodies.len() as u64;
            out.push(Out::Body(bodies::message(kind, &f.encode()), reliable));
        }
        if !tell.end.is_empty() {
            if self.body_log {
                for e in &tell.end {
                    println!("body: end {e} {}", self.state.tick);
                    self.place_watch.insert(*e, self.state.tick + 12 * TICK_HZ as Tick);
                }
            }
            // (each get-up's length with it: every game ends its hand-back hold at the server's get-up end, ragdoll.md round 12)
            let tick = self.state.tick;
            let ids: Vec<(u32, u32)> = tell
                .end
                .iter()
                // (round 35: with the server's side, the clip it timed: every game reads the same choice, bodies::getup_word)
                .map(|e| {
                    let w = self.state.ext.ragdolls.get(e).filter(|r| r.getup_until > tick).map_or(0, |r| {
                        let back = self.skels.get(r.skel).is_some_and(|s| sk_sim::ragdoll_rules::on_back(&r.bones, s.spine));
                        bodies::getup_word((r.getup_until - tick).min(bodies::GETUP_TICKS as Tick) as u32, back)
                    });
                    (*e, w)
                })
                .collect();
            out.push(Out::Body(bodies::message(bodies::MSG_END, &bodies::end_payload_getup(tick, &ids)), true));
        }
        // (a log only: where the server has him through the get-up and after, every half second, against each game's hand-back)
        if self.body_log && !self.place_watch.is_empty() {
            let tick = self.state.tick;
            self.place_watch.retain(|_, until| tick <= *until);
            if tick % (TICK_HZ as Tick / 2) == 0 {
                for e in self.place_watch.keys() {
                    if let Some(x) = self.state.entities.get(e) {
                        println!("sim: body place {e} {tick} ({:.1}, {:.1}, {:.1}) yaw {:.3} ragdoll {}", x.pos.x, x.pos.y, x.pos.z, x.yaw, x.has(flag::RAGDOLL) as u8);
                    }
                }
            }
        }
    }

    /// Once a second: each server-driven NPC's active package (from data); a change is a server input every game gets.
    fn decide_packages(&mut self, out: &mut Vec<Out>) {
        let _w = sk_sim::worklog::span("decide packages", || format!("{:08X}", self.cell)); // (r988: a measure)
        // a package that completed tells its End first (its fragment may set the stage that ends its own conditions)
        self.note_package_ends();
        let npcs: Vec<(u32, EntityId)> = self.driven.iter().filter(|(f, _)| self.bases.contains_key(f)).map(|(&f, &id)| (f, id)).collect();
        let hour = self.game_hour();
        // the alias packages the server's story names, parsed from packages.txt when the NPCs' own lists didn't bring them
        let missing: Vec<u32> = if self.alias_packages_on { self.alias_packages.values().flatten().copied().filter(|p| !self.packages.by_form.contains_key(p) && !self.alias_parsed.contains(p)).collect() } else { Vec::new() };
        self.alias_parsed.extend(missing.iter().copied());
        if let (false, Some(text)) = (missing.is_empty(), self.packages_text.as_ref()) {
            let p = sk_sim::packages::parsed(text);
            if sk_sim::nav::store::ready_off_tick_on() {
                p.add_to(&mut self.packages, &[], &missing); // (r948, SK_READY_OFF_TICK) the same, no copy of every package's names
            } else {
                let more = p.parse_with(&missing);
                self.packages.by_form.extend(more.by_form);
                self.packages.names.extend(more.names);
                self.packages.tree_lines.extend(more.tree_lines);
            }
        }
        self.add_cond_forms(); // (r757, SK_ALIAS_COND_FORMS)
        for (form, id) in npcs {
            let alias: &[u32] = if self.alias_packages_on { self.alias_packages.get(&form).map_or(&[], |v| v.as_slice()) } else { &[] };
            let pkg = match choose_alias(&self.packages, &self.world_data, &self.stages, self.bases[&form], form, self.cell_of(form), alias, hour, self.clock) {
                Ok(p) => {
                    self.undecided.remove(&form);
                    p
                }
                Err(why) => {
                    // undecidable now (the server lacks what a condition reads): the NPC keeps what it's doing
                    if self.undecided.get(&form) != Some(&why) {
                        println!("sim: {form:08X}: its package can't be decided now: {why}; it keeps its current one");
                        self.undecided.insert(form, why);
                    }
                    continue;
                }
            };
            if self.scene_held.contains_key(&form) {
                continue; // a scene's package action holds it (ScenePackages)
            }
            if self.active.get(&id) != Some(&pkg) {
                self.put_on(form, id, pkg, out);
            }
        }
    }

    /// Put NPC `form` (entity `id`) on package `pkg`: off its old one, the Package input relayed, then the package run
    /// by what is decompiled (Travel, Sandbox, a procedure tree) or held in its pose, said so.
    fn put_on(&mut self, form: u32, id: EntityId, pkg: u32, out: &mut Vec<Out>) {
        // (round 464, SK_SEAT_KEEP) put on the Sandbox the brain already runs for it (a scene's action on its own package, its own
        // package chosen again when the scene ends, a re-evaluation after a restore): nothing changes for its body. Before, it left the
        // brain and its activity and was seated again on the next pass: furn X -> 0 -> X in 3 ticks, and every game stood it up for
        // ~4 s (gym npc-place-inn, Orgnar on 000B0D13: 14 blips in batch-1208-0045, diag-seat-timing-1207.md)
        let keep = self.seat_keep && !self.hold.contains(&form) && self.ai.sandbox_package(id) == Some(pkg);
        // leaving a Sandbox package: off the brain, and out of its activity
        if !keep && self.ai.remove(id) && self.state.entities.get(&id).is_some_and(|e| e.ai.mode == sk_sim::sim::mode::ACTIVITY) {
            let pos = self.state.entities[&id].pos;
            let i = self.stamp_server(InputKind::Activity { entity: id, kind: 255, target: 0, pos, furniture: false });
            self.relay(out, &i, 0, 0);
        }
        // the package fragments: the one left before it completed hears Change, the new one Begin (Story::package_event)
        {
            use crate::papyrus::model::PackageWhen;
            let ended = self.package_ended.remove(&id);
            if let Some(old) = self.active.get(&id).copied().filter(|&o| o != pkg) {
                if !ended {
                    self.package_events.push((form, old, PackageWhen::Change));
                }
            }
            if self.active.get(&id) != Some(&pkg) {
                self.package_events.push((form, pkg, PackageWhen::Begin));
            }
        }
        self.active.insert(id, pkg);
        let name = self.packages.by_form.get(&pkg).map_or(String::new(), |p| p.edid.clone());
        let template = self.packages.template_name(pkg);
        if keep {
            // (no Package input either: applied, it puts the body on the package's hold and out of its seat, the same unseat)
            println!("sim: {form:08X} on {name} ({pkg:08X}, {template}): the Sandbox it already runs: its activity and seat kept (SK_SEAT_KEEP)");
            return;
        }
        let i = self.stamp_server(InputKind::Package { entity: id, package: pkg });
        self.relay(out, &i, 0, 0);
        // (r915, SK_TAKEOVER_STATE) taken over in its furniture: the Package input puts its body on the package's hold (its target the
        // package), and it is in that furniture still: a package change does not take an actor out of its furniture, the package's own
        // procedure decides in its next update (Sit / Sleep 0x140434B30: in its target the leaf succeeds, in another it gets up). The
        // same tick, after the Package input: no tick shows it out of the furniture.
        if let Some((seat, pos)) = self.seated_start.remove(&id) {
            let i = self.stamp_server(InputKind::Activity { entity: id, kind: sk_sim::sim::ENTER_FURNITURE, target: seat, pos, furniture: true });
            self.relay(out, &i, 0, 0);
        }
        if self.hold.contains(&form) {
            let p = self.state.entities.get(&id).map_or(Vec3::ZERO, |e| e.pos);
            println!("sim: {form:08X} on {name} ({pkg:08X}, {template}): held in its placed pose at ({:.0}, {:.0}, {:.0}) (--sim-hold)", p.x, p.y, p.z);
            return;
        }
        // a Travel template runs the decompiled Travel (docs/re/AI.md 7) over the nav layer's Mover
        if template == "Travel" && !self.travels_to_player(pkg) {
            match self.travel_location_for(pkg, form) {
                Ok((loc, tloc, prefer)) => {
                    let req = self.world_data.actor_req(self.bases[&form], Some(form)).unwrap_or_default();
                    self.ai.add_travel(id, pkg, loc, tloc, prefer, req);
                    println!("sim: {form:08X} on {name} ({pkg:08X}, Travel): the decompiled Travel walks it to {:08X} (within {:.0}) on the navmesh", loc.reference, tloc.radius);
                }
                Err(why) => println!("sim: {form:08X} on {name} ({pkg:08X}, Travel): {why}: it holds its placed pose"),
            }
            return;
        }
        // a Sandbox template runs the decompiled procedure (docs/re/AI.md 1); anything else holds its placed pose
        let sandbox = template.starts_with("Sandbox");
        if let Some((loc, tloc)) = self.packages.sandbox_inputs(pkg).filter(|_| sandbox && sandbox_door_on()).and_then(|si| self.sandbox_elsewhere(pkg, form, si.location)) {
            let req = self.world_data.actor_req(self.bases[&form], Some(form)).unwrap_or_default();
            self.ai.add_travel(id, pkg, loc, tloc, None, req);
            println!("sim: {form:08X} on {name} ({pkg:08X}, {template}): its Sandbox is in {:08X}: he walks there", tloc.space);
            return;
        }
        let added = match (sandbox, self.packages.sandbox_inputs(pkg)) {
            (true, Some(si)) if sandbox_anywhere_on() => {
                let (loc, lost) = self.sandbox_or_here(pkg, form, si.location);
                if let Some(why) = lost {
                    println!("sim: {form:08X} on {name} ({pkg:08X}): {why}: he sandboxes where he is");
                }
                // (r849) the Location as it is for this actor; its own path request for its walks
                let p = sk_sim::ai::sandbox::Params { allow: si.allow, preferred_path_only: si.preferred_path_only, energy: si.energy.unwrap_or(50.0), wander_min_dist: si.wander_min_dist };
                let req = self.world_data.actor_req(self.bases[&form], Some(form)).unwrap_or_default();
                self.ai.add_sandbox_at(id, form, &seat_owners(self.bases[&form]), pkg, &p, loc, req, None);
                Ok(())
            }
            (true, Some(si)) => self.ai.add_sandbox(id, self.bases[&form], &seat_owners(self.bases[&form])[1..], pkg, &si, &self.region),
            (true, None) => Err("its inputs aren't in the export (packages.txt predates the I/D lines)".into()),
            // any other template: its procedure tree, the wired procedures run (brain runner.rs)
            (false, _) => match self.package_spec(pkg, form) {
                Ok(spec) => {
                    self.ai.add_package(id, spec);
                    println!("sim: {form:08X} on {name} ({pkg:08X}, {template}): its procedure tree runs (Travel, Find, Sit, Sleep, Wait, Patrol, Guard and Flee are the engine's; any other procedure is noted and the NPC stands)");
                    return;
                }
                Err(why) => Err(why),
            },
        };
        if added.is_ok() {
            // SandboxAndKeepEyeOn: KeepAnEyeOn's areas from the package's inputs
            if let Some((_, (ot, ov, or), (et, ev, er))) = self.packages.eye_on_inputs(pkg) {
                let home = self.state.entities.get(&id).map_or(Vec3::ZERO, |e| e.ai.home);
                let resolve = |t: i32, v: u32| match t {
                    0 => self.region.objects.get(&v).map(|o| sk_sim::ai::location::Resolved::Reference { id: v, pos: o.pos, space: self.cell }),
                    2 | 3 => Some(sk_sim::ai::location::Resolved::Point { pos: home, space: self.cell }),
                    _ => None,
                };
                let s = &sk_sim::ai::settings::ENGINE;
                let obs = resolve(ot, ov).and_then(|r| sk_sim::ai::location::allocate(ot, or, r, s));
                let end = resolve(et, ev).and_then(|r| sk_sim::ai::location::allocate(et, er, r, s));
                match (obs, end) {
                    (Some(observation), Some(end_pursuit)) => {
                        self.ai.set_eye_on(id, aibrain::EyeOn { observation, end_pursuit });
                        println!("sim: {form:08X}: KeepAnEyeOn watches the players in its observation area (detection: docs/re/AI.md 11)");
                    }
                    _ => println!("sim: {form:08X}: KeepAnEyeOn's areas don't resolve in the region: not watching"),
                }
            }
        }
        match added {
            Ok(()) => println!("sim: {form:08X} on {name} ({pkg:08X}, {template}): the decompiled Sandbox decides (docs/re/AI.md 1); walk, sit and lean by the sim and each game's engine; the eat idles are not decompiled (stays put)"),
            Err(why) => println!("sim: {form:08X} on {name} ({pkg:08X}, {template}): {why}: it holds its placed pose"),
        }

    }

    /// The brain's own state digest (server replay checks) and what each NPC is doing.
    pub fn brain_hash(&self) -> u64 {
        self.ai.hash()
    }
    pub fn brain_describe(&self) -> Vec<String> {
        self.ai.describe()
    }

    pub fn summary(&self) -> String {
        let legacy: Vec<String> = self.legacy.iter().map(|(f, why)| format!("{f:08X} ({why})")).collect();
        format!(
            "sim: inn {:08X}, tick {}, SIM_HASH {}, world {:016x}; server-driven [{}]; legacy: {}",
            self.cell,
            self.state.tick,
            sk_sim::sim_hash_hex(),
            self.world.identity(),
            self.driven.keys().map(|f| format!("{f:08X}")).collect::<Vec<_>>().join(" "),
            legacy.join("; ")
        )
    }
}

impl Region {
    /// --sim-strike: ragdoll-gauntlet case `k` on server-driven NPC `form`, the push turned so the NPC faces it as the
    /// case says (its facing against the push), sent as the server's Strike or Knock (or logged as a blow that leaves
    /// it standing). Each logs `sim: strike case #K <label> on FORM at (x, y, z) ..` (the review video's index).
    fn play_strike(&mut self, out: &mut Vec<Out>, form: u32, k: u32, bearing_deg: Option<f32>) {
        let Some(&entity) = self.driven.get(&form) else { return };
        let Some(case) = sk_sim::gauntlet::cases().get(k as usize).copied() else {
            println!("sim: strike case #{k}: no such gauntlet case");
            return;
        };
        let Some(e) = self.state.entities.get(&entity) else { return };
        let (at, yaw) = (e.pos, e.yaw);
        let race = self.state.ext.races.get(&entity).copied();
        let skel_path = race.and_then(|r| sk_sim::races::Races::installed().races.get(&r).map(|x| x.skel.clone()));
        let sid = self.skels.for_race(skel_path.as_deref());
        let Some(sk) = self.skels.get(sid) else { return };
        let scale = self.state.ext.races.scale(entity);
        let def = sk.def_at(scale).into_owned();
        let lying = self.state.ext.ragdolls.contains_key(&entity);
        let bones = if lying { self.state.ext.ragdolls[&entity].bones.clone() } else { sk.start_bones(&def, scale, at, -yaw, e.vel, sk_sim::impact::model_on(), sk_sim::impact::model_on()) };
        // the case's target faces `facing` degrees against a push along +Y: here the push travels at yaw - facing (or
        // where the scene says: the review's cameras ring one fall line)
        // (round 37: a bearing over REL_BEARING/2 is relative to his heading now: `rDEG`, main.rs)
        let bearing = match bearing_deg {
            Some(b) if b >= 0.5 * REL_BEARING => yaw + (b - REL_BEARING).to_radians(),
            Some(b) => b.to_radians(),
            None => yaw - (case.facing as f32).to_radians(),
        };
        let what = match sk_sim::gauntlet::push_facing(&case, &def, &bones, lying, bearing, yaw) {
            sk_sim::gauntlet::Push::StaysUp { j, body, local, impulse, dv_h, .. } => {
                // the blow still lands: the sim staggers it (the Rock event every game draws, and the recovery step)
                if impulse > 0.0 {
                    let i = self.stamp_server(ragdoll::op::Strike { entity, j, body: body.unwrap_or(255), local }.into());
                    self.relay(out, &i, 0, 0);
                }
                format!("stays up (J {impulse:.0} N s, dv {dv_h:.2} m/s)")
            }
            sk_sim::gauntlet::Push::Strike { j, body, local, impulse, dv_h, dv_up } => {
                let i = self.stamp_server(ragdoll::op::Strike { entity, j, body: body.unwrap_or(255), local }.into());
                self.relay(out, &i, 0, 0);
                format!("DOWN (J {impulse:.0} N s, dv {dv_h:.2} m/s level, {dv_up:.2} up)")
            }
            sk_sim::gauntlet::Push::Knock { from, magnitude } => {
                let i = self.stamp_server(ragdoll::op::Knock { entity, from: at.add(from), magnitude }.into());
                self.relay(out, &i, 0, 0);
                format!("DOWN (PushActorAway {magnitude})")
            }
            sk_sim::gauntlet::Push::Grab => match case.act {
                // a prop rolled at the NPC from 1.2 m behind the push (the server's rigid body: --sim-rolling-props)
                sk_sim::gauntlet::Act::Roll { speed, .. } if self.roll_refs.is_empty() => format!("not played (no --sim-roll-ref left for a {speed} m/s roll)"),
                sk_sim::gauntlet::Act::Roll { speed, .. } => {
                    let (id, prop) = self.roll_refs.remove(0);
                    let u = sk_sim::phys::UNITS_PER_M;
                    let r = sk_sim::impact::prop_shape(prop).map_or(0.2, |p| p.radius) * u;
                    let (sb, cb) = (bearing.sin(), bearing.cos());
                    let pos = at.add(Vec3::new(-1.2 * u * sb, -1.2 * u * cb, r + 1.0));
                    let i = self.stamp_server(ragdoll::op::Toss { entity: id, form: prop, pos, vel: Vec3::new(speed * u * sb, speed * u * cb, 0.0) }.into());
                    self.relay(out, &i, 0, 0);
                    format!("rolled (prop {prop:08X} entity {id} at {speed} m/s)")
                }
                // a leg yanked from under the NPC by the nearest player's right hand (--sim-grip): the grab with the
                // hand moving 3 m/s back along the push and up
                sk_sim::gauntlet::Act::Grip { kind: 2 } => {
                    let near = self.state.entities.values().filter(|p| p.kind == sk_sim::Kind::Player && !p.has(sk_sim::state::flag::DEAD)).min_by(|a, b| a.pos.sub(at).len().total_cmp(&b.pos.sub(at).len()).then(a.id.cmp(&b.id))).map(|p| p.id);
                    let body = sk_sim::ragdoll::find_body(&def, case.contact).unwrap_or(0);
                    match near {
                        Some(p) => {
                            let c = sk_sim::impact::body_coms(&def, &bones)[body];
                            let u = sk_sim::phys::UNITS_PER_M;
                            let (sb, cb) = (bearing.sin(), bearing.cos());
                            let hand = Vec3::new(c[0] as f32 * u, c[1] as f32 * u, c[2] as f32 * u);
                            let i = self.stamp_server(ragdoll::op::Grip { entity: p, hand: 1, kind: ragdoll::op::GRAB, target: entity, body: body as u8, point: Vec3::ZERO, pos: hand, vel: Vec3::new(-3.0 * u * sb, -3.0 * u * cb, 1.2 * u) }.into());
                            self.relay(out, &i, 0, 0);
                            format!("yanked by player entity {p}'s hand (refused when out of its reach)")
                        }
                        None => "not played (no player for the hand)".to_string(),
                    }
                }
                _ => "not played (a held grab: the VR client's Grip stream, not yet sent by the games)".to_string(),
            },
            sk_sim::gauntlet::Push::Death { .. } => "not played (a killing blow: the gauntlet's harness only; in game a kill takes the death path)".to_string(),
        };
        println!("sim: strike case {} on {form:08X} at ({:.0}, {:.0}, {:.0}) bearing {:.0} deg (facing {:.0} here): {what}", case.label(), at.x, at.y, at.z, bearing.to_degrees(), (yaw - bearing).to_degrees().rem_euclid(360.0));
    }
}

/// --sim-knock's pusher: 100 units (a metre and a half) from the actor at bearing `from_deg` (0 north, 90 east), at its feet' height;
/// 180 (south) is the old fixed point exactly.
pub fn knock_pusher(at: Vec3, from_deg: f32) -> Vec3 {
    if from_deg == 180.0 {
        return at.add(Vec3::new(0.0, -100.0, 0.0));
    }
    let b = from_deg.to_radians();
    at.add(Vec3::new(100.0 * b.sin(), 100.0 * b.cos(), 0.0))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// (r722) The shrinking list: the procedures the standalone template-less packages' own trees use that the region's tree runner has
    /// no leaf for (`OWN_TREE_MISSING`, by the packages that use each) and how many packages use any (`OWN_TREE_BLOCKED`), measured on
    /// the real export. A count above its pin, or a procedure not on the list, fails (a new gap, or a leaf lost); a count below says to
    /// lower it (the list shrinks as the runner gains leaves). A leaf the runner has is never on the list.
    #[test]
    fn r722_the_template_less_trees_missing_procedures_only_shrink() {
        let Some(text) = find_catalog("packages.txt").and_then(|p| std::fs::read_to_string(p).ok()) else {
            crate::proofinputs::not_checked("no packages.txt (SK_CELL_CACHE, else ~/.cache/sk-allq/catalog)");
            return;
        };
        let (mut template, mut procs): (BTreeMap<u32, u32>, BTreeMap<u32, std::collections::BTreeSet<String>>) = (BTreeMap::new(), BTreeMap::new());
        for line in text.lines() {
            let t: Vec<&str> = line.split_whitespace().collect();
            match t.as_slice() {
                ["P", f, _, rest @ ..] => {
                    let tpl = rest.iter().find_map(|x| x.strip_prefix("template=")).and_then(|v| u32::from_str_radix(v, 16).ok()).unwrap_or(0);
                    if let Ok(f) = u32::from_str_radix(f, 16) {
                        template.insert(f, tpl);
                    }
                }
                ["T", f, _, _, "Procedure", name, ..] => {
                    if let Ok(f) = u32::from_str_radix(f, 16) {
                        procs.entry(f).or_default().insert(name.to_string());
                    }
                }
                _ => {}
            }
        }
        let named: std::collections::BTreeSet<u32> = template.values().copied().filter(|&t| t != 0).collect();
        let standalone: Vec<u32> = template.iter().filter(|(f, t)| **t == 0 && !named.contains(f)).map(|(f, _)| *f).collect();
        let mut missing: BTreeMap<String, usize> = BTreeMap::new();
        let mut blocked = 0;
        for f in &standalone {
            let lacks: Vec<&String> = procs.get(f).into_iter().flatten().filter(|p| runner_has_leaf(p).is_err()).collect();
            blocked += usize::from(!lacks.is_empty());
            for p in lacks {
                *missing.entry(p.clone()).or_default() += 1;
            }
        }
        println!("r722: {} standalone template-less packages, {blocked} use a procedure the runner lacks: {missing:?}", standalone.len());
        // (pinned with the leaves' default switches: SK_WAIT_LEAF on, SK_GUARD_LEAF on (r852), SK_PATROL_LEAF on; a run with one of them moved
        // measures another runner, so its procedure and the total are not judged then)
        let moved = |p: &str| match p {
            "Guard" => !crate::interiors::guard_leaf_on(), // (r852: on by default)
            "Wait" => !crate::interiors::wait_leaf_on(),
            "Patrol" => !crate::interiors::patrol_leaf_on(),
            "UseWeapon" => !crate::interiors::use_weapon_leaf_on(), // (r869)
            _ => false,
        };
        let any_moved = ["Guard", "Wait", "Patrol", "UseWeapon"].iter().any(|p| moved(p));
        if any_moved {
            println!("r722: a leaf switch is not at its default: Guard / Wait / Patrol and the total are not judged");
        }
        missing.retain(|p, _| !moved(p));
        let blocked = if any_moved { OWN_TREE_BLOCKED } else { blocked };
        let mut red = Vec::new();
        for (p, n) in &missing {
            match OWN_TREE_MISSING.iter().find(|x| x.0 == p) {
                None => red.push(format!("{p} ({n} packages) is not on OWN_TREE_MISSING: a leaf the runner lost, or a new gap")),
                Some(&(_, pin)) if *n > pin => red.push(format!("{p}: {n} packages, above its pin {pin}")),
                Some(&(_, pin)) if *n < pin => println!("{p}: {n} packages, below its pin {pin}: lower it"),
                _ => {}
            }
        }
        for (p, _) in OWN_TREE_MISSING.iter().filter(|x| !missing.contains_key(x.0) && !moved(x.0)) {
            assert!(runner_has_leaf(p).is_ok(), "{p} is on OWN_TREE_MISSING but no package uses it: take its line out");
            println!("{p}: the runner runs it now: take its line out of OWN_TREE_MISSING");
        }
        if blocked > OWN_TREE_BLOCKED {
            red.push(format!("{blocked} packages use a procedure the runner lacks, above the pin {OWN_TREE_BLOCKED}"));
        } else if blocked < OWN_TREE_BLOCKED {
            println!("{blocked} packages use a procedure the runner lacks, below the pin {OWN_TREE_BLOCKED}: lower it");
        }
        assert!(standalone.len() >= 100, "the export's standalone template-less packages: {}", standalone.len());
        assert!(red.is_empty(), "{}", red.join("\n"));
        assert!(OWN_TREE_MISSING.iter().all(|(p, _)| moved(p) || runner_has_leaf(p).is_err()), "a procedure the runner has a leaf for is never on the list");
    }

    /// (round 415) GetEquipped on a player reads its game's loadout: the worn ARMOs and what the hands hold, an empty hand nothing.
    #[test]
    fn a_players_loadout_lists_what_it_wears_for_getequipped() {
        let g = super::parse_gear("pfighter v1 right=00012EB7 left=00000000 ammo=00000000 armor=000E40DF,000E40DE spells=- shouts=- perks=- hp=100 mp=100 sp=100").unwrap();
        assert_eq!(super::worn_of(&g), vec![0x12EB7, 0xE40DE, 0xE40DF]);
        let bare = super::parse_gear("pfighter v1 right=00000000 left=00000000 armor=- hp=100 mp=100 sp=100").unwrap();
        assert!(super::worn_of(&bare).is_empty());
    }

    /// (r891) `pfighter crit=`: the player's CriticalChance AV (a missing one is 0, no critical; a nonsense one refuses the report).
    #[test]
    fn r891_pfighter_carries_the_critical_chance() {
        assert_eq!(super::parse_gear("pfighter v1 right=00012EB7 hp=100 crit=12.5").unwrap().crit_av, 12.5);
        assert_eq!(super::parse_gear("pfighter v1 right=00012EB7 hp=100").unwrap().crit_av, 0.0);
        assert!(super::parse_gear("pfighter v1 right=00012EB7 hp=100 crit=-3").is_none());
    }

    /// (r637, docs/re/AI.md 4.1 step 3, SK_DEFAULT_PACKAGES) The real export: r634's leg-09 foe base 00023ABE (no PKID list, only a
    /// default package list: "no package list for 00023ABE in the export"), and r628's "no package fits" quest actors 000B8D42 (base
    /// 000B8669: no PKID list; the interior region gives every resident base an empty list) and 000527F1 (base 000654E5: its one own
    /// package, DefaultStayAtLinkedRefSkipFallout, reads HasLinkedRef). The engine then walks the NPC's DPLT list: 00023ABE is decided from
    /// its members; the two quest actors' default lists are their templates' (ACBS flag 0x400), which stays OPEN and refused with that
    /// reason. Off (this thread): the old answers, the failing half.
    #[test]
    fn r637_an_npc_with_only_a_default_package_list_is_decided_by_it() {
        let Some(text) = find_catalog("packages.txt").and_then(|p| std::fs::read_to_string(p).ok()) else { return };
        if sk_sim::packages::form_lists().is_empty() {
            return; // (no world.txt on this machine)
        }
        let cases: [(u32, u32); 3] = [(0x23ABE, 0x8480B), (0xB8669, 0xB8D42), (0x654E5, 0x527F1)];
        let bases: Vec<u32> = cases.iter().map(|c| c.0).collect();
        let decide = |off: bool| {
            sk_sim::packages::set_default_packages_off_here(off);
            let mut pk = Packages::parse(&text, &bases);
            for b in &bases {
                pk.lists.entry(*b).or_default(); // (as `interior_parts` does)
            }
            sk_sim::packages::set_default_packages_off_here(false);
            let wd = WorldData::default();
            cases.iter().map(|&(base, form)| (base, choose_alias(&pk, &wd, &BTreeMap::new(), base, form, 0x3C, &[], 12.0, false), pk.defaults.get(&base).cloned().unwrap_or_default())).collect::<Vec<_>>()
        };
        for (base, r, _) in decide(true) {
            println!("r637 off: {base:08X}: {r:?}");
            assert!(r.is_err(), "{base:08X}: off, the old selection decides nothing: {r:?}");
        }
        for (base, r, dplt) in decide(false) {
            println!("r637 on: {base:08X}: {r:?} (its default list {dplt:08X?})");
            if base == 0x23ABE {
                let pkg = r.unwrap_or_else(|e| panic!("{base:08X}: {e}"));
                assert!(dplt.contains(&pkg), "{base:08X}: {pkg:08X} from its default package list {dplt:08X?}");
            } else {
                // r628's quest actors take their default package list from their template (loadout.txt flags 3711 / 7839: 0x400): which
                // list the engine walks then is open, so the server refuses and says so, never its own DPLT as a guess
                // (r660, SK_TEMPLATE_PACKAGES) resolved now by the template pass (AI.md 4.1.1): both walk their template chain's DPLT
                // 00021E81 (r642: 000B8669 via 0001BCD8 -> 00039CFD -> 00039CF4, 000654E5 from its template); DefaultMasterPackage's
                // conditions read what the server doesn't know, so both stay refused, by their conditions now
                if sk_sim::packages::template_packages_on() {
                    assert_eq!(Some(&dplt), sk_sim::packages::form_lists().get(&sk_sim::packages::DEFAULT_MASTER_PACKAGE_LIST), "{base:08X}");
                    if let Err(e) = &r {
                        assert!(e.contains("the conditions read") || e.contains("HasLinkedRef"), "{base:08X}: {e}");
                    }
                    continue;
                }
                let e = r.expect_err("a template's default list is not resolved");
                assert!(e.contains("ACBS flag 0x400") || e.contains("HasLinkedRef"), "{base:08X}: {e}");
            }
        }
    }

    /// mq-run round 156: leg 9's Esbern, on MQ203's FollowPlayer alias package while MQ202's search scene 00031900 still holds him at
    /// his trunks (a SitTarget at the scene's own pace: not one of its walks away from the sim), is the scene's, not the follow's.
    /// Round 144's `alias_follows` skipped only the scenes' walkers and put him beside the party; with the cast off (SK_FOLLOW_SCENE_CAST=0)
    /// only the walkers are held, as before round 123.
    #[test]
    fn round156_a_playing_scenes_cast_is_held_from_the_alias_follow() {
        let esbern = 0x1B157;
        let walker = 0x2000;
        let cast = vec![(0x31900, 3, esbern)];
        let walkers: std::collections::BTreeSet<u32> = [walker].into();
        let held = scene_held(walkers.clone(), cast.clone(), true);
        assert!(held.contains(&esbern) && held.contains(&walker));
        assert_eq!(scene_held(walkers, cast, false), [walker].into());
    }

    const PK: &str = "N 00013479 000B0D13\nN 00013478 0003D143 0002C746\n\
P 000B0D13 OrgnarWorkInn0x24 type=18 flags=40 template=000604EE sched=-1,-1,0,-1,-1,0 loc=0,BD056,256 target=-\n\
P 0003D143 MQDelphineSandboxInn type=18 flags=200000 template=0001C254 sched=-1,-1,0,-1,-1,0 loc=3,0,768 target=-\n\
C 0003D143 4064232b000000003a00000026290300000000000000000000000000ffffffff\n\
P 0002C746 DelphineInnServices6x18 type=18 flags=200001 template=0006C872 sched=-1,-1,0,6,-1,1080 loc=0,98E60,512 target=0,14,0\n";

    #[test]
    fn real_export_decides_delphine() {
        // the operator's own export (skipped where it isn't on the machine): a new game (no stages) puts her on
        // DelphineStartInRoom, the decompile's prediction (sk-sim tests/ai_conditions.rs), with nothing missing
        let (Some(pk), Some(wt)) = (find_catalog("packages.txt"), find_catalog("world.txt")) else { return };
        let (pk, wt) = (std::fs::read_to_string(pk).unwrap(), std::fs::read_to_string(wt).unwrap());
        if !wt.contains("\nD ") {
            return; // an export without the disabled lines
        }
        let r = Region::inn_full(&[], Some("/nonexistent"), Some(&pk), Some(&wt), &BTreeMap::new(), false);
        assert!(r.driven(DELPHINE), "{:?}", r.legacy);
        let base = r.bases[&DELPHINE];
        assert_eq!(choose(&r.packages, &r.world_data, &BTreeMap::new(), base, DELPHINE, 12.0, false), Ok(0xBD79D));
        // Riverwood's dialogue past 10: her inn day
        let st: BTreeMap<u32, u16> = [(0x45486, 10)].into_iter().collect();
        assert_eq!(choose(&r.packages, &r.world_data, &st, base, DELPHINE, 12.0, false), Ok(0x2C746));
        assert_eq!(choose(&r.packages, &r.world_data, &st, base, DELPHINE, 3.0, false), Ok(0x2C812));
    }

    /// The region with the operator's exports, the inn's collision and the navmesh (None where any is missing).
    /// mq-run round 160, leg 09: Delphine, the inn region's, was put on RemansWallScene's MQ203DelphineLightRightSconce 000F9962 (an
    /// Activate: the sim's runner has none, she stood, phase 4 held, 260 refused) and MQ203DelphineToKarthspireMarker1 000AD052 (a
    /// Travel to 000A0884, outside the region: she held her pose). Neither is the sim's now: `start` declines both, and the scene runs
    /// them away from the sim (`activate`, `travel`). A package the sim does run (her DelphineStartInRoom Travel) it still takes.
    #[test]
    fn round160_a_scene_package_the_sim_cannot_run_is_run_away_from_it() {
        use crate::papyrus::scenes::ScenePackages;
        // (round 164) a skip says why: the test ran no assert in a worktree without the data, and nothing said so
        let Some(mut r) = real_inn(&[]) else {
            crate::proofinputs::not_checked("round160 the catalogue's packages.txt / world.txt (with D lines), riverwood.sknav or the inn's cell (SK_CELL_CACHE) missing");
            return;
        };
        if !scene_sim_handoff() {
            println!("round160 not checked: SK_SCENE_SIM_HANDOFF=0");
            return;
        }
        assert!(r.driven.contains_key(&DELPHINE), "the inn region drives Delphine");
        let mut out = Vec::new();
        r.advance(1.0, &mut out);
        let mut h = SceneHost { region: &mut r, out: &mut out, walks: true };
        assert!(!h.start(DELPHINE, &[0xF9962]), "an Activate: not the sim's");
        assert_eq!(h.activate(DELPHINE, &[0xF9962]), Some((0xF9962, 0x71C43)), "the scene's away rule walks her to the sconce and lights it");
        assert!(h.start(DELPHINE, &[0xBD79D]), "a Travel in the region: the sim's, as before");
        assert!(!h.start(DELPHINE, &[0xAD052]), "a Travel out of the region: not the sim's");
        // (round 169) the Travel out of the region is the hand-over's: the whole actor leaves the sim, once
        if scene_hold_on() && away_handover() {
            assert!(!r.driven(DELPHINE) && r.handed.contains_key(&DELPHINE), "handed over for the scene's Travel out");
            assert_eq!(handovers(&r, DELPHINE), 1);
        }
    }

    /// mq-run round 169 (round 164's item 4): one owner per actor. A playing scene's Travel out of the region (MQ203DelphineToKarthspire
    /// Marker1 000AD052) hands Delphine over once (`SceneHost::start`), the scene's walk has her; when the scene has let go and the
    /// story has her back in the inn, the take-back (`readmit_handed`) brings her back into the sim once.
    #[test]
    fn round169_a_scenes_travel_out_of_the_region_hands_her_over_once_and_back_once() {
        use crate::papyrus::scenes::ScenePackages;
        // (round 170) SK_SCENE_HOLD=0 is not a skip: the old rule (round 160's decline) must fail this test
        if !away_handover() {
            println!("round169 not checked: SK_AWAY_HANDOVER=0");
            return;
        }
        let home = std::path::PathBuf::from(std::env::var("HOME").unwrap_or_default());
        let cat = std::env::var("SK_CATALOG").map(std::path::PathBuf::from).unwrap_or(home.join(".cache/sk-allq/catalog"));
        if !cat.join("bindings.txt").exists() {
            crate::proofinputs::not_checked("round169 no catalogue (SK_CATALOG, else ~/.cache/sk-allq/catalog)");
            return;
        }
        let story = crate::story::Story::load(&cat).expect("the story loads");
        let pk = find_catalog("packages.txt").and_then(|p| std::fs::read_to_string(p).ok());
        let wt = std::fs::read_to_string(cat.join("world.txt")).ok();
        let mut rp = crate::legreplay::Replay::new(story, &[(0x36192, 10)], pk.as_deref(), wt.as_deref());
        let (st, r) = rp.story_and_region();
        let Some(r) = r.filter(|r| r.driven(DELPHINE)) else {
            println!("round169 not checked: the inn region does not drive Delphine");
            return;
        };
        let mut out = Vec::new();
        let mut h = SceneHost { region: &mut *r, out: &mut out, walks: true };
        assert!(!h.start(DELPHINE, &[0xAD052]), "a Travel out of the region: the scene's walk, not the sim's");
        assert_eq!(handovers(r, DELPHINE), 1, "handed over once");
        // the scene's walk took her to the marker (another space) and, later, the story brought her back to the inn
        let mut back = 0;
        for (t, space) in [(1.0, 0x3C), (2.0, 0x3C), (3.0, INN_CELL), (4.0, INN_CELL), (5.0, INN_CELL)] {
            let pos = if space == INN_CELL { [-495.0, 155.0, 0.0] } else { [0.0, 0.0, 0.0] };
            st.model_mut().place_in(DELPHINE, space, pos);
            let log = alias_walks(r, st, t, |_| false);
            back += log.iter().filter(|l| l.contains("00013485 back in the region's sim")).count();
            assert_eq!(handovers(r, DELPHINE), 1, "never handed over again ({t} s): {log:?}");
            assert_eq!(r.driven(DELPHINE), space == INN_CELL, "the sim's only once she is back in the inn ({t} s): {log:?}");
        }
        assert_eq!(back, 1, "brought back once");
    }

    /// mq-run round 169: every mover of an NPC the server owns, in turn, on actors a playing scene holds (MQ203RemansWallScene:
    /// Esbern, alias 52, and Delphine, alias 44, the inn region's), with the party far off in the inn: none moves them. The movers:
    /// the followers' rule (`place_followers`), the alias FollowPlayer (`alias_follows`), the alias walks with the leaving walk, the
    /// hand-over and the escort (`alias_walks`), the take-back (`readmit_handed`) and the trip's clock jump (`far_walks_jump`).
    /// SK_SCENE_HOLD=0 shows the old rules (the walk jumped, Delphine handed over).
    #[test]
    fn round169_no_mover_moves_an_actor_a_playing_scene_holds() {
        const ESBERN: u32 = 0x19DFD;
        const REMANS_WALL: u32 = 0x16FA7;
        const WALL_ENTRY: u32 = 0x16FC0;
        let home = std::path::PathBuf::from(std::env::var("HOME").unwrap_or_default());
        let cat = std::env::var("SK_CATALOG").map(std::path::PathBuf::from).unwrap_or(home.join(".cache/sk-allq/catalog"));
        if !cat.join("scenes.txt").exists() || !cat.join("bindings.txt").exists() {
            crate::proofinputs::not_checked("round169 no catalogue (SK_CATALOG, else ~/.cache/sk-allq/catalog)");
            return;
        }
        let story = crate::story::Story::load(&cat).expect("the story loads");
        let (Some((temple, at)), true) = (story.ref_place(WALL_ENTRY), story.plays_scenes()) else {
            println!("round169 not checked: no scenes or no temple");
            return;
        };
        let pk = find_catalog("packages.txt").and_then(|p| std::fs::read_to_string(p).ok());
        let wt = std::fs::read_to_string(cat.join("world.txt")).ok();
        let seed: Vec<(u32, u16)> = [0u16, 1, 5, 10, 20, 30, 40, 50, 60, 70, 75, 80, 100, 180, 200, 230, 240].map(|s| (0x36192, s)).to_vec();
        let mut rp = crate::legreplay::Replay::new(story, &seed, pk.as_deref(), wt.as_deref());
        let Some(_) = rp.region_mut() else {
            println!("round169 not checked: no inn region");
            return;
        };
        let st = &mut rp.story;
        assert!(st.model_mut().place_in(ESBERN, temple, [at[0], at[1] + 100.0, at[2]]));
        assert!(st.model_mut().place_in(DELPHINE, temple, [at[0] + 100.0, at[1] + 100.0, at[2]]));
        assert!(st.start_scene(REMANS_WALL), "RemansWallScene starts");
        st.set_party(vec![(INN_CELL, [-900.0, 40.0, 0.0]), (INN_CELL, [-840.0, 40.0, 0.0])]);
        let held = held_by_scenes(None, st);
        assert!(held.contains(&ESBERN) && held.contains(&DELPHINE), "the scene holds both: {held:?}");
        let places = |st: &crate::story::Story| (st.ref_place(ESBERN), st.ref_place(DELPHINE));
        let before = places(&rp.story);
        let (st, r) = rp.story_and_region();
        let r = r.unwrap();
        let inn_walk = AliasWalk { pkg: 0x37BF6, dest: 0, to: (INN_CELL, [-900.0, 40.0, 0.0]), from: (temple, at), started: 50.0, done_at: 150.0, done: false, wait: 0.0, total: 1000.0, walked: 0.0, moved_at: 0.0, at: (temple, at), alone: 0.0, held: 0.0 };
        let mut moved = Vec::new();
        // 1. the followers' rule, Esbern on his FollowPlayer
        let mut g = crate::forcegreet::ForceGreets::default();
        let party = st.model().party.clone();
        crate::forcegreet::place_followers(st, &mut g, &[(ESBERN, 0x37BF6)], &BTreeMap::new(), &party, &r.not_followed());
        if places(st) != before {
            moved.push("place_followers");
        }
        // 2. the alias follow
        alias_follows(r, st, |_| false);
        if places(st) != before {
            moved.push("alias_follows");
        }
        // 3. the alias walks (Travel, leaving walk, hand-over, escort), Esbern on a walk to the inn
        r.alias_walks.insert(ESBERN, inn_walk);
        alias_walks(r, st, 50.0, |_| false);
        if places(st).0.map(|p| p.0) != Some(temple) || places(st).1.map(|p| p.0) != Some(temple) {
            moved.push("alias_walks");
        }
        if handovers(r, DELPHINE) > 0 {
            moved.push("alias_walks' hand-over");
        }
        // 4. the trip's clock jump on a walk still on the books
        r.alias_walks.insert(ESBERN, inn_walk);
        far_walks_jump(r, 2.0, 20.0);
        if r.alias_walks.get(&ESBERN).is_some_and(|w| w.done_at != inn_walk.done_at) {
            moved.push("far_walks_jump");
        }
        r.alias_walks.remove(&ESBERN);
        // 5. the take-back: a handed actor the story has in the region's cell while the scene holds it
        if let Some(h) = r.release(DELPHINE) {
            r.handed.insert(DELPHINE, h);
            st.model_mut().place_in(DELPHINE, INN_CELL, [-500.0, 150.0, 0.0]);
            let mut log = Vec::new();
            readmit_handed(r, st, &|_| false, &mut log);
            if r.driven(DELPHINE) {
                moved.push("readmit_handed");
            }
        }
        assert!(moved.is_empty(), "moved a held actor: {moved:?}");
    }

    /// mq-run round 220 (leg 09, batch-1202-0930): MQ203 at 60, Delphine (the inn region's) on MQ203DelphineFollowPlayerToSkyHaven
    /// 00037BF0 (FollowPlayer on the player, MQ203 60..280). While the party is in the inn she stays the region's; once the whole party
    /// is out of the inn (walking to Karthspire in Tamriel) she leaves the region's sim beside the party and keeps with it as it walks;
    /// back in the inn with the party, the sim takes her back. SK_DRIVEN_FOLLOWS=0: she stays in the inn (the gym's desync).
    #[test]
    fn round220_a_driven_follower_leaves_the_inn_with_the_party() {
        let home = std::path::PathBuf::from(std::env::var("HOME").unwrap_or_default());
        let cat = std::env::var("SK_CATALOG").map(std::path::PathBuf::from).unwrap_or(home.join(".cache/sk-allq/catalog"));
        if !cat.join("scenes.txt").exists() || !cat.join("bindings.txt").exists() {
            crate::proofinputs::not_checked("round220 no catalogue (SK_CATALOG, else ~/.cache/sk-allq/catalog)");
            return;
        }
        let story = crate::story::Story::load(&cat).expect("the story loads");
        let pk = find_catalog("packages.txt").and_then(|p| std::fs::read_to_string(p).ok());
        let wt = std::fs::read_to_string(cat.join("world.txt")).ok();
        let seed: Vec<(u32, u16)> = [0u16, 1, 5, 10, 20, 30, 40, 48, 50, 60].map(|s| (0x36192, s)).to_vec();
        let mut rp = crate::legreplay::Replay::new(story, &seed, pk.as_deref(), wt.as_deref());
        let (st, r) = rp.story_and_region();
        let Some(r) = r.filter(|r| r.driven(DELPHINE)) else {
            println!("round220 not checked: the inn region does not drive Delphine");
            return;
        };
        r.stages.insert(0x36192, 60);
        let stack = st.alias_actors().into_iter().find(|(f, _)| *f == DELPHINE).map(|(_, s)| s).unwrap_or_default();
        let (cell, _) = st.place_of(DELPHINE);
        // (as main.rs tick_sim, once the stack's packages are loaded: bMeetAtKarthspire for the stack's first two)
        r.ensure_alias_packages(&stack);
        r.set_vm_vars(true, |w| st.vm_vars(w), || st.stages_done());
        let pick = r.away_package(DELPHINE, st.base_of(DELPHINE), cell, &stack);
        assert_eq!(pick.as_ref().map(|p| p.0), Ok(0x37BF0), "her alias package at MQ203 60 (stack {stack:08X?})");
        // the party in the inn, far from her: still the region's (the sim's cell; its follow inside the cell is not modelled)
        st.set_party(vec![(INN_CELL, [900.0, 900.0, 0.0])]);
        alias_follows(r, st, |_| false);
        assert!(r.driven(DELPHINE), "the region's while a player is in the inn");
        // the party out on the road (Tamriel), walking north-west: she leaves the sim once, then keeps with the party
        let on = driven_follows();
        let mut at = [21000.0f32, -44000.0, -100.0];
        for t in 0..6 {
            st.set_party(vec![(0x3C, at), (0x3C, [at[0] + 80.0, at[1], at[2]])]);
            let mut log = alias_walks(r, st, 100.0 + t as f64, |_| false);
            log.extend(alias_follows(r, st, |_| false));
            let place = st.ref_place(DELPHINE);
            if on {
                assert_eq!(handovers(r, DELPHINE), 1, "handed over once ({t}): {log:?}");
                assert!(!r.driven(DELPHINE), "out of the region's sim ({t})");
                let (s, p) = place.expect("a place");
                assert_eq!(s, 0x3C, "in Tamriel with the party ({t}): {log:?}");
                assert!(dist3(&p, &at) <= 600.0, "within the follow's reach of the party ({t}): {p:?} vs {at:?}");
            } else {
                assert!(r.driven(DELPHINE) && place.is_some_and(|(s, _)| s == INN_CELL), "SK_DRIVEN_FOLLOWS=0: in the inn ({t})");
            }
            at[0] -= 1500.0;
            at[1] += 900.0;
        }
        if !on {
            return;
        }
        // back in the inn with the party: the sim's again
        st.set_party(vec![(INN_CELL, [-900.0, 40.0, 0.0])]);
        let mut log = alias_follows(r, st, |_| false);
        log.extend(alias_walks(r, st, 200.0, |_| false));
        assert!(r.driven(DELPHINE), "taken back in the inn: {log:?}");
    }

    /// mq-run round 235 (leg 06, batch-1202-1634, ba3636da): MQ201 30 starts Delphine's Travel 0005F704 from Kynesgrove to the Sleeping
    /// Giant (451 s); 54 s later MQ201 35's MoveTo puts her at the inn and the stage changes her package. The cut walk leaves her where
    /// the MoveTo put her (the engine re-evaluates the package where she stands), not 12% along the Travel (130861,11120: off the
    /// navmesh, where every bot then chased her). An actor nothing moved is still left partway (round 38's rule).
    /// SK_CUT_WALK_MOVED=0: the old rule (she goes back out east), which fails this test.
    #[test]
    fn round235_a_cut_travel_leaves_an_actor_a_moveto_moved_where_it_is() {
        let home = std::path::PathBuf::from(std::env::var("HOME").unwrap_or_default());
        let cat = std::env::var("SK_CATALOG").map(std::path::PathBuf::from).unwrap_or(home.join(".cache/sk-allq/catalog"));
        if !cat.join("bindings.txt").exists() {
            crate::proofinputs::not_checked("round235 no catalogue (SK_CATALOG, else ~/.cache/sk-allq/catalog)");
            return;
        }
        let mut st = crate::story::Story::load(&cat).expect("the story loads");
        let from = (0x3Cu32, [144500.0f32, 12500.0, -8470.0]);
        let to = (0x3Cu32, [23320.0f32, -44530.0, -8.0]);
        let moved = [23182.0f32, -44409.0, -8.0];
        let walk = AliasWalk { pkg: 0x5F704, dest: 0, to, from, started: 0.0, done_at: 451.0, done: false, wait: 0.0, total: 121664.0, walked: 0.0, moved_at: 0.0, at: from, alone: 0.0, held: 0.0 };
        assert!(st.model_mut().place_in(DELPHINE, from.0, from.1));
        // the MoveTo, then the cut (its package changed) at 12% of the walk's time
        assert!(st.model_mut().place_in(DELPHINE, 0x3C, moved));
        let mut log = Vec::new();
        cut_walk(&mut st, DELPHINE, &walk, 54.0, &mut log, "its package changed");
        let (s, p) = st.ref_place(DELPHINE).expect("a place");
        assert_eq!(s, 0x3C);
        assert!(dist3(&p, &moved) < 1.0, "left where the MoveTo put her, not partway along the cut Travel: {p:?} ({log:?})");
        // nothing moved her: the cut leaves her as far along as the walk got
        assert!(st.model_mut().place_in(DELPHINE, from.0, from.1));
        let mut log = Vec::new();
        cut_walk(&mut st, DELPHINE, &walk, 54.0, &mut log, "its package changed");
        let (_, p) = st.ref_place(DELPHINE).expect("a place");
        assert!(dist3(&p, &from.1) > 1000.0 && dist3(&p, &to.1) > 1000.0, "partway along: {p:?} ({log:?})");
    }

    fn real_inn(force: &[u32]) -> Option<Region> {
        let (pk, wt) = (find_catalog("packages.txt")?, find_catalog("world.txt")?);
        let (pk, wt) = (std::fs::read_to_string(pk).ok()?, std::fs::read_to_string(wt).ok()?);
        let nav = sk_sim::nav::sknav::find("riverwood.sknav")?;
        sk_sim::npz::find_cell(sk_sim::npz::INN_SITE)?;
        if !wt.contains("\nD ") {
            return None;
        }
        Some(Region::inn_full(force, None, Some(&pk), Some(&wt), &BTreeMap::new(), false).with_nav(Some(&nav)))
    }

    /// The region at 02:00 after Riverwood's dialogue reached 10 (DelphineSleep0x6), run `secs` seconds.
    fn inn_at_night(secs: u32) -> Option<Region> {
        let (pk, wt, nav) = (find_catalog("packages.txt")?, find_catalog("world.txt")?, sk_sim::nav::sknav::find("riverwood.sknav")?);
        let (pk, wt) = (std::fs::read_to_string(pk).ok()?, std::fs::read_to_string(wt).ok()?);
        if sk_sim::npz::find_cell(sk_sim::npz::INN_SITE).is_none() || !wt.contains("\nD ") || !pk.contains("\nT 00019717 ") {
            return None;
        }
        let st: BTreeMap<u32, u16> = [(0x45486, 10)].into_iter().collect();
        let mut r = Region::inn_full(&[0xE3A79], None, Some(&pk), Some(&wt), &st, false).with_nav(Some(&nav));
        r.hour = Some(2.0);
        let mut out = Vec::new();
        for s in 1..=secs {
            r.advance(s as f64, &mut out);
        }
        Some(r)
    }

    /// (r1176) A host has no collision export: the inn on the cell bank's cell has the walls, the three story doors with their keys and the
    /// furniture markers the export's inn has.
    #[test]
    fn r1176_the_inn_without_an_export_has_the_banks_walls_and_its_doors() {
        set_inn_bank_walls(Some(1));
        let npz = real_inn(&INN_DELPHINE_DOORS);
        set_inn_bank_walls(None);
        let Some(npz) = npz else { return };
        if sk_sim::cellbank::find_bank().is_none() {
            return crate::proofinputs::not_checked("no cell bank");
        }
        set_inn_bank_walls(Some(2));
        let bank = real_inn(&INN_DELPHINE_DOORS).unwrap();
        assert!(inn_walls_line(&bank).contains("the cell bank") && inn_walls_line(&Region::inn(&[], Some("/nonexistent"))).starts_with("DATA MISSING"));
        set_inn_bank_walls(None);
        assert!(bank.world_identity() != 0 && bank.world_identity() != npz.world_identity(), "the bank's own world");
        for d in INN_DELPHINE_DOORS {
            assert!(bank.driven.contains_key(&d), "{d:08X} is the server's");
            assert_eq!(bank.state.ext.items.keys.get(&bank.driven[&d]), npz.state.ext.items.keys.get(&npz.driven[&d]), "{d:08X}'s key");
        }
        assert!(bank.sandbox_refs().2 > 0 && bank.sandbox_refs() == npz.sandbox_refs(), "{:?} {:?}", bank.sandbox_refs(), npz.sandbox_refs());
        let at: Vec<Vec3> = npz.state.entities.values().filter(|e| e.kind == Kind::Npc).map(|e| Vec3::new(e.pos.x, e.pos.y, e.pos.z + 60.0)).collect();
        let (mut a, mut b) = (npz, bank);
        for p in &at {
            assert_eq!(a.ground_within(*p, 200.0), b.ground_within(*p, 200.0), "the floor under {p:?}");
            let out = Vec3::new(p.x - 6000.0, p.y, p.z);
            assert!(!a.world.line_of_sight(*p, out) && !b.world.line_of_sight(*p, out), "the inn's outer wall, from {p:?}");
        }
    }

    #[test]
    fn a_trigger_enter_reaches_the_story_once() {
        // a player's pose moves it into a trigger volume: the region hands the Trigger enter to main's Story::deliver
        // exactly once (and nothing while it stays inside)
        let mut r = Region::inn(&[], Some("/nonexistent"));
        r.state.insert(Entity::new(7001, Kind::Trigger, 0xB39AB, Vec3::new(-600.0, 0.0, 50.0), 0.0));
        r.state.ext.zones.volumes.insert(7001, sk_sim::zones::Volume { half: Vec3::new(100.0, 100.0, 100.0), rot: Vec3::ZERO, sphere: false, items: false });
        let mut p = Entity::new(1001, Kind::Player, 0x14, Vec3::new(-600.0, -500.0, 0.0), 0.0);
        p.client = 1;
        r.state.insert(p);
        r.players.insert(1, 1001);
        let mut out = Vec::new();
        r.advance(0.5, &mut out);
        assert!(r.take_events().is_empty(), "outside: nothing");
        r.pose(1, INN_CELL, [-600.0, 0.0, 0.0]);
        for k in 2..=6 {
            r.advance(k as f64 * 0.5, &mut out);
        }
        let ev = r.take_events();
        let enters: Vec<_> = ev.iter().filter(|e| matches!(e.kind.get::<zones::ev::Trigger>(), Some(zones::ev::Trigger { volume: 7001, who: 1001, enter: true }))).collect();
        assert_eq!(enters.len(), 1, "{ev:?}");
        r.advance(4.0, &mut out);
        assert!(r.take_events().is_empty(), "staying inside: no more");
    }

    #[test]
    fn a_held_npc_goes_about_its_package_once_released() {
        // Delphine's Travel opens the door on her way (sc-door-server-npc): held, it stays shut; released, she opens it, with every game there to see
        let Some(mut r) = real_inn(&[0xE3A79]) else { return };
        r.hold.insert(DELPHINE);
        r.releases.push((10.0, DELPHINE, 0));
        let door = r.driven[&0xE3A79];
        let mut out = Vec::new();
        for k in 1..=9 {
            r.advance(k as f64, &mut out);
        }
        assert!(!r.state.entities[&door].has(sk_sim::state::flag::OPEN), "held: the door stays shut");
        for k in 10..=40 {
            r.advance(k as f64, &mut out);
        }
        // (round 341b: and shuts it behind her, SK_SIM_DOOR_SHUT, so the door's own flag says nothing by now: the games were told she opened it)
        let opened = out.iter().any(|o| matches!(o, Out::Relay(n, p) if n == "door" && p.starts_with("000E3A79 1 ")));
        assert!(opened, "released: she walks it and opens the door: {:?}", r.ai.take_notes());
        assert!(!r.state.entities[&door].has(sk_sim::state::flag::OPEN), "and it is shut behind her");
    }

    #[test]
    fn mq203_delphine_walks_down_to_the_cellar_with_her_key() {
        // mq-run round 154, leg 9's MQ203 48: MQ203RiverwoodScene 00037BDF phase 7 waits on MQ203DelphineRiverwoodSceneToSecretRoom
        // 00037BE4 (Travel to 00037BE2 at (78, 924, -256), the cellar). The way down is the wardrobe's secret door 00093BCD, locked with
        // key 000990DF that MQ106 Fragment_6 gave her. The engine's Activate unlocks a door for its key's holder (items.rs `unlock`), her
        // door probe included: without the key she stops at the wardrobe; with it (`sync_keys`, the story's inventory) she arrives below.
        use crate::papyrus::scenes::{PackageRun, ScenePackages};
        const SECRET: u32 = 0x0009_3BCD;
        let Some(mut r) = real_inn(&INN_DELPHINE_DOORS) else { return };
        let Some(&door) = r.driven.get(&SECRET) else { return };
        assert_eq!(r.state.ext.items.keys.get(&door), Some(&0x990DF), "the export's lock key is the door's");
        let mut out = Vec::new();
        r.advance(1.0, &mut out);
        let mut t = 1.0;
        let run = |r: &mut Region, out: &mut Vec<Out>, secs: f64, t: &mut f64| -> Option<f64> {
            let end = *t + secs;
            while *t < end {
                *t += 0.25;
                r.advance(*t, out);
                if (SceneHost { region: r, out, walks: true }).status(DELPHINE) == PackageRun::Done {
                    return Some(*t);
                }
            }
            None
        };
        assert!(SceneHost { region: &mut r, out: &mut out, walks: true }.start(DELPHINE, &[0x37BE4]), "the sim takes her scene package");
        assert!(run(&mut r, &mut out, 60.0, &mut t).is_none(), "no key: the wardrobe stays locked and she does not get down");
        assert!(r.state.entities[&door].has(flag::LOCKED));
        let log = r.sync_keys(|f, k| f == DELPHINE && k == 0x990DF);
        assert_eq!(log.len(), 1, "{log:?}");
        assert!(r.sync_keys(|f, k| f == DELPHINE && k == 0x990DF).is_empty(), "held: no repeat");
        let done = run(&mut r, &mut out, 120.0, &mut t);
        let at = r.state.entities[&r.driven[&DELPHINE]].pos;
        assert!(done.is_some(), "with her key her Travel arrives: at {at:?}: {:?}", r.ai.take_notes());
        assert!(!r.state.entities[&door].has(flag::LOCKED), "she unlocked it with the key");
        assert!(at.z < -150.0, "down in the cellar, not on the floor above: {at:?}");
    }

    #[test]
    fn delphine_walks_through_the_secret_door_once_the_ledger_has_it_unlocked() {
        // mq-run round 64, leg 6 (batch-1127-2116): MQ106DelphineToGearUp (000C65B4, Travel to 000C65B3 down in the secret room)
        // stalled at (-693, 800), the wardrobe's door 00093BCD (locked, key 000990DF) that every game showed unlocked and open
        use crate::papyrus::scenes::{PackageRun, ScenePackages};
        const SECRET: u32 = 0x0009_3BCD;
        let Some(mut r) = real_inn(&[0xE3A79, SECRET, 0x93BDB]) else { return };
        let Some(&door) = r.driven.get(&SECRET) else { return }; // (an export without the door: nothing to test)
        let mut out = Vec::new();
        r.advance(1.0, &mut out);
        r.place_driven(DELPHINE, [-729.4, 790.3, 0.0], 83.4);
        let mut t = 1.0;
        let mut run = |r: &mut Region, out: &mut Vec<Out>, secs: f64, t: &mut f64| -> Option<f64> {
            let end = *t + secs;
            while *t < end {
                *t += 0.25;
                r.advance(*t, out);
                if (SceneHost { region: r, out, walks: true }).status(DELPHINE) == PackageRun::Done {
                    return Some(*t);
                }
            }
            None
        };
        assert!(SceneHost { region: &mut r, out: &mut out, walks: true }.start(DELPHINE, &[0xC65B4]), "the sim takes her scene package");
        let locked = run(&mut r, &mut out, 40.0, &mut t);
        assert!(locked.is_none(), "the secret door locked (the export's): she does not get through");
        assert!(r.state.entities[&door].has(flag::LOCKED));
        // a game unlocks it and opens it (the ledger: lock 0, door 1); the sim's door follows
        let log = r.follow_door_facts(|f| if f == SECRET { (Some(true), Some(false)) } else { (None, None) }, &mut out);
        assert_eq!(log.len(), 2, "{log:?}");
        let done = run(&mut r, &mut out, 90.0, &mut t);
        assert!(r.follow_door_facts(|f| if f == SECRET { (Some(true), Some(false)) } else { (None, None) }, &mut out).is_empty(), "applied: no repeat");
        assert!(done.is_some(), "unlocked and open: her Travel arrives: {:?}", r.ai.take_notes());
    }

    #[test]
    fn a_scene_travel_to_an_alias_reference_elsewhere_at_its_start_walks_once_the_reference_is_in_the_region() {
        // mq-run round 67, leg 9 (batch-1127-2321/a0811d2f): scene 00037BDF put Delphine on MQ203DelphineRiverwoodSceneHoldPosition
        // (00037BE0, a Travel to MQ203's alias 52, Esbern) while Esbern was outside with the host: `Place to Travel type 8 (alias 52) has
        // no reference here`, she held her pose, and when Esbern came into the inn nothing resolved it again: phase 0 waited to the cap.
        // The engine's Travel leaf re-starts while its Location is not valid (docs/re/AI.md 7.4): the scene's fills are read again
        // while the action runs (scenes.rs action_status) and the region starts her walk (`retravel`). Off (`--no-travel-retry`): the stall.
        use crate::papyrus::scenes::{PackageRun, ScenePackages};
        const HOLD: u32 = 0x0003_7BE0;
        const ESBERN: u32 = 0x0001_9DFD;
        let outside = (ESBERN, 0x3C, [7912.0f32, -68197.0, 4528.0]); // (where the story had him at the scene's start: Tamriel, with the host)
        let inside = [-800.0f32, 900.0, 0.0]; // (in Delphine's room, ~360 from her)
        for retry in [false, true] {
            let Some(mut r) = real_inn(&[0xE3A79]) else { return };
            r.travel_retry = retry;
            let mut out = Vec::new();
            r.advance(1.0, &mut out);
            r.place_driven(DELPHINE, [-1000.0, 600.0, 0.0], 0.0);
            let fill_out = |a: i32| (a == 52).then_some(outside);
            SceneHost { region: &mut r, out: &mut out, walks: true }.aliases(&[HOLD], &fill_out);
            assert!(SceneHost { region: &mut r, out: &mut out, walks: true }.start(DELPHINE, &[HOLD]), "the sim takes her scene package");
            let mut t = 1.0;
            let mut done = None;
            for k in 0..(4 * 80) {
                t += 0.25;
                // (the scene polls its action every tick; the story has Esbern outside for 20 s, then in her room)
                let fill_in = |a: i32| (a == 52).then_some((ESBERN, INN_CELL, inside));
                let mut h = SceneHost { region: &mut r, out: &mut out, walks: true };
                if k < 80 {
                    h.aliases(&[HOLD], &fill_out);
                } else {
                    h.aliases(&[HOLD], &fill_in);
                }
                r.advance(t, &mut out);
                if (SceneHost { region: &mut r, out: &mut out, walks: true }).status(DELPHINE) == PackageRun::Done {
                    done = Some(k);
                    break;
                }
            }
            if retry {
                let k = done.unwrap_or_else(|| panic!("Esbern in her room: her Travel resolves and arrives: {:?}", r.ai.take_notes()));
                assert!(k >= 80, "not before he is in the region (tick {k})");
                let id = r.driven[&DELPHINE];
                let p = r.state.entities[&id].pos;
                assert!(((p.x - inside[0]).powi(2) + (p.y - inside[1]).powi(2)).sqrt() <= 200.0, "she walked to him: ({:.0}, {:.0})", p.x, p.y);
            } else {
                assert!(done.is_none(), "without the retry the Travel never starts (the leg 9 stall)");
            }
        }
    }

    #[test]
    fn a_scene_package_action_runs_through_the_brain_and_completes() {
        // a scene puts Delphine on DelphineStartInRoom (a Travel): she walks it, the action reports Done when she
        // arrives, and ending it hands her back to her own schedule
        use crate::papyrus::scenes::{PackageRun, ScenePackages};
        let Some(mut r) = real_inn(&[0xE3A79]) else { return };
        let mut out = Vec::new();
        r.advance(1.0, &mut out);
        assert!(SceneHost { region: &mut r, out: &mut out, walks: true }.start(DELPHINE, &[0xBD79D]));
        assert_eq!(SceneHost { region: &mut r, out: &mut out, walks: true }.status(DELPHINE), PackageRun::Running);
        let mut done_at = None;
        for k in 2..=60 {
            r.advance(k as f64, &mut out);
            if done_at.is_none() && (SceneHost { region: &mut r, out: &mut out, walks: true }).status(DELPHINE) == PackageRun::Done {
                done_at = Some(k);
            }
        }
        assert!(done_at.is_some(), "the scene's Travel completes: {:?}", r.ai.take_notes());
        // the schedule doesn't take her back while the scene holds her; ending the action does
        SceneHost { region: &mut r, out: &mut out, walks: true }.end(DELPHINE);
        assert!(!r.scene_held.contains_key(&DELPHINE));
        // an NPC the server doesn't drive: the action isn't run here
        assert!(!SceneHost { region: &mut r, out: &mut out, walks: true }.start(0x0001_2345, &[0xBD79D]));
    }

    #[test]
    fn delphine_finds_her_bed_at_night() {
        // DelphineSleep0x6's template tree (AI.md 2): Travel to within 500 of 0xADE0B, LockDoors (its condition reads
        // the package's inputs: not run, said so), Find a bed she may use (0x1A: MNAM can sleep, hers or nobody's), then
        // Sleep reserves its marker and walks to it
        let Some(mut r) = inn_at_night(10) else { return };
        let id = r.driven[&DELPHINE];
        assert!(r.ai.has_package(id));
        assert_eq!(r.ai.marker_holder(0x93BDC, 0), Some(DELPHINE), "her bed's marker: {:?}", r.ai.take_notes());
        assert!(r.region.markers.get(&0x93BDC).is_some_and(|m| m.len() == 1), "the bed model's marker (BSFurnitureMarkerNode)");
    }

    #[test]
    fn delphine_goes_to_bed_at_night() {
        let Some(mut r) = inn_at_night(90) else { return };
        let id = r.driven[&DELPHINE];
        let e = r.state.entities[&id].clone();
        assert!(e.has(flag::SEATED) && e.ai.target == 0x93BDC, "in her bed 0x93BDC: {:?} target {:08X}; {:?}", e.pos, e.ai.target, r.ai.take_notes());
    }

    #[test]
    fn a_restored_region_resumes_delphine_mid_walk() {
        let Some(mut r) = real_inn(&[0xE3A79]) else { return };
        let (id, marker) = (r.driven[&DELPHINE], r.world_data.ref_pos[&0xADE0B]);
        let mut out = Vec::new();
        for k in 1..=3 {
            r.advance(k as f64 * 0.5, &mut out);
        }
        let mid = r.state.entities[&id].pos;
        let from_start = mid.sub(Vec3::new(-495.19, 155.0, 0.0)).len_xy();
        assert!(from_start > 100.0 && mid.sub(marker).len_xy() > 100.0, "mid-walk after 1.5 s: {mid:?}");
        let snap = r.snapshot();
        // the same region run on without a restart, for comparison
        let mut straight = real_inn(&[0xE3A79]).unwrap();
        for k in 1..=123 {
            straight.advance(k as f64 * 0.5, &mut out);
        }
        // a restart: a fresh region from the same data, restored
        let mut r2 = real_inn(&[0xE3A79]).unwrap();
        r2.restore(&snap).unwrap();
        assert_eq!(r2.state.entities[&id].pos, mid, "where she was");
        assert_eq!(r2.state.hash(), r.state.hash());
        assert!(r2.ai.has_travel(id));
        for s in 1..=60 {
            r2.advance(s as f64, &mut out);
        }
        // she walked on from where she was (the path asked for again from there) and ends where the run without a restart ends
        let (p, q) = (r2.state.entities[&id].pos, straight.state.entities[&id].pos);
        assert!(p.sub(mid).len_xy() > 40.0, "resumed walking: {mid:?} -> {p:?}");
        assert!(p.sub(q).len_xy() < 30.0, "restored run ended at {p:?}, the straight run at {q:?} ({:.0} from 0xADE0B)", p.sub(marker).len_xy());
    }

    #[test]
    fn delphine_arrives_when_her_door_is_open() {
        let Some(mut r) = real_inn(&[0xE3A79]) else { return };
        // her room's door already open (fully swung) when she comes
        let d = r.driven[&0xE3A79];
        r.state.entities.get_mut(&d).unwrap().set(flag::OPEN, true);
        let (id, marker) = (r.driven[&DELPHINE], r.world_data.ref_pos[&0xADE0B]);
        let mut out = Vec::new();
        for s in 1..=90 {
            r.advance(s as f64, &mut out);
        }
        let p = r.state.entities[&id].pos;
        assert!(p.sub(marker).len_xy() <= 50.0, "ended at {p:?}, {:.0} from 0xADE0B", p.sub(marker).len_xy());
        assert_eq!(r.state.entities[&id].ai.mode, sk_sim::sim::mode::PACKAGE_HOLD, "arrived: Travel's leaf is done, she stands");
    }

    #[test]
    fn delphine_travels_to_her_room_on_the_navmesh() {
        let Some(mut r) = real_inn(&[0xE3A79]) else { return };
        let marker = r.world_data.ref_pos[&0xADE0B];
        let id = r.driven[&DELPHINE];
        let start = r.state.entities[&id].pos;
        let mut out = Vec::new();
        let mut arrived = None;
        for s in 1..=90 {
            r.advance(s as f64, &mut out);
            let p = r.state.entities[&id].pos;
            if p.sub(marker).len_xy() <= 50.0 && arrived.is_none() {
                arrived = Some(s);
            }
        }
        let p = r.state.entities[&id].pos;
        // her room's door 0xE3A79 is closed: the follower's door probe (AI.md 7.3) opens it with an Activate as her
        assert!(arrived.is_some(), "Delphine from {start:?} ended at {p:?}, {:.0} from 0xADE0B {marker:?}", p.sub(marker).len_xy());
        // ... and shuts it behind her once she is through (mq-run round 341b, SK_SIM_DOOR_SHUT; sk-sim nav::follow::DoorsBehind: not
        // decompiled, observed in gym batch-1205-0009): the games are told both, in order, and the door ends shut
        let doors: Vec<&str> = out.iter().filter_map(|o| match o { Out::Relay(n, p) if n == "door" && p.starts_with("000E3A79 ") => p.split_whitespace().nth(1), _ => None }).collect();
        assert_eq!(doors, ["1", "0"], "she opened her door and shut it behind her");
        assert!(!r.state.entities[&r.driven[&0xE3A79]].has(flag::OPEN), "her door is shut after she has gone through");
    }

    #[test]
    fn detection_names_what_the_server_lacks_on_the_real_export() {
        let Some(wt) = find_catalog("world.txt").and_then(|p| std::fs::read_to_string(p).ok()) else { return };
        if !wt.contains("\nLG ") {
            return; // an export without the light lines
        }
        let bases: BTreeMap<u32, u32> = [(DELPHINE, 0x13478)].into_iter().collect();
        let forms = [DELPHINE, 0x13478, 0x7].into_iter().collect();
        let wd = WorldData::parse_with(&wt, &forms, &[INN_CELL].into_iter().collect());
        let (lights, dir) = wd.cell_lights(INN_CELL);
        assert!(lights.len() >= 8, "the inn's placed lights: {}", lights.len());
        assert!(dir.is_some_and(|d| d.dimmer == 0.0), "{dir:?}");
        let mut st = State::new(1);
        st.insert(Entity::new(2001, Kind::Npc, DELPHINE, Vec3::new(-495.19, 155.0, 0.0), 3.125));
        let mut p = Entity::new(1001, Kind::Player, 0x14, Vec3::new(-1004.0, 600.0, 0.0), 0.0);
        p.set(flag::STATE_KNOWN, true);
        st.insert(p);
        // level 1, Sneak 15, a Nord
        st.ext.players.insert(1001, sk_sim::features::players::Reported { level: 1, sneak_skill: 15.0, race: 0x13746, ..Default::default() });
        let dd = find_catalog("detection.txt").and_then(|p| std::fs::read_to_string(p).ok()).map(|t| DetectData::parse(&t, &[0x13478])).unwrap_or_default();
        if dd.cell.is_none() || !wt.contains("\nNB ") {
            return; // no detection.txt, or an export without the bodies
        }
        // AI.md 11.7: Delphine at player level 1 is level 10 with Sneak 35
        assert_eq!(npc_sneak(&st, &wd, &dd, 0x13478), Ok(35.0));
        // every input from data: a level, computed (the player stands behind her, in the inn's light)
        let walking = detect(&st, &mut Open, &wd, &dd, &bases, 2001, 1001).expect("everything known");
        st.entities.get_mut(&1001).unwrap().set(flag::SNEAKING, true);
        let sneaking = detect(&st, &mut Open, &wd, &dd, &bases, 2001, 1001).unwrap();
        assert!(sneaking.0 <= walking.0, "sneaking is no easier to see: {sneaking:?} vs {walking:?}");
        // in front of her and close: detected
        st.entities.get_mut(&1001).unwrap().set(flag::SNEAKING, false);
        st.entities.get_mut(&1001).unwrap().pos = Vec3::new(-495.19, 30.0, 0.0);
        assert!(detect(&st, &mut Open, &wd, &dd, &bases, 2001, 1001).unwrap().0 > 0, "right in front of her");
        // mixed levels: the party's effective level floor((max + mean) / 2) scales her (coop-combat.md 4b): 1 and 39
        // give 29, her level 0.9 x 29 = 26 (within 10..30): a higher Sneak than at level 10
        let mut q = Entity::new(1002, Kind::Player, 0x14, Vec3::new(-1004.0, 600.0, 0.0), 0.0);
        q.set(flag::STATE_KNOWN, true);
        st.insert(q);
        st.ext.players.insert(1002, sk_sim::features::players::Reported { level: 39, ..Default::default() });
        assert!(npc_sneak(&st, &wd, &dd, 0x13478).unwrap() > 35.0);
        let acbs = dd.npcs[&0x13478].0;
        assert_eq!(sk_sim::ai::autocalc::level(&acbs, sk_sim::party::effective_level(&[1, 39]).unwrap()), 26);
    }

    #[test]
    fn server_drives_what_the_data_decides_and_nothing_else() {
        let r = Region::inn_with(&[], Some("/nonexistent"), None, false);
        assert!(r.driven_npcs().is_empty(), "no export: all legacy");
        let mut r = Region::inn_with(&[], Some("/nonexistent"), Some(PK), false);
        // her first package's condition is GetStage(MQ106): a quest not in the ledger is at stage 0 (the engine's answer),
        // so it fails and the schedule decides: InnServices at 10:00 (the session clock). Both are server-driven.
        assert_eq!(r.driven_npcs(), vec![DELPHINE, ORGNAR], "{:?}", r.legacy);
        // a condition on a reference the server has no facts for (GetDisabled on 0x71C2C) can't be decided: legacy
        let pk2 = PK.replace("C 0003D143 4064232b000000003a00000026290300000000000000000000000000ffffffff", "C 0003D143 000000000000803f2300000000000000000000000200000020c1c0700ffffffff");
        let r2 = Region::inn_full(&[], Some("/nonexistent"), Some(&pk2), Some(""), &BTreeMap::new(), false);
        assert!(r2.legacy.get(&DELPHINE).is_some_and(|w| w.contains("doesn't know")), "{:?}", r2.legacy);
        assert!(!r.driven(ROOM_DOOR));
        assert_eq!(r.lost_payload(), "00013485 00013486");
        // Orgnar is put on his package (a relayed server input) and holds his placed pose
        let mut out = Vec::new();
        r.advance(2.0, &mut out);
        assert!(out.iter().any(|o| matches!(o, Out::Relay(n, _) if n == "relay")));
        let e = r.state.entities.values().find(|e| e.form == ORGNAR).unwrap();
        assert_eq!((e.ai.mode, e.ai.target), (sk_sim::sim::mode::PACKAGE_HOLD, 0xB0D13), "no inputs exported: holds");
        assert_eq!((e.pos.x, e.pos.y), (-1312.75, 18.29));
        // with the package's inputs and the template's names: the decompiled Sandbox takes him to his lean marker
        let pk2 = format!("{PK}I 000B0D13 00 Location loc=0,BD056,256\nI 000B0D13 01 Bool b1\nI 000B0D13 05 Bool b1\nI 000B0D13 1F Bool b1\nI 000B0D13 1D Float f1\n\
D 000604EE 00 Location\nD 000604EE 01 Allow Eating\nD 000604EE 05 Allow Idle Markers\nD 000604EE 1D Energy\nD 000604EE 1F Allow Special Furniture\n");
        let mut r = Region::inn_with(&[], Some("/nonexistent"), Some(&pk2), false);
        let mut out = Vec::new();
        r.advance(6.0, &mut out);
        let e = r.state.entities.values().find(|e| e.form == ORGNAR).unwrap();
        assert!(e.has(flag::SEATED) && e.ai.target == 0x6DEB4, "{e:?}");
        let batch = out.iter().rev().find_map(|o| if let Out::Batch(b) = o { Some(b.clone()) } else { None }).unwrap();
        let n = u16::from_le_bytes([batch[10], batch[11]]) as usize;
        let orgnar = (0..n).map(|k| 12 + k * 23).find(|&o| u32::from_le_bytes(batch[o..o + 4].try_into().unwrap()) == ORGNAR).unwrap();
        assert_eq!(u32::from_le_bytes(batch[orgnar + 19..orgnar + 23].try_into().unwrap()), 0x6DEB4, "Orgnar's furniture field");
        // ... and the same seat as the server's fact (ledgered: late joiners and reloads get it), once per change
        let facts: Vec<(&str, u32, i32)> = out.iter().filter_map(|o| if let Out::Fact(c, f, v) = o { Some((*c, *f, *v)) } else { None }).filter(|f| f.1 == ORGNAR).collect();
        assert_eq!(facts.last(), Some(&("furn", ORGNAR, 0x6DEB4)), "{facts:?}");
        assert_eq!(facts.iter().filter(|f| f.2 == 0x6DEB4).count(), 1, "{facts:?}");
        assert!(facts.iter().all(|f| f.0 == "furn"), "no loadout: his own gear stands, no equip fact: {facts:?}");
    }

    /// X -> 0 -> X on one NPC's consecutive `furn` facts: a seat let go and taken again with nothing changed (round 464).
    pub(crate) fn furn_blips(out: &[Out]) -> Vec<(u32, i32)> {
        let mut seen: BTreeMap<u32, Vec<i32>> = BTreeMap::new();
        let mut blips = Vec::new();
        for o in out {
            if let Out::Fact("furn", f, v) = o {
                let h = seen.entry(*f).or_default();
                h.push(*v);
                if let [.., a, 0, b] = h.as_slice() {
                    if *a != 0 && a == b {
                        blips.push((*f, *a));
                    }
                }
            }
        }
        blips
    }

    fn run_to(r: &mut Region, from: f64, to: f64, out: &mut Vec<Out>) {
        let mut t = from;
        while t < to {
            t = (t + 1.0).min(to);
            r.advance(t, out);
        }
    }

    /// (round 464, `SK_SEAT_KEEP`) gym npc-place-inn: scene 000BCF05's action 13 put Orgnar on 000B0D13, the Sandbox he was already
    /// on in his chair, and when the scene stopped his own package (the same one) was chosen again. Each re-put took him off the
    /// brain and out of his activity: furn 6DEB4 -> 0 -> 6DEB4 within 3 ticks, and every game stood him up for ~4 s
    /// (diag-seat-timing-1207.md; 14 such blips in batch-1208-0045). A re-put on the Sandbox the brain already runs changes nothing.
    #[test]
    fn a_seated_npc_put_on_the_sandbox_it_already_runs_keeps_its_seat() {
        let pk2 = format!("{PK}I 000B0D13 00 Location loc=0,BD056,256\nI 000B0D13 01 Bool b1\nI 000B0D13 05 Bool b1\nI 000B0D13 1F Bool b1\nI 000B0D13 1D Float f1\n\
D 000604EE 00 Location\nD 000604EE 01 Allow Eating\nD 000604EE 05 Allow Idle Markers\nD 000604EE 1D Energy\nD 000604EE 1F Allow Special Furniture\n");
        let mut r = Region::inn_with(&[], Some("/nonexistent"), Some(&pk2), false);
        let mut out = Vec::new();
        run_to(&mut r, 0.0, 6.0, &mut out);
        let id = r.driven[&ORGNAR];
        assert!(r.state.entities[&id].has(flag::SEATED) && r.state.entities[&id].ai.target == 0x6DEB4);
        assert_eq!(r.active.get(&id), Some(&0xB0D13));
        let mut out = Vec::new();
        // the scene's action on his own package (SceneRun::package's put_on), then the scene's end (`end`: chosen again)
        r.scene_held.insert(ORGNAR, 0xB0D13);
        r.put_on(ORGNAR, id, 0xB0D13, &mut out);
        run_to(&mut r, 6.0, 9.0, &mut out);
        r.scene_held.remove(&ORGNAR);
        r.active.remove(&id);
        run_to(&mut r, 9.0, 12.0, &mut out);
        let furn: Vec<i32> = out.iter().filter_map(|o| if let Out::Fact("furn", f, v) = o { (*f == ORGNAR).then_some(*v) } else { None }).collect();
        assert!(!furn.contains(&0), "his seat never reads 0: {furn:?}");
        assert!(furn_blips(&out).is_empty(), "{:?}", furn_blips(&out));
        assert!(r.state.entities[&id].has(flag::SEATED) && r.state.entities[&id].ai.target == 0x6DEB4, "{furn:?} {:?}", r.state.entities[&id]);
        assert_eq!(r.active.get(&id), Some(&0xB0D13));
        // with the switch off: the old re-put (the blip), as before round 464
        r.seat_keep = false;
        let mut out = Vec::new();
        r.put_on(ORGNAR, id, 0xB0D13, &mut out);
        run_to(&mut r, 12.0, 16.0, &mut out);
        let furn: Vec<i32> = out.iter().filter_map(|o| if let Out::Fact("furn", f, v) = o { (*f == ORGNAR).then_some(*v) } else { None }).collect();
        assert_eq!(furn, vec![0, 0x6DEB4], "SK_SEAT_KEEP=0: the old blip (6DEB4 before it)");
    }

    #[test]
    fn a_driven_npc_given_a_loadout_has_its_weapon_as_a_fact() {
        let mut r = Region::inn(&[ORGNAR], Some("/nonexistent"));
        r.fighters.push(("13486".into(), "orgnar-iron-sword".into()));
        let mut out = Vec::new();
        r.advance(1.0, &mut out);
        let equips: Vec<i32> = out.iter().filter_map(|o| if let Out::Fact("equip", f, v) = o { (*f == ORGNAR).then_some(*v) } else { None }).collect();
        assert_eq!(equips, vec![0x12EB7], "the iron sword in his right hand, told once");
    }

    #[test]
    fn a_placed_held_npc_starts_and_stays_where_it_was_put_and_the_knock_comes_from_its_bearing() {
        let mut r = Region::inn(&[ORGNAR], Some("/nonexistent"));
        r.hold.insert(ORGNAR);
        r.place_driven(ORGNAR, [-220.0, -120.0, 0.0], 180.0);
        r.place_driven(0x00ABCDEF, [0.0, 0.0, 0.0], 0.0);   // (not driven: ignored)
        let id = r.driven[&ORGNAR];
        let mut out = Vec::new();
        r.advance(2.0, &mut out);
        let e = &r.state.entities[&id];
        assert!((e.pos.x + 220.0).abs() < 1.0 && (e.pos.y + 120.0).abs() < 1.0, "held where it was put: {:?}", e.pos);
        assert!((e.yaw.abs() - std::f32::consts::PI).abs() < 1e-3, "facing south: {}", e.yaw);
        let at = Vec3::new(-220.0, -120.0, 0.0);
        assert_eq!(knock_pusher(at, 180.0), Vec3::new(-220.0, -220.0, 0.0), "the default is the old point exactly");
        let n = knock_pusher(at, 0.0);
        assert!((n.x + 220.0).abs() < 1e-3 && (n.y + 20.0).abs() < 1e-3, "{n:?}");
        let e90 = knock_pusher(at, 90.0);
        assert!((e90.x + 120.0).abs() < 1e-3 && (e90.y + 120.0).abs() < 1e-3, "{e90:?}");
    }

    /// gym/npc-place-1: the server put every inn NPC at its placed reference whatever the checkpoint's saves said. The saves (every game's
    /// start) have Orgnar 50 units off his placed spot and Delphine outside in Riverwood (as the m8ck-cave saves have Embry): Orgnar starts at
    /// the saves' spot, Delphine is not in the inn at all (no entity, not driven, said why), and a game's hello is told only Orgnar.
    #[test]
    fn the_inn_npcs_start_where_the_saves_have_them_and_one_outside_is_not_in_the_inn() {
        use crate::savefile::{Place, Seeds};
        let mut r = Region::inn_with(&[ORGNAR, DELPHINE], Some("/nonexistent"), None, false);
        let (o, d) = (r.driven[&ORGNAR], r.driven[&DELPHINE]);
        assert_eq!((r.state.entities[&o].pos.x, r.state.entities[&d].pos.x), (-1312.75, -495.19), "before: their placed spots");
        let world = "T 00013486 ACHR\nT 00013485 ACHR\nC 000133C6 0001CB8C 00000000 1 0 0 0\nC 00009001 00000000 0000003C 0 5 -11 0\n\
R 00013486 00013479 000133C6 -1312.75 18.29 0.0 0 0 1.7832\nR 00013485 00013478 000133C6 -495.19 155.0 0.0 0 0 3.125\n";
        let p = |space, x: f32, y: f32, yaw| Place { space, pos: [x, y, 0.0], yaw };
        let save = || -> BTreeMap<u32, Place> { [(ORGNAR, p(INN_CELL, -1261.7, 21.1, 1.783)), (DELPHINE, p(0x3C, 23097.0, -44532.6, 2.408))].into_iter().collect() };
        let (seeds, _) = Seeds::from_saves(vec![("Bjorn.ess".into(), save()), ("Freya.ess".into(), save()), ("host.ess".into(), save())], Some(world));
        let (gone, log) = r.seed_places(&seeds);
        println!("{}", log.join("\n"));
        assert_eq!(gone, vec![DELPHINE]);
        let e = &r.state.entities[&o];
        assert!((e.pos.x + 1261.7).abs() < 0.01 && (e.pos.y - 21.1).abs() < 0.01 && (e.yaw - 1.783).abs() < 1e-4, "Orgnar at the saves' spot: {:?}", e.pos);
        assert!(!r.driven(DELPHINE) && !r.state.entities.values().any(|e| e.form == DELPHINE), "Delphine is not in the inn");
        assert!(r.legacy[&DELPHINE].contains("the saves have it in 0000003C"), "{:?}", r.legacy.get(&DELPHINE));
        let mut out = Vec::new();
        r.hello(7, &sk_sim::sim_hash_hex(), &mut out);
        let told: Vec<&String> = out.iter().filter_map(|o| match o { Out::ToGame(7, n, p) if n == "driven" => Some(p), _ => None }).collect();
        assert!(told.iter().all(|p| !p.contains("13485")) && told.iter().any(|p| p.contains("13486")), "{told:?}");
        // and no seeds: nothing moves
        let mut r2 = Region::inn_with(&[ORGNAR], Some("/nonexistent"), None, false);
        assert!(r2.seed_places(&Seeds::default()).0.is_empty());
        assert_eq!(r2.state.entities[&r2.driven[&ORGNAR]].pos.x, -1312.75);
    }

    #[test]
    fn a_story_npc_lost_to_physical_play_is_put_back_where_it_stood_for_every_game_and_its_death_then_is_refused() {
        // (storyragdoll.rs: grabbed, knocked and dragged like anyone; never lost or killed by it)
        // (the inn's collision: the NPC stands on its floor; skipped where the cell cache isn't on this machine)
        if sk_sim::npz::find_cell(sk_sim::npz::INN_SITE).is_none() {
            return;
        }
        let mut r = Region::inn(&[ORGNAR], None);
        r.place_driven(ORGNAR, [-220.0, -120.0, 0.0], 180.0);
        r.set_story_protected(&[ORGNAR]);
        let id = r.driven[&ORGNAR];
        let mut out = Vec::new();
        r.advance(1.0, &mut out);
        let stood = r.state.entities[&id].pos;
        assert!(r.state.entities[&id].has(flag::GROUNDED), "standing on the inn's floor");
        assert!(!r.story_keeps_physical(ORGNAR), "standing: the Story Guardian's ordinary rule");
        // knocked down and thrown off a ledge (as the sim's ragdoll would: the flag, the body 4 m lower)
        r.state.entities.get_mut(&id).unwrap().set(flag::RAGDOLL, true);
        r.advance(1.5, &mut out);
        assert!(r.story_keeps_physical(ORGNAR), "a death while down is physical play's: refused");
        {
            let e = r.state.entities.get_mut(&id).unwrap();
            e.set(flag::RAGDOLL, false);
            e.pos = Vec3::new(stood.x + 300.0, stood.y, stood.z - 4.0 * 70.0);
            e.set(flag::GROUNDED, true);
        }
        out.clear();
        r.advance(1.6, &mut out);
        assert!(out.iter().any(|o| matches!(o, Out::Relay(n, _) if n == "relay")), "the put-back is relayed to every game: {out:?}");
        let e = &r.state.entities[&id];
        // (back on its floor, 4 m up from where it lay, and walking its package on from where it stood: within a second's walk)
        assert!((e.pos.x - stood.x).abs() < 60.0 && (e.pos.y - stood.y).abs() < 60.0 && (e.pos.z - stood.z).abs() < 5.0, "put back where it stood: {:?} vs {stood:?}", e.pos);
        assert!(r.story_keeps_physical(ORGNAR), "just up: still the play's");
        // an unprotected NPC is not guarded
        r.set_story_protected(&[]);
        assert!(!r.story_keeps_physical(ORGNAR));
    }

    #[test]
    fn a_story_npcs_lethal_sim_blow_is_a_knock_down_he_stays_down_and_gets_up_never_dead() {
        // (the coordinator's rule, ragdoll.md "Blend and sync, round 6": simhost's `keep_story_down`, as fights.rs keep_down)
        if sk_sim::npz::find_cell(sk_sim::npz::INN_SITE).is_none() {
            return;
        }
        let run = |protect: bool| {
            let mut r = Region::inn(&[ORGNAR, DELPHINE], None);
            r.fighters.push(("13486".into(), "orgnar-iron-sword".into()));
            r.fighters.push(("13485".into(), "orgnar-iron-sword".into()));
            r.hold.insert(ORGNAR);
            r.hold.insert(DELPHINE);
            r.place_driven(ORGNAR, [-220.0, -60.0, 0.0], 180.0);
            r.place_driven(DELPHINE, [-220.0, -140.0, 0.0], 0.0);
            if protect {
                r.set_story_protected(&[ORGNAR]);
            }
            let (o, d) = (r.driven[&ORGNAR], r.driven[&DELPHINE]);
            let mut out = Vec::new();
            r.advance(1.0, &mut out);
            assert!(r.state.ext.combat.fighters.contains_key(&o) && r.state.ext.combat.fighters.contains_key(&d), "both armed");
            let full = r.state.entities[&o].health;
            // two good blows from now: the first leaves him at 1, the second is lethal
            let mut secs = 1.0;
            let (mut dead_ticks, mut knocked, mut down_at, mut up_at) = (0, false, None, None);
            for k in 0..(30.0 * TICK_HZ as f64) as usize {
                if k % (2 * TICK_HZ as usize) == 0 && !knocked {
                    if let Some(e) = r.state.entities.get_mut(&o) {
                        e.health = e.health.min(1.0);
                    }
                    let i = r.stamp_server(combat::op::Swing { entity: d, target: o }.into());
                    r.relay(&mut out, &i, 0, 0);
                }
                secs += 1.0 / TICK_HZ as f64;
                r.advance(secs, &mut out);
                let e = &r.state.entities[&o];
                dead_ticks += e.has(flag::DEAD) as u32;
                if let Some(rg) = r.state.ext.ragdolls.get(&o) {
                    if !knocked {
                        knocked = true;
                        down_at = Some(secs);
                        if protect {
                            assert!(rg.knocked, "a knock-down, not a corpse");
                            assert!(rg.down_min as f32 * sk_sim::sim::DT >= sk_sim::phys::DOWN_MIN_S, "the floor: {}", rg.down_min);
                            assert!(e.health >= 1.0 && e.health <= full * 0.25 + 1.0, "health floored at a quarter: {} of {full}", e.health);
                        }
                    }
                } else if knocked && up_at.is_none() {
                    up_at = Some(secs);
                }
            }
            (dead_ticks, knocked, down_at, up_at)
        };
        let (dead, knocked, down, up) = run(true);
        assert!(knocked, "the lethal blow knocked him down");
        assert_eq!(dead, 0, "never dead on the server, so on no screen");
        let (down, up) = (down.unwrap(), up.expect("he got up"));
        assert!(up - down >= sk_sim::phys::DOWN_MIN_S as f64, "down {:.2} s", up - down);
        assert!(up - down <= 25.0, "up in time: {:.2} s", up - down);
        // (and unprotected, the same blow kills him: the rule is the story's, not the blow's)
        let (dead, knocked, _, _) = run(false);
        assert!(knocked && dead > 0, "an unprotected NPC dies of it");
    }

    #[test]
    fn a_protected_story_npc_with_no_loadout_is_kept_too_never_dead_of_a_blow() {
        // (mq-run round 122, leg 6: Delphine, protected but unarmed, struck dead in the inn by blows meant for a cultist)
        if sk_sim::npz::find_cell(sk_sim::npz::INN_SITE).is_none() {
            return;
        }
        let run = |protect: bool, kept_unarmed: bool| {
            let mut r = Region::inn(&[ORGNAR, DELPHINE], None);
            r.kept_unarmed = kept_unarmed;
            r.fighters.push(("13486".into(), "orgnar-iron-sword".into()));
            r.hold.insert(ORGNAR);
            r.hold.insert(DELPHINE);
            r.place_driven(ORGNAR, [-220.0, -60.0, 0.0], 180.0);
            r.place_driven(DELPHINE, [-220.0, -140.0, 0.0], 0.0);
            if protect {
                r.set_story_protected(&[DELPHINE]);
            }
            let (o, d) = (r.driven[&ORGNAR], r.driven[&DELPHINE]);
            let mut out = Vec::new();
            r.advance(1.0, &mut out);
            let kept = r.state.ext.combat.fighters.get(&d).is_some_and(|f| f.stats.kept);
            let mut secs = 1.0;
            let mut dead_ticks = 0;
            for k in 0..(10.0 * TICK_HZ as f64) as usize {
                if k % (2 * TICK_HZ as usize) == 0 {
                    if let Some(e) = r.state.entities.get_mut(&d) {
                        e.health = e.health.min(1.0);
                    }
                    let i = r.stamp_server(combat::op::Swing { entity: o, target: d }.into());
                    r.relay(&mut out, &i, 0, 0);
                }
                secs += 1.0 / TICK_HZ as f64;
                r.advance(secs, &mut out);
                dead_ticks += r.state.entities[&d].has(flag::DEAD) as u32;
            }
            (kept, dead_ticks)
        };
        let (kept, dead) = run(true, true);
        assert!(kept, "a protected NPC with no loadout is given the default one, kept, before any blow");
        assert_eq!(dead, 0, "never dead on the server, so on no screen");
        let (kept, dead) = run(true, false);
        assert!(!kept && dead > 0, "before (SK_KEEP_UNARMED=0): the unarmed one dies of it");
        let (kept, dead) = run(false, true);
        assert!(!kept && dead > 0, "an unprotected NPC dies of it: the rule is the story's");
    }

    #[test]
    fn a_swing_at_a_non_foe_lands_only_where_the_players_own_game_struck_it() {
        // (mq-run round 125, leg 6, batch-1130-0338: Freya's swings at a Cultist her game ran, which the sim does not have, were sent at
        // Delphine, the nearest server-driven actor, and landed on her in the sim; one, 03:43:00.877, with no engine hit on her at all)
        if sk_sim::npz::find_cell(sk_sim::npz::INN_SITE).is_none() {
            return;
        }
        // players 1..=3 beside Delphine; `swings` the players who swing at her, `struck` those whose game reports its engine struck her,
        // `foe` her sim fight is with player 1 first; returns her health lost, the swings still held and the drops told (`drop <local>`)
        let run = |rule: bool, swings: &[u16], struck: &[u16], foe: bool| {
            let mut r = Region::inn(&[DELPHINE], None);
            r.blow_seen_rule = rule;
            r.hold.insert(DELPHINE);
            r.place_driven(DELPHINE, [-220.0, -140.0, 0.0], 0.0);
            let d = r.driven[&DELPHINE];
            let mut out = Vec::new();
            for (k, p) in [1u16, 2, 3].into_iter().enumerate() {
                r.pose(p, INN_CELL, [-260.0 + 40.0 * k as f32, -70.0, 0.0]);
                r.hello(p, &sk_sim::sim_hash_hex(), &mut out);
            }
            let mut secs = 0.5;
            r.advance(secs, &mut out);
            if foe {
                r.combat.engage(d, PLAYER_ENTITY_BASE + 1);
            }
            let before = r.state.entities[&d].health;
            out.clear();
            for &p in swings {
                let mut w = sk_sim::codec::W::default();
                let a = combat::op::Attack { entity: 0, target: d, kind: 0, left: false };
                Input { tick: r.state.tick + 2, seq: p as u64, client: p as u32, kind: a.into() }.encode(&mut w);
                r.input(p, &format!("{} {}", hex(&w.b), 10 + p), &mut out);
            }
            for _ in 0..8 {
                secs += 1.0 / TICK_HZ as f64;
                r.advance(secs, &mut out);
            }
            for &p in struck {
                assert!(r.blow_seen(p, DELPHINE, &mut out), "Delphine is the region's");
            }
            for _ in 0..(2 * TICK_HZ) {
                secs += 1.0 / TICK_HZ as f64;
                r.advance(secs, &mut out);
            }
            let resyncs = out.iter().filter(|o| matches!(o, Out::ToGame(_, n, _) if n == "drop")).count();
            (before - r.state.entities[&d].health, r.blows_waiting().0, resyncs)
        };
        let (lost, held, resyncs) = run(true, &[3], &[], false);
        assert!(lost.abs() < 0.01 && held == 0, "a swing at a non-foe its game never struck: no harm in the sim, not held for ever ({lost}, {held})");
        assert_eq!(resyncs, 1, "the swinging game, which predicted it, is told to take its copy out (`drop`), not sent the region again");
        let (lost, _, resyncs) = run(true, &[3], &[3], false);
        assert!(lost > 1.0 && resyncs == 0, "its game's engine struck her (the engine's rule: the player's melee hits whoever is nearest, a friend too): it lands ({lost})");
        let (lost, held, _) = run(true, &[1, 2, 3], &[], false);
        assert!(lost.abs() < 0.01 && held == 0, "three players' swings, none struck in their games: no harm ({lost})");
        let (one, _, _) = run(true, &[1, 2, 3], &[2], false);
        let (three, _, _) = run(true, &[1, 2, 3], &[1, 2, 3], false);
        assert!(one > 1.0 && three > one * 2.0, "each blow is its own game's: one struck lands once ({one}), three struck land three times ({three})");
        let (lost, _, _) = run(true, &[3], &[], true);
        assert!(lost > 1.0, "a foe of the party (her sim fight is with a player): the sim's hit frame decides, no report needed ({lost})");
        let (lost, _, _) = run(false, &[3], &[], false);
        assert!(lost > 1.0, "SK_BLOW_SEEN=0 (the run): the swing lands on the non-foe with no engine strike ({lost})");
    }

    /// mq-run round 188 (melee-orgnar FAIL on f50c0bb3, batch-1201-1749): the host swung at Orgnar (no foe of the party) six times;
    /// two of its swings its engine never struck (a power swing its sim predicted as a miss, a light one predicted as a hit) were held
    /// by the blow-seen rule and dropped, and the server sent the host the region again. The host's sim was replaced, but its held
    /// combat outcomes from the abandoned run (the predicted miss and the predicted hit 15.4 -> 3.3) were flushed as the server's,
    /// so the host said `combat: player#1 hit 00013486 for 15.4 -> health 3.3` for a blow the server never made, and Bjorn and Freya
    /// (rightly) did not. Three games, the host swinging with struck / not-struck blows, delivery with per-game latency and jitter:
    /// every game says the same settled hit lines, and the host's are the server's.
    #[test]
    fn a_dropped_swing_never_shows_as_the_servers_hit_in_the_swingers_game() {
        use sk_sim::client::{Combat, Effect, Own, SimClient};
        for seed in 1u64..=6 {
            let mut r = Region::inn(&[ORGNAR], Some("/nonexistent"));
            r.blow_seen_rule = true;
            r.hold.insert(ORGNAR);
            r.place_driven(ORGNAR, [-760.0, -240.0, 0.0], 180.0);
            let mut cs: Vec<SimClient> = (0..3).map(|_| SimClient::new(None)).collect();
            let mut out = Vec::new();
            // (deliver at, to: 1..=3 a game / 0 the server from `from`, from, name, payload); each direction's channel is ordered
            let mut wire: Vec<(f64, u16, u16, String, String)> = Vec::new();
            let mut rng = seed.wrapping_mul(0x9E37_79B9_7F4A_7C15);
            let mut jitter = move || {
                rng ^= rng << 13;
                rng ^= rng >> 7;
                rng ^= rng << 17;
                (rng % 1000) as f64 / 1000.0
            };
            let base = [0.0, 0.025, 0.045, 0.035];
            let mut last_at = [0.0f64; 8];
            let mut send = |wire: &mut Vec<(f64, u16, u16, String, String)>, now: f64, to: u16, from: u16, n: String, p: String, j: f64| {
                let lane = if to == 0 { 4 + from as usize } else { to as usize };
                let at = (now + base[(to.max(from)) as usize] + 0.04 * j).max(last_at[lane]);
                last_at[lane] = at;
                wire.push((at, to, from, n, p));
            };
            let mut t = 0.0;
            for p in 1u16..=3 {
                r.pose(p, INN_CELL, [-760.0 + 40.0 * (p as f32 - 2.0), -300.0, 0.0]);
                let h = cs[p as usize - 1].hello(t);
                r.hello(p, &h, &mut out);
            }
            // the host's swings: (at s, kind, its engine struck Orgnar)
            let swings = [(1.0, 0u8, true), (3.0, 1, false), (5.0, 0, false), (7.0, 0, true), (9.0, 0, true)];
            let mut next = 0;
            let mut strikes: Vec<f64> = Vec::new();
            while t < 13.0 {
                t += 0.01;
                if next < swings.len() && t >= swings[next].0 {
                    let (_, kind, struck) = swings[next];
                    assert!(cs[0].attack(ORGNAR, kind, false, t), "the host's attack goes out");
                    if struck {
                        strikes.push(t + 0.35); // its HitSync's report, a hit frame after the swing
                    }
                    next += 1;
                }
                r.advance(t, &mut out);
                strikes.retain(|&at| {
                    if t >= at {
                        assert!(r.blow_seen(1, ORGNAR, &mut out));
                        false
                    } else {
                        true
                    }
                });
                for o in out.drain(..) {
                    match o {
                        Out::Relay(n, p) => {
                            for g in 1u16..=3 {
                                let j = jitter();
                                send(&mut wire, t, g, 0, n.clone(), p.clone(), j);
                            }
                        }
                        Out::ToGame(g, n, p) if (1..=3).contains(&g) => {
                            let j = jitter();
                            send(&mut wire, t, g, 0, n, p, j);
                        }
                        _ => {}
                    }
                }
                for (i, c) in cs.iter_mut().enumerate() {
                    for (n, p) in c.take_outgoing() {
                        let j = jitter();
                        send(&mut wire, t, 0, i as u16 + 1, n, p, j);
                    }
                }
                wire.sort_by(|a, b| a.0.partial_cmp(&b.0).unwrap());
                while wire.first().is_some_and(|w| w.0 <= t) {
                    let (_, to, from, n, p) = wire.remove(0);
                    if to == 0 {
                        match n.as_str() {
                            "in" => r.input(from, &p, &mut out),
                            "ping" => out.push(Out::ToGame(from, "pong".into(), p)),
                            "resync" => {
                                r.resync_asked(from, &p, &mut out);
                            }
                            _ => {}
                        }
                    } else {
                        cs[to as usize - 1].on_event(&n, &p, t);
                    }
                }
                for c in cs.iter_mut() {
                    c.update(t);
                }
            }
            // every game's settled hit lines on Orgnar (what Sim.cpp says without "our prediction: "), its player named by client id
            let lines: Vec<Vec<String>> = cs
                .iter_mut()
                .enumerate()
                .map(|(i, c)| {
                    c.take_effects()
                        .into_iter()
                        .filter_map(|e| match e {
                            Effect::Combat(Combat::Hit { by, target: ORGNAR, damage, health, .. }) | Effect::Own(Combat::Hit { by, target: ORGNAR, damage, health, .. }, Own::Settled) => {
                                let who = if by == 0x14 { i as u32 + 1 } else { by & !sk_sim::client::PLAYER_FORM };
                                Some(format!("player#{who} hit for {damage:.1} -> health {health:.1}"))
                            }
                            _ => None,
                        })
                        .collect()
                })
                .collect();
            assert_eq!(lines[0].len(), 3, "seed {seed}: the three struck blows land, the two never struck don't: {:?}", lines[0]);
            assert_eq!(lines[0], lines[1], "seed {seed}: the host and Bjorn say different hits");
            assert_eq!(lines[0], lines[2], "seed {seed}: the host and Freya say different hits");
        }
    }

    #[test]
    fn a_games_grip_is_its_own_players_whatever_entity_it_claims() {
        let mut r = Region::inn(&[ORGNAR], Some("/nonexistent"));
        let mut out = Vec::new();
        r.pose(3, INN_CELL, [-767.0, -300.0, 0.0]);
        r.hello(3, &sk_sim::sim_hash_hex(), &mut out);
        let mut w = sk_sim::codec::W::default();
        let g = ragdoll::op::Grip { entity: 4242, hand: 1, kind: ragdoll::op::GRAB, target: r.driven[&ORGNAR], body: 0, point: Vec3::ZERO, pos: Vec3::ZERO, vel: Vec3::ZERO };
        Input { tick: r.state.tick + 3, seq: 99, client: 9, kind: g.into() }.encode(&mut w);
        out.clear();
        r.input(3, &format!("{} 5", hex(&w.b)), &mut out);
        let Some(Out::Relay(_, p)) = out.first() else { panic!("relayed: {out:?}") };
        let raw = unhex(p.split(' ').next().unwrap()).unwrap();
        let i = Input::decode(&mut sk_sim::codec::R::new(&raw)).unwrap();
        assert_eq!(i.client, 3);
        assert_eq!(i.kind.get::<ragdoll::op::Grip>().map(|g| g.entity), Some(PLAYER_ENTITY_BASE + 3));
    }

    #[test]
    fn a_scene_step_waits_again_when_a_game_leaves_before_it() {
        // batch-1122-1754 sim-ragdoll-knock: two of three games relaunched after their hellos; the knock fired with one game in
        let mut r = Region::inn(&[], Some("/nonexistent"));
        r.knocks.push((5.0, 0x13486, 2, 180.0, 5.0));
        let mut out = Vec::new();
        for (p, id) in [(1u16, 1001u32), (2, 1002)] {
            let mut e = Entity::new(id, Kind::Player, 0x14, Vec3::new(-600.0, -500.0, 0.0), 0.0);
            e.client = p.into();
            r.state.insert(e);
            r.players.insert(p, id);
            r.pose(p, INN_CELL, [-600.0, 0.0, 0.0]);
        }
        let run_to = |r: &mut Region, t: f64, out: &mut Vec<Out>| {
            let mut s = 0.5;
            while s <= t {
                r.advance(s, out);
                s += 0.5;
            }
        };
        run_to(&mut r, 1.0, &mut out);
        assert_eq!(r.knocks.len(), 1, "not due yet");
        r.leave(2, &mut out);
        run_to(&mut r, 8.0, &mut out);
        assert_eq!(r.knocks.len(), 1, "one game in: the step waits for two again (it would have fired at 6 s)");
        r.players.insert(2, 1002);
        r.pose(2, INN_CELL, [-600.0, 0.0, 0.0]);
        run_to(&mut r, 12.5, &mut out);
        assert_eq!(r.knocks.len(), 1, "two again at 8 s: due at 13 s");
        run_to(&mut r, 14.0, &mut out);
        assert!(r.knocks.is_empty(), "fired 5 s after the two were back");
    }

    #[test]
    fn hello_refuses_a_different_sim_and_welcomes_the_same() {
        let mut r = Region::inn(&[ORGNAR], Some("/nonexistent"));
        let mut out = Vec::new();
        r.hello(7, "0123456789abcdef", &mut out);
        assert!(matches!(&out[0], Out::Refuse(7, why) if why.contains("update the plugin")));
        out.clear();
        r.hello(7, &sk_sim::sim_hash_hex(), &mut out);
        assert!(out.iter().any(|o| matches!(o, Out::ToGame(7, n, _) if n == "ok")));
        assert!(out.iter().any(|o| matches!(o, Out::ToGame(7, n, _) if n == "snap")));
    }

    /// The simserver suite's rare hash mismatch at 150 ms and 1% loss: a game says hello while the server doesn't know its space
    /// (its first pose lost or behind the hello), so the broadcast relays skip it, its own Join (pending, not in the snapshot)
    /// among them, and another game's input stamped a few ticks ahead. With the pending inputs told after its snapshot, its sim
    /// follows the server's: every hash matches.
    #[test]
    fn a_game_the_relays_missed_gets_the_pending_inputs_after_its_snapshot() {
        let mut r = Region::inn(&[ORGNAR, DELPHINE, ROOM_DOOR], Some("/nonexistent"));
        let mut out = Vec::new();
        r.pose(5, INN_CELL, [-720.0, -300.0, 0.0]);
        r.hello(5, &sk_sim::sim_hash_hex(), &mut out);
        r.advance(0.2, &mut out);
        // game 5's input for a tick the server hasn't run: pending
        let mut w = sk_sim::codec::W::default();
        Input { tick: r.state.tick + 4, seq: 1, client: 5, kind: InputKind::Move { entity: 0, fwd: 1.0, strafe: 0.0, yaw: 0.5, run: false } }.encode(&mut w);
        r.input(5, &format!("{} 1", hex(&w.b)), &mut out);
        // game 3's hello, its space unknown: it gets what is sent to it alone, none of the broadcast relays
        out.clear();
        r.hello(3, &sk_sim::sim_hash_hex(), &mut out);
        let mut p: Option<sk_sim::predict::Predictor> = None;
        let feed = |p: &mut Option<sk_sim::predict::Predictor>, name: &str, payload: &str| match name {
            "snap" => *p = Some(sk_sim::predict::Predictor::new(State::decode(&unhex(payload).unwrap()).unwrap())),
            "relay" => {
                let raw = unhex(payload.split(' ').next().unwrap()).unwrap();
                p.as_mut().unwrap().apply(Input::decode(&mut sk_sim::codec::R::new(&raw)).unwrap());
            }
            _ => {}
        };
        for o in &out {
            if let Out::ToGame(3, n, payload) = o {
                feed(&mut p, n, payload);
            }
        }
        assert!(p.is_some(), "a snapshot");
        // from now on it is in the region: every broadcast reaches it; the server's hashes are checked as they come
        r.pose(3, INN_CELL, [-767.0, -300.0, 0.0]);
        let (mut checks, mut bad) = (0, 0);
        for k in 1..=40 {
            out.clear();
            r.advance(0.2 + 0.05 * k as f64, &mut out); // (seconds since the server started)
            for o in &out {
                let (Out::Relay(n, payload) | Out::ToGame(3, n, payload)) = o else { continue };
                if n == "hash" {
                    let mut it = payload.split(' ');
                    let (t, h): (Tick, u64) = (it.next().unwrap().parse().unwrap(), u64::from_str_radix(it.next().unwrap(), 16).unwrap());
                    let pr = p.as_mut().unwrap();
                    while pr.state.tick < t {
                        pr.step(1);
                    }
                    checks += 1;
                    bad += (pr.hash_at(t) != Some(h)) as u32;
                } else {
                    feed(&mut p, n, payload);
                }
            }
        }
        assert!(checks >= 2, "{checks} hash checks");
        assert_eq!(bad, 0, "{bad} of {checks} hashes differ: the game missed inputs that were pending at its snapshot");
    }

    /// mq-run round 30 (sim-ragdoll-knock, the host's every hash check mismatched): the host said hello while the server was busy, so
    /// its `ok` came 3 s after its hello and the game took 3 s for its round trip; its sim ran ~3 s ahead of the server's. The next two
    /// games' Joins, stamped at the server's tick, reached it older than its 108 ticks of history: dropped, and its sim parted from
    /// the server's for good. Now the game asks for the region again (`resync`) and every hash it judges matches.
    #[test]
    fn a_game_far_ahead_of_the_server_asks_for_the_region_again_and_never_parts_from_it() {
        let mut r = Region::inn(&[ORGNAR, DELPHINE, ROOM_DOOR], Some("/nonexistent"));
        let mut c = sk_sim::client::SimClient::new(None);
        let mut out = Vec::new();
        let hello = c.hello(0.0); // sent at 0; the server is busy until 3 s
        let mut s = 0.05;
        while s < 3.0 {
            r.advance(s, &mut out);
            s += 0.05;
        }
        out.clear();
        r.pose(1, INN_CELL, [-720.0, -300.0, 0.0]);
        r.hello(1, &hello, &mut out);
        let deliver = |c: &mut sk_sim::client::SimClient, out: &mut Vec<Out>, t: f64| {
            for o in out.drain(..) {
                match o {
                    Out::Relay(n, p) | Out::ToGame(1, n, p) => c.on_event(&n, &p, t),
                    _ => {}
                }
            }
        };
        deliver(&mut c, &mut out, 3.0);
        assert!(c.ready(), "following and predicting: the same (open) world");
        let mut t = 3.0;
        while t < 12.0 {
            t += 0.05;
            r.advance(t, &mut out);
            if (t - 4.0).abs() < 0.026 {
                // the next game says hello: its Join is stamped at the server's tick
                r.pose(2, INN_CELL, [-760.0, -300.0, 0.0]);
                r.hello(2, &sk_sim::sim_hash_hex(), &mut out);
                out.retain(|o| !matches!(o, Out::ToGame(2, _, _)));
            }
            deliver(&mut c, &mut out, t);
            c.update(t);
            for (n, p) in c.take_outgoing() {
                match n.as_str() {
                    "ping" if t >= 7.0 => out.push(Out::ToGame(1, "pong".into(), p)), // (busy: no pong before 7 s)
                    "resync" => {
                        r.resync_asked(1, &p, &mut out);
                    }
                    _ => {}
                }
            }
        }
        assert!(c.stats.hash_checks >= 8, "{} hash checks", c.stats.hash_checks);
        assert!(c.stats.resyncs >= 1, "the Join fell behind the game's history: it asked for the region again");
        assert_eq!(c.stats.hash_mismatches, 0, "{} of {} hash checks mismatched: the game's sim parted from the server's", c.stats.hash_mismatches, c.stats.hash_checks);
        assert!(!c.resyncing());
    }

    #[test]
    fn driven_npcs_are_batched_and_inputs_are_restamped_as_the_sender() {
        let mut r = Region::inn(&[ORGNAR, DELPHINE, ROOM_DOOR], Some("/nonexistent"));
        assert_eq!(r.lost_payload(), "00013485 00013486");
        let mut out = Vec::new();
        r.pose(3, INN_CELL, [-767.0, -300.0, 0.0]);
        r.hello(3, &sk_sim::sim_hash_hex(), &mut out);
        r.advance(0.2, &mut out);
        let batch = out.iter().find_map(|o| if let Out::Batch(b) = o { Some(b.clone()) } else { None }).expect("a batch");
        assert_eq!(u16::from_le_bytes([batch[0], batch[1]]), MSG_NPC_BATCH);
        assert_eq!(u16::from_le_bytes([batch[10], batch[11]]), 2);
        assert_eq!(batch.len(), 12 + 2 * 23);
        // the game claims another entity and client: the server uses its own
        let mut w = sk_sim::codec::W::default();
        Input { tick: r.state.tick + 3, seq: 99, client: 9, kind: InputKind::Activate { entity: 4242, target: 500 } }.encode(&mut w);
        out.clear();
        r.input(3, &format!("{} 5", hex(&w.b)), &mut out);
        let Some(Out::Relay(n, p)) = out.first() else { panic!("relayed") };
        assert_eq!(n, "relay");
        let parts: Vec<&str> = p.split(' ').collect();
        assert_eq!((parts[1], parts[2]), ("3", "5"));
        let raw = unhex(parts[0]).unwrap();
        let mut rd = sk_sim::codec::R::new(&raw);
        let i = Input::decode(&mut rd).unwrap();
        assert_eq!(i.client, 3);
        assert!(matches!(i.kind, InputKind::Activate { entity, target: 500 } if entity == PLAYER_ENTITY_BASE + 3));
        // the door opens for the player at its stamped tick
        out.clear();
        r.advance(0.5, &mut out);
        assert!(out.iter().any(|o| matches!(o, Out::Relay(n, p) if n == "door" && p.starts_with("000E3A7B 1"))), "{out:?}");
    }

    /// (r1138, doorpress.rs) Three players at a room's door in the inn's region, with the state ledger beside it, as main.rs joins them:
    /// `use_` is one player's use (its game's Activate, `ahead` ticks ahead of the server's, then the state its game shows), `follow` the
    /// once-a-second pass, `run` the ticks. The ledger's value and how often it changed are what every game is told.
    struct DoorRig {
        r: Region,
        pipe: crate::statepipe::Pipe,
        value: i32,
        flips: Vec<(u64, i32)>,
        dropped: Vec<u16>,
        n: u32,
    }

    impl DoorRig {
        const DOOR: u32 = ROOM_DOOR; // (the inn door every build of the region has: no export needed)

        fn new(on: bool) -> DoorRig {
            let mut r = Region::inn(&[Self::DOOR], Some("/nonexistent"));
            r.door_press.on = on;
            let id = r.driven[&Self::DOOR];
            let at = r.state.entities[&id].pos;
            let mut out = Vec::new();
            for p in 1..=3u16 {
                r.pose(p, INN_CELL, [at.x - 60.0 + 30.0 * p as f32, at.y + 117.0, at.z]);
                r.hello(p, &sk_sim::sim_hash_hex(), &mut out);
            }
            let mut g = DoorRig { r, pipe: crate::statepipe::Pipe::open(None, 1), value: 0, flips: Vec::new(), dropped: Vec::new(), n: 0 };
            g.run(60);
            g
        }

        fn took(&mut self) {
            let v = self.pipe.fact("door", Self::DOOR).map_or(0, |f| f.0);
            if v != self.value {
                self.value = v;
                self.flips.push((self.r.state.tick, v));
            }
        }

        fn sent(&mut self, out: Vec<Out>) {
            for o in out {
                match o {
                    Out::Relay(n, p) if n == "door" && p.starts_with("000E3A7B ") => {
                        let open = p.split(' ').nth(1).unwrap().parse().unwrap();
                        self.pipe.set_by_server_npc("door", Self::DOOR, open, 0, self.r.state.tick as f64 / 54.0, INN_CELL, INN_CELL);
                        self.took();
                    }
                    Out::ToGame(p, n, _) if n == "drop" => self.dropped.push(p),
                    _ => {}
                }
            }
        }

        fn run(&mut self, ticks: u64) {
            let end = self.r.state.tick + ticks;
            while self.r.state.tick < end {
                let mut out = Vec::new();
                self.r.tick(self.r.state.tick as f64 / 54.0, &mut out);
                self.sent(out);
            }
        }

        fn activate(&mut self, p: u16, pressed: u64) {
            let mut w = sk_sim::codec::W::default();
            let target = self.r.driven[&Self::DOOR];
            Input { tick: pressed, seq: 1, client: p as u32, kind: InputKind::Activate { entity: 0, target } }.encode(&mut w);
            let mut out = Vec::new();
            self.r.input(p, &format!("{} 1", hex(&w.b)), &mut out);
            self.sent(out);
        }

        fn says(&mut self, p: u16, open: i32) -> bool {
            if self.r.door_echo(p, Self::DOOR, open != 0) {
                return false;
            }
            self.n += 1;
            let l = format!("door {:08X} {open} p 00000014 000133C6 000133C6 {}", Self::DOOR, self.n);
            self.pipe.on_change(p, &l, self.r.state.tick as f64 / 54.0, Default::default());
            self.took();
            true
        }

        fn follow(&mut self) {
            let v = self.pipe.fact("door", Self::DOOR).map(|f| f.0 != 0);
            let mut out = Vec::new();
            self.r.follow_door_facts(|f| (v.filter(|_| f == Self::DOOR), None), &mut out);
            self.sent(out);
        }

        fn values(&self) -> Vec<i32> {
            self.flips.iter().map(|f| f.1).collect()
        }

        fn in_sim(&self) -> i32 {
            self.r.state.entities[&self.r.driven[&Self::DOOR]].has(flag::OPEN) as i32
        }
    }

    /// Batch-1229-2151's moment: Clara opened the door; 1.6 s later Freya's use, 4 ticks ahead, then her game's word, then the pass.
    fn freyas_use(on: bool) -> DoorRig {
        let mut g = DoorRig::new(on);
        let t = g.r.state.tick;
        g.activate(2, t + 4);
        g.says(2, 1);
        g.run(86);
        assert_eq!((g.values(), g.in_sim()), (vec![1], 1), "Clara opened it");
        let t = g.r.state.tick;
        g.activate(1, t + 4);
        g.says(1, 0);
        g.follow();
        g.run(20);
        g
    }

    #[test]
    fn one_use_of_a_driven_door_is_one_change_whatever_the_ledgers_pass_does_between_its_two_words() {
        let off = freyas_use(false);
        assert_eq!((off.values(), off.in_sim()), (vec![1, 0, 1], 1), "before: her one use shut it and opened it again");
        let on = freyas_use(true);
        assert_eq!((on.values(), on.in_sim()), (vec![1, 0], 0), "one use, one change");
        assert!(on.dropped.is_empty(), "her use ran");
    }

    #[test]
    fn a_use_that_comes_after_its_games_word_or_late_or_into_the_swing_changes_nothing_more() {
        for on in [false, true] {
            let mut g = DoorRig::new(on);
            let t = g.r.state.tick;
            // reordered: the word first, the pass, then the use it was the word of; a second player's use of the same moment, 1.1 s late
            g.says(1, 1);
            g.follow();
            g.run(3);
            g.activate(1, t + 4);
            g.run(56);
            g.activate(3, t + 5);
            g.run(10);
            if on {
                assert_eq!((g.values(), g.in_sim()), (vec![1], 1));
                assert_eq!(g.dropped, [1, 3], "both games are told, so neither keeps its prediction");
            } else {
                assert!(g.values().len() > 1, "before: {:?}", g.flips);
            }
        }
    }

    #[test]
    fn three_uses_inside_one_swing_are_one_change_and_uses_apart_still_toggle() {
        let mut g = DoorRig::new(true);
        let t = g.r.state.tick;
        for (p, d) in [(3u16, 2), (1, 4), (2, 3)] {
            g.activate(p, t + d);
            g.says(p, 1);
        }
        g.follow();
        g.run(60);
        g.follow();
        assert_eq!((g.values(), g.in_sim()), (vec![1], 1), "the first opened it, the others saw it open");
        g.run(162); // (3 s on)
        let t = g.r.state.tick;
        g.activate(3, t + 3);
        g.says(3, 0);
        g.run(60);
        assert_eq!((g.values(), g.in_sim()), (vec![1, 0], 0), "a use 3 s later shuts it");
    }

    #[test]
    fn a_games_panel_at_rest_does_not_undo_another_players_use() {
        for on in [false, true] {
            let mut g = DoorRig::new(on);
            let t = g.r.state.tick;
            g.activate(1, t + 1);
            g.says(1, 1);
            g.run(56);
            let t = g.r.state.tick;
            g.activate(2, t + 1);
            g.run(3);
            assert_eq!(g.values(), [1, 0]);
            assert_eq!(g.says(1, 1), !on, "#1's own swing ends: `door=1 here: told (our player)`");
            assert_eq!(g.values().len(), if on { 2 } else { 3 });
        }
    }

    #[test]
    fn a_locked_door_and_one_the_sim_does_not_drive_are_as_before() {
        let mut g = DoorRig::new(true);
        let id = g.r.driven[&DoorRig::DOOR];
        g.r.state.entities.get_mut(&id).unwrap().set(flag::LOCKED, true);
        let t = g.r.state.tick;
        g.activate(1, t + 2);
        g.run(10);
        assert_eq!((g.values(), g.in_sim(), g.dropped.len()), (vec![], 0, 0), "locked: the sim refuses the use, as before");
        // a player's game that did open it (the key its game knows of): its word is taken, and the sim follows
        assert!(g.says(1, 1));
        g.follow();
        g.run(3);
        assert_eq!((g.values(), g.in_sim()), (vec![1], 1));
        assert!(!g.r.door_echo(1, 0x000F_9046, true), "a door the sim does not drive (a load door, a gate) never comes here");
    }

    #[test]
    fn a_shout_told_by_the_voice_in_the_region_is_the_players_shout_input() {
        let mut r = Region::inn(&[ORGNAR], Some("/nonexistent"));
        let mut out = Vec::new();
        r.pose(3, INN_CELL, [-1213.0, -221.0, 0.0]);
        r.hello(3, &sk_sim::sim_hash_hex(), &mut out);
        out.clear();
        assert!(r.shout(3, "00013E07 0 1.5708 0.0000", &mut out));
        let Some(Out::Relay(n, p)) = out.first() else { panic!("relayed: {out:?}") };
        assert_eq!(n, "relay");
        let parts: Vec<&str> = p.split(' ').collect();
        assert_eq!(parts[1], "3", "stamped as the shouter's input");
        let raw = unhex(parts[0]).unwrap();
        let i = Input::decode(&mut sk_sim::codec::R::new(&raw)).unwrap();
        assert_eq!(i.client, 3);
        let s = i.kind.get::<combat::op::Shout>().expect("a Shout input");
        assert_eq!((s.entity, s.shout, s.held_ms), (PLAYER_ENTITY_BASE + 3, 0x13E07, 0));
        // the third word's hold, and junk or a player not in the region: nothing
        out.clear();
        assert!(r.shout(3, "00013E07 2 0 0", &mut out));
        let Some(Out::Relay(_, p)) = out.first() else { panic!() };
        let i = Input::decode(&mut sk_sim::codec::R::new(&unhex(p.split(' ').next().unwrap()).unwrap())).unwrap();
        assert_eq!(i.kind.get::<combat::op::Shout>().unwrap().held_ms, 900);
        out.clear();
        assert!(!r.shout(3, "00013E07 7 0 0", &mut out));
        assert!(!r.shout(3, "zz 0 0 0", &mut out));
        assert!(!r.shout(9, "00013E07 0 0 0", &mut out));
        assert!(out.is_empty());
    }

    #[test]
    fn yaw_packs_like_the_codec() {
        assert_eq!(pack_yaw(0.0), 0);
        assert_eq!(pack_yaw(3.141_592_65), 32767);
        assert_eq!(pack_yaw(-std::f32::consts::FRAC_PI_2), -16384); // -16383.5 rounds away from zero, like lround
    }
}

/// A placed reference's own scale in the world export (its XSCL; 1 when it has none); None when the export does not place it.
fn placed_scale(data: &WorldData, form: u32) -> Option<f32> {
    data.ref_pos.contains_key(&form).then(|| data.ref_scale.get(&form).copied().unwrap_or(1.0))
}

#[cfg(test)]
mod placed_scale_tests {
    use super::*;

    #[test]
    fn every_placed_npc_gets_its_placed_scale_and_an_unplaced_one_none() {
        // round 13's find: Bjorn's save had Orgnar at refScale 0.97, the host's and Freya's 1.00; the server's data has him at 1
        let mut d = WorldData::default();
        d.ref_pos.insert(0x13486, sk_sim::state::Vec3::new(0.0, 0.0, 0.0));
        d.ref_pos.insert(0x13485, sk_sim::state::Vec3::new(0.0, 0.0, 0.0));
        d.ref_scale.insert(0x13485, 1.1);
        assert_eq!(placed_scale(&d, 0x13486), Some(1.0));
        assert_eq!(placed_scale(&d, 0x13485), Some(1.1));
        assert_eq!(placed_scale(&d, 0x99999), None);
    }
}

#[cfg(test)]
mod batch_stamp_tests {
    use super::*;

    /// (r1086) What a game reads of an NPC a region drives (Interp.h `Velocity`: a batch's step over its stamps), through the region's own
    /// ticks and batches: one that runs straight on is read at one speed with SK_PLACE_AT_STAMP, at two a third apart without (build 472:
    /// Irileth on MQ104's road, 275 and 183 in turn).
    #[test]
    fn r1086_a_regions_runner_is_read_at_one_speed() {
        // (what was sent: stamp, place), (where he truly was after each tick, by the region's tick count)
        let run = |on: bool| -> (Vec<(u32, [f32; 3])>, BTreeMap<Tick, [f32; 3]>) {
            let mut r = Region::inn(&[ORGNAR], Some("/nonexistent"));
            r.at_stamp.on = on;
            let id = *r.driven.get(&ORGNAR).expect("the region drives him");
            r.state.entities.get_mut(&id).unwrap().pos = Vec3::new(-767.0, -300.0, 0.0);
            let (mut sent, mut truth) = (Vec::new(), BTreeMap::new());
            for t in 1..=81u64 {
                r.stamp_server(InputKind::Move { entity: id, fwd: 1.0, strafe: 0.0, yaw: 0.0, run: true });
                let mut out = Vec::new();
                // (half a tick on: `61.0 / 54.0 * 54.0` is 60.99.., a call that runs no tick and leaves the next tick without its input: he
                // stood for one tick, and the window read 196 of 292 with the switch on, 27 Dec)
                r.advance((t as f64 + 0.5) / TICK_HZ as f64, &mut out);
                let e = r.state.entities.get(&id).expect("he is there");
                truth.insert(r.ticks, [e.pos.x, e.pos.y, e.pos.z]);
                for o in out {
                    let Out::Batch(b) = o else { continue };
                    let n = crate::looks::batch_npcs(&b).expect("a batch").into_iter().find(|n| n.form == ORGNAR).expect("his");
                    sent.push((u32::from_le_bytes([b[2], b[3], b[4], b[5]]), n.pos));
                }
            }
            (sent, truth)
        };
        let read = |sent: &[(u32, [f32; 3])]| -> Vec<f64> {
            sent.windows(2).skip(9).map(|w| ((w[1].1[0] - w[0].1[0]) as f64).hypot((w[1].1[1] - w[0].1[1]) as f64) * 45.0 / (w[1].0 - w[0].0) as f64).collect()
        };
        // How far each batch's place is from where he truly was at its stamp's own instant (stamp / 45 s: between two ticks' places).
        // (27 Dec: the first form of this test asked for one read speed. The sim's runner does not cover the same ground every tick, so a
        // true stream of him still reads a few per cent up and down; what the switch promises is the place AT THE STAMP, and that is asked.)
        let off_by = |sent: &[(u32, [f32; 3])], truth: &BTreeMap<Tick, [f32; 3]>| -> Vec<f64> {
            sent.iter().skip(9).filter_map(|&(stamp, p)| {
                let ticks = stamp as f64 * TICK_HZ as f64 / 45.0;
                let a = (ticks + 1e-6).floor();
                let (from, to) = (truth.get(&(a as Tick))?, truth.get(&(a as Tick + 1)).or(truth.get(&(a as Tick)))?);
                let u = (ticks - a).max(0.0) as f32;
                let want: [f32; 3] = std::array::from_fn(|k| from[k] + (to[k] - from[k]) * u);
                Some(((p[0] - want[0]) as f64).hypot((p[1] - want[1]) as f64))
            }).collect()
        };
        let range = |v: &[f64]| v.iter().fold((f64::MAX, f64::MIN), |m, &x| (m.0.min(x), m.1.max(x)));
        let ((off, off_truth), (on, on_truth)) = (run(false), run(true));
        let steps: Vec<f64> = on_truth.values().collect::<Vec<_>>().windows(2).map(|w| ((w[1][0] - w[0][0]) as f64).hypot((w[1][1] - w[0][1]) as f64)).collect();
        println!("his ground each tick {:.2?}", &steps[steps.len().saturating_sub(18)..]);
        println!("read with the switch off {:?} {:.0?}", range(&read(&off)), read(&off));
        println!("read with the switch on {:?} {:.0?}", range(&read(&on)), read(&on));
        let (off_d, on_d) = (off_by(&off, &off_truth), off_by(&on, &on_truth));
        println!("off the stamp's own place, switch off {:.2?}", off_d);
        println!("off the stamp's own place, switch on {:.2?}", on_d);
        assert!(off_d.len() > 12 && on_d.len() > 12, "batches were read: {} and {}", off_d.len(), on_d.len());
        assert!(range(&read(&off)).0 > 40.0, "he runs");
        assert!(range(&off_d).1 > 2.0, "the fault with the switch off: a place up to a stamp's worth of ground ahead of its stamp: {off_d:.2?}");
        assert!(range(&on_d).1 < 0.75, "with it on every batch's place is where he was at its stamp's instant: {on_d:.2?}");
    }

    #[test]
    fn a_catch_up_calls_batches_each_carry_their_own_ticks_stamp_and_the_last_is_now() {
        let elapsed = 100.0;
        let due = (elapsed * TICK_HZ as f64) as Tick;
        // a 0.78 s stall: 42 ticks run in one call, a batch every third
        let stamps: Vec<u32> = (due - 41..=due).filter(|t| t % 3 == 0).map(|t| batch_stamp(elapsed, t)).collect();
        assert!(stamps.windows(2).all(|w| w[0] < w[1]), "distinct, rising: {stamps:?}");
        assert_eq!(batch_stamp(elapsed, due), (elapsed * 45.0) as u32, "a sim that is on time stamps now");
        assert!(stamps[0] >= ((elapsed - 0.8) * 45.0) as u32, "the first is the stall's length back, no further");
        // further behind than a call can catch up: 2 s back, no further
        assert_eq!(batch_stamp(elapsed, 0), ((elapsed - 108.0 / TICK_HZ as f64) * 45.0) as u32);
        // (r1086) the same stamps from `batch_secs`, on time, catching up and too far behind
        for t in (due - 41..=due).filter(|t| t % 3 == 0).chain([0, due]) {
            let s = crate::stampplace::stamp_of(batch_secs(elapsed, t)).0;
            assert!(s.abs_diff(batch_stamp(elapsed, t)) <= 1 && s <= 4500, "tick {t}: {s}");
        }
        assert_eq!(crate::stampplace::stamp_of(batch_secs(elapsed, due)).0, 4500);
    }
}

#[cfg(test)]
mod r859_subject_ref_fn {
    use sk_sim::ai::conditions::{item_true, Item, Solution};
    use sk_sim::worlddata::{fn_var, CondWorld, StoryFacts, WorldData};
    use std::collections::BTreeMap;

    /// (r859) GetIsID (72) on the subject, a created actor the region's data has no base for (MQ201's escape guard FD00009D, base
    /// 000683A5): the story is asked (`fn_wants`) and its answer decides; a placed subject with its own base is decided by the region's
    /// data as before, and the switch off asks nothing (the old refusal: "GetIsID: a reference's base object").
    #[test]
    fn r859_getisid_on_a_created_subject_is_the_storys_answer() {
        let it = Item { op_flags: 0, value_bits: 1f32.to_bits(), func: 72, p1: 0x0006_83A5, p2: 0, run_on: 0, reference: 0, p3: 0, text: Default::default() };
        let (guard, pkg) = (0xFD00_009Du32, 0x0001_0000u32);
        let wd = WorldData::parse("T 000683A5 NPC_\nT FD00009D ACHR\n", &Default::default());
        let (stages, cells) = (BTreeMap::new(), BTreeMap::new());
        let judge = |facts: Option<&StoryFacts>| {
            let env = CondWorld { data: &wd, stages: &stages, hour: 12.0, day_of_week: None, raining: None, snowing: None, cells: &cells, missing: Default::default(), facts };
            let mut rolls = sk_sim::rng::Rolls { seed: 1, entity: guard, stream: sk_sim::rng::stream::AI, tick: 0, n: 0 };
            (item_true(&it, &Solution { subject: guard, package: pkg, ..Default::default() }, &env, &mut rolls), env.missing())
        };
        let want = (guard, fn_var(72, 0x0006_83A5, 0, pkg));
        std::env::set_var("SK_SUBJECT_REF_FN", "0");
        assert!(super::fn_wants(&[(pkg, it.clone())], &[guard], &wd).is_empty(), "off: the story is not asked");
        std::env::remove_var("SK_SUBJECT_REF_FN");
        let wants = super::fn_wants(&[(pkg, it.clone())], &[guard], &wd);
        assert_eq!(wants, vec![want.clone()], "on: asked for the created subject");
        let (r, miss) = judge(None);
        assert!(!miss.is_empty(), "no answer handed: refused ({r:?})");
        let facts = StoryFacts { vm_vars: [((want.0, want.1.clone()), 1.0)].into_iter().collect(), ..Default::default() };
        assert_eq!(judge(Some(&facts)), (Ok(true), vec![]), "the story's answer: its base is 000683A5");
        let placed = WorldData::parse("T 00013478 NPC_\nR 0001348B 00013478 000133C7 0.0 0.0 0.0 0.0 0.0 0.0\n", &Default::default());
        assert!(super::fn_wants(&[(pkg, it)], &[0x0001_348B], &placed).is_empty(), "a placed subject with its own base: not asked");
    }
}

#[cfg(test)]
mod r861_package_alias_inputs {
    use sk_sim::ai::conditions::{flag, item_true, Item, Solution};
    use sk_sim::packages::Packages;
    use sk_sim::worlddata::{set_package_alias_inputs, CondWorld, WorldData};
    use std::collections::BTreeMap;

    /// (r861) WEDL03GroupMovementWindhelm 000B8145 (template GroupMovement 0006DE44) node 8: GetIsReference (136) on its package data
    /// Actor1 (input 15, `tgt=4,28`: WEDL03's alias 0x28 = 40, the Bodyguard). With `SK_PACKAGE_ALIAS_INPUTS` the input is the reference
    /// the story's alias holds (the region's `pkg_alias_refs`), so the leader takes node 8 and the others do not; off, it is the old
    /// named miss ("package inputs in conditions") that kept FD000100-102 game-run on leg 06.
    #[test]
    fn r861_a_package_input_naming_its_quests_alias_is_the_storys_fill() {
        let pkg = 0x000B_8145u32;
        let pk = Packages::parse_with("P 000B8145 WEDL03GroupMovementWindhelm type=18 flags=0 template=00000000\nI 000B8145 15 SingleRef tgt=4,28,0\nI 000B8145 13 SingleRef tgt=4,10,0\nI 000B8145 00 Location loc=1,16785,0\n", &[], &[pkg]);
        let aliases = super::package_alias_targets(&pk, pkg);
        assert_eq!(aliases, vec![((pkg, 0x13), 0x10), ((pkg, 0x15), 0x28)], "the alias inputs, hex as the export writes them");
        let (husband, bodyguard) = (0xFD00_0100u32, 0xFD00_0102u32);
        let mut wd = WorldData::parse("T FD000100 ACHR\nT FD000102 ACHR\n", &Default::default());
        wd.package_refs = super::package_refs(&pk, pkg).into_iter().collect();
        wd.package_aliases = aliases.into_iter().collect();
        wd.alias_fills = [((pkg, 0x28), bodyguard), ((pkg, 0x10), husband)].into_iter().collect();
        let node8 = Item { op_flags: flag::PACKAGE_DATA, value_bits: 1f32.to_bits(), func: 136, p1: 0x15, p2: 0, run_on: 0, reference: 0, p3: 0, text: Default::default() };
        let (stages, cells) = (BTreeMap::new(), BTreeMap::new());
        let judge = |who: u32| {
            let env = CondWorld { data: &wd, stages: &stages, hour: 12.0, day_of_week: None, raining: None, snowing: None, cells: &cells, missing: Default::default(), facts: None };
            let mut rolls = sk_sim::rng::Rolls { seed: 1, entity: who, stream: sk_sim::rng::stream::AI, tick: 0, n: 0 };
            (item_true(&node8, &Solution { subject: who, package: pkg, ..Default::default() }, &env, &mut rolls), env.missing())
        };
        set_package_alias_inputs(Some(false));
        let (r, miss) = judge(bodyguard);
        assert!(!miss.is_empty(), "off: the old refusal ({r:?})");
        set_package_alias_inputs(None);
        // (`SK_PACKAGE_DATA_PARAMS`) GetIsReference has one parameter: its p2 is not read from the package (input 00, a Location here)
        sk_sim::worlddata::set_package_data_params(Some(false));
        assert!(!judge(bodyguard).1.is_empty(), "p2 read as input 00: refused");
        sk_sim::worlddata::set_package_data_params(None);
        assert_eq!(judge(bodyguard), (Ok(true), vec![]), "the leader (Actor1, alias 40) takes node 8");
        assert_eq!(judge(husband), (Ok(false), vec![]), "the husband is not Actor1");
    }

    /// (r861) DefaultMasterPackageTemplate 0003EAB8 node 3 (its Travel): HasLinkedRef(000AA90E) == 1 on MQ201's created escape guard
    /// FD00009D (base 000683A5, whose resolved default list is DefaultMasterPackageList 00021E81: AI.md 4.1.1). A reference the story
    /// created has no linked reference (`SK_CREATED_NO_LINK`): false, decided; off, the old named miss ("linked references") that left
    /// the guard to a game on leg 07. A placed reference the region has no record of stays a miss.
    #[test]
    fn r861_a_created_actor_has_no_linked_reference() {
        use sk_sim::worlddata::set_created_no_link;
        let node3 = Item::from_export(&["000000000000803f6a0100000ea90a00000000000000000000000000ffffffff"]).expect("the export's item");
        assert_eq!((node3.func, node3.p1), (362, 0x000A_A90E));
        let (guard, pkg) = (0xFD00_009Du32, 0x0003_EAB9u32);
        let mut wd = WorldData::parse("T 000683A5 NPC_\nT FD00009D ACHR\n", &Default::default());
        let (stages, cells) = (BTreeMap::new(), BTreeMap::new());
        let judge = |wd: &WorldData, who: u32| {
            let env = CondWorld { data: wd, stages: &stages, hour: 12.0, day_of_week: None, raining: None, snowing: None, cells: &cells, missing: Default::default(), facts: None };
            let mut rolls = sk_sim::rng::Rolls { seed: 1, entity: who, stream: sk_sim::rng::stream::AI, tick: 0, n: 0 };
            (item_true(&node3, &Solution { subject: who, package: pkg, ..Default::default() }, &env, &mut rolls), env.missing())
        };
        assert!(!judge(&wd, guard).1.is_empty(), "not known as created: a miss");
        wd.created.insert(guard);
        set_created_no_link(Some(false));
        assert!(!judge(&wd, guard).1.is_empty(), "off: the old refusal");
        set_created_no_link(None);
        assert_eq!(judge(&wd, guard), (Ok(false), vec![]), "created: no linked reference, the Travel's branch is not taken");
        assert_eq!(wd.linked_by(guard, 0x000A_A90E), Some(0));
    }
}

#[cfg(test)]
#[path = "simhost_cut_tests.rs"]
mod cut_tests;
