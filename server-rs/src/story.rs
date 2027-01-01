//! The server runs the quests (PLAN M1, criterion 1): the game's own quest scripts, on the server-side
//! Papyrus runtime, over the game data extracted into the cache (bindings, world, scripts). When a stage
//! is accepted into the ledger, its fragments run here; what they ask of the engine comes back as events:
//! engine commands ("cmd Scene.Start ..."), and stages the scripts set themselves (on this quest or on
//! others), which the server then owns.

use crate::gamedata::navmesh::Navmeshes;
use crate::net::CmdArg;
use crate::papyrus::model::{Command, Model, PLAYER_REF};
use crate::papyrus::vm::{Value, Vm, T};
use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;

#[path = "pathsetters.rs"]
pub mod pathsetters;
#[path = "unknownconds.rs"]
pub mod unknownconds;

/// What running a stage (or a timer) produced, in order.
#[derive(Debug, Default)]
pub struct Outcome {
    pub stages: Vec<(u32, u16)>, // stages the scripts set (not the one that was asked for), in the order they were set
    pub before: usize,           // how many of `stages` came before the asked one (the quest's startup, when the server started it for it)
    pub events: Vec<String>,     // everything, as the runtime's timeline lines
    pub commands: usize,         // of which engine commands
    pub errors: Vec<String>,     // script errors (Papyrus logs them and carries on)
    pub unbound: u64,            // calls to natives the runtime doesn't implement yet
    pub calls: Vec<Call>,        // the engine commands, routed, for the clients
    /// (mq-run round 373) a party crossing's destination space (`Story::party_crossing`): its player calls go only to the members
    /// `crossing_moved` names (one already in that space stays where it is)
    pub crossing: Option<u32>,
}

impl Outcome {
    /// (r554) `later`'s happenings after this one's (`Story::start_new_game`'s two parts as one outcome)
    pub fn absorb(&mut self, later: Outcome) {
        self.stages.extend(later.stages);
        self.events.extend(later.events);
        self.commands += later.commands;
        self.errors.extend(later.errors);
        self.unbound += later.unbound;
        self.calls.extend(later.calls);
        self.crossing = self.crossing.or(later.crossing);
    }

    /// (r521) Nothing happened: no timeline line, no script error, no engine call, no stage. The one test main.rs uses before it drops an
    /// outcome. A call is something even with no timeline line: the natives the server runs for its own state and mirrors
    /// (natives.rs `MIRRORED`: `ObjectReference.Lock`, `SetOpen`, `GlobalVariable.SetValue`, ...) record a command and push no event,
    /// and a thread resumed after a latent wait (`Utility.Wait`) can make one alone in a tick. main.rs `story_outcome_run` returned on
    /// `events` and `errors` empty, so such a tick's calls were never sent and never ledgered: batch-1209-0328 leg 08, DRGScene
    /// 000E670A's begin fragment (`Wait(2.0); pNorthGate.Lock(false)`): Riften's north gate 00042284 had no lock fact; a run whose
    /// resume shared its tick with any other event (build 399's) got it by luck.
    pub fn is_nothing(&self) -> bool {
        self.events.is_empty() && self.errors.is_empty() && self.calls.is_empty() && self.stages.is_empty()
    }
}

/// (mq-run round 373) Who a party crossing moves: per member (its space as the server last had it, `None` unknown), true when the
/// server moves it onto the far door. A member already in the crossing's destination space is spared: it is where the door leads,
/// possibly far past it (gym leg mqrun-03: Bleak Falls Barrow's door 00015DA5, held by a running quest's alias, was the party's
/// crossing when the last member came in, and the two already deep inside were pulled 13,109 units back to the entrance). Everyone
/// elsewhere, or of unknown place, crosses (MQ303's portal: nobody is in Sovngarde yet). `spare` false: everyone, as before.
pub fn crossing_moved(spaces: &[Option<u32>], dest_space: u32, spare: bool) -> Vec<bool> {
    spaces.iter().map(|&s| !(spare && dest_space != 0 && s == Some(dest_space))).collect()
}

/// (r588, `SK_STORY_ACTOR_VALUES`, default on; 0: off) GetActorValue (14) in the region sim's package conditions answered from the
/// values the server holds honestly (`Story::vm_vars`, sk-papyrus `Model::actor_value_known`: Variable01..10 from its own VM over the
/// record's 0); off: every GetActorValue is a named miss, as before. Leg 07: MQ201GuestPartySandboxHello's Variable01 left the four
/// MQ201Party guests game-run.
pub fn story_actor_values() -> bool {
    match STORY_ACTOR_VALUES.load(std::sync::atomic::Ordering::Relaxed) {
        1 => false,
        2 => true,
        _ => std::env::var("SK_STORY_ACTOR_VALUES").map_or(true, |v| v != "0"),
    }
}
/// (r611, `SK_STORY_GLOBALS`, default on; 0: off) The story hands the region sim's package conditions the globals' values (GetGlobalValue
/// 74 and a CTDA whose comparison value is a global, flag 0x04) from its own model (sk-papyrus `Model::global_known`: the record's value,
/// the start saves' (`seed_globals`), its VM's SetValue / Mod, the world clock's GameHour / GameDaysPassed). Off: they stay a named miss.
pub fn story_globals() -> bool {
    match STORY_GLOBALS.load(std::sync::atomic::Ordering::Relaxed) {
        1 => false,
        2 => true,
        _ => std::env::var("SK_STORY_GLOBALS").map_or(true, |v| v != "0"),
    }
}
static STORY_GLOBALS: std::sync::atomic::AtomicU8 = std::sync::atomic::AtomicU8::new(0);
/// (tests) force `story_globals` (None: the environment's).
pub fn set_story_globals(v: Option<bool>) {
    STORY_GLOBALS.store(match v { None => 0, Some(false) => 1, Some(true) => 2 }, std::sync::atomic::Ordering::Relaxed);
}
static STORY_ACTOR_VALUES: std::sync::atomic::AtomicU8 = std::sync::atomic::AtomicU8::new(0);
/// (tests) force `story_actor_values` (None: the environment's).
pub fn set_story_actor_values(v: Option<bool>) {
    STORY_ACTOR_VALUES.store(match v { None => 0, Some(false) => 1, Some(true) => 2 }, std::sync::atomic::Ordering::Relaxed);
}

/// (r467) `SK_ONE_PACKAGE_LOCATION=0`: `Story::package_place` resolves only PLDT 0 and 8 (and the server's walk 3), as before r467.
pub fn one_package_location() -> bool {
    std::env::var("SK_ONE_PACKAGE_LOCATION").map_or(true, |v| v != "0")
}

/// (r467) A package's Location for its actor (`Story::package_place`).
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum PackagePlace {
    /// near a point: the reference it names (0: none, the actor's editor location) and its space and position
    At { r: u32, space: u32, pos: [f32; 3] },
    /// where the actor stands when the package starts (near self, near the package's start): inside at once
    Here,
    /// in this interior cell
    Cell(u32),
}

/// `SK_CROSSING_SPARE=0`: a party crossing moves every member again, those already in the destination space too (before round 373).
pub fn crossing_spare_on() -> bool {
    std::env::var("SK_CROSSING_SPARE").map_or(true, |v| v != "0")
}

/// The mod-event namespace a game once reported its objective states in (ObjectiveReport, retired r874, 12-20): the server drops any
/// game's event in it (main.rs); it sends the objective targets in it (objtargets.rs).
pub const OBJ_NS: &str = "shieldkin.objectives";

/// The events the server itself sends to the scripts on every player's aliases (sk-papyrus host.rs: `location_change`, `object_equipped`,
/// `spell_cast`), lower case as the VM keys a script's functions: a stage only those set is the server's to decide (`player_alias_event_setters`).
pub const SERVER_PLAYER_EVENTS: [&str; 4] = ["onlocationchange", "onobjectequipped", "onobjectunequipped", "onspellcast"];

/// A ledger `objectives` line (`Story::objective_record`) as (quest, [(objective, state)]).
pub fn parse_objective_record(line: &str) -> Option<(u32, Vec<(i32, &'static str)>)> {
    let mut t = line.split_whitespace();
    if t.next()? != "objectives" {
        return None;
    }
    let quest = u32::from_str_radix(t.next()?, 16).ok()?;
    let mut out = Vec::new();
    for part in t {
        let (key, list) = part.split_once('=')?;
        let state = match key {
            "d" => "displayed",
            "c" => "completed",
            "f" => "failed",
            _ => continue,
        };
        for i in list.split(',').filter(|i| !i.is_empty()) {
            out.push((i.parse().ok()?, state));
        }
    }
    Some((quest, out))
}

/// Who carries out an engine command (PLAN M1). Each game runs its own player, and the AI of the NPCs it
/// owns; the world's state (what's enabled, open, in a container) must match in every game.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Route {
    Everyone,   // the player (each game applies it to its own), global effects, world state
    Owner(u32), // an NPC's behaviour: the game simulating that actor (the world host if nobody owns it)
    Host,       // scenes: the world host, which runs the AI of the actors in them
    Dropped,    // replaced by the lobby or the server (fix pattern P8): character creation, saving
}

/// Where one story command goes (main.rs `story_outcome_run` and `send_opening`): `None` dropped, `Some(None)` every game,
/// `Some(Some(id))` game `id` alone. `to_all(form)`: an actor whose commands reach every game, not its owner's alone (a puppet the
/// server holds, one the story restrained, one the server's fight felled: `fallen_to_all`); `owner_of(form)`: the game that runs the
/// actor (the world host if nobody owns it).
pub fn destination(route: Route, to_all: impl Fn(u32) -> bool, owner_of: impl Fn(u32) -> u16, host: u16) -> Option<Option<u16>> {
    match route {
        Route::Everyone => Some(None),
        Route::Owner(form) if to_all(form) => Some(None),
        Route::Owner(form) => Some(Some(owner_of(form))),
        Route::Host => Some(Some(host)),
        Route::Dropped => None,
    }
}

/// (r604) The `owner` adoptions of one outcome (adopted.rs `Class::Owner`): every call `destination` sends to its target actor's
/// owner game ALONE (`Route::Owner`, not to every game), once per call, whoever the world host is: `(what, owner)`. A property of
/// the build and the run's ownership, not of the host election (build 409/412 leg 11: the same 21 Paarthurnax commands logged 0 or
/// 21 `scene` lines by whether the host was his owner).
pub fn owner_adoptions(calls: &[Call], to_all: impl Fn(u32) -> bool, owner_of: impl Fn(u32) -> u16, host: u16) -> Vec<(String, u16)> {
    calls
        .iter()
        .filter(|c| matches!(c.route, Route::Owner(_)))
        .filter_map(|c| match destination(c.route, &to_all, &owner_of, host) {
            Some(Some(o)) => Some((format!("{}:{:08X}", c.native, c.target), o)),
            _ => None,
        })
        .collect()
}

/// (r604) `SK_FALLEN_TO_ALL` (default on; `0` off): the commands of an actor the server's fight killed reach every game.
pub fn fallen_to_all_on() -> bool {
    std::env::var("SK_FALLEN_TO_ALL").map_or(true, |v| v != "0")
}

/// (r604) Does an actor's command reach every game because the server's fight killed it (`fell`: fights.rs `fell`)?
/// A dead actor has no AI left for an owner's engine to run, and every game shows its body: what its scripts do to it (the dragons'
/// DeathSequence: the skin's EquipItem, the fade's PlaySubGraphAnimation, SetGhost) is shown on every screen, sent by the server.
/// Before (build 412 leg 10) only the owner's game burned the Karthspire dragon away, and the host's skip read as an adoption.
pub fn fallen_to_all(fell: bool) -> bool {
    fell && fallen_to_all_on()
}

/// Natives the server doesn't pass on: characters are made in the lobby before the story starts, and the
/// server owns saving (docs/design/single-player-set-pieces.md, P8).
const DROPPED: [&str; 5] = ["game.showracemenu", "game.precachechargen", "game.requestsave", "game.requestautosave", "game.showlimitedracemenu"];

/// A vehicle the script seats "the player" on, and the vehicles of the same set piece the party may
/// share (fix pattern P2). Each vehicle has a bed (vehicle-local game units: x right, y forward) and the
/// seats its riders use, which stay theirs: no NPC is moved or removed. First guesses until tuned in the game.
struct Vehicle {
    form: u32,
    bed: [f32; 4],          // x min, x max, y min, y max
    taken: &'static [[f32; 2]], // riders' seats (and the driver's bench)
}

struct SetPiece {
    seat_of_player: u32, // the vehicle the script seats the player on (slot 1 keeps that seat)
    player_seat: [f32; 2],
    seat_height: f32,    // a seated player's height above the vehicle's origin (measured in the game: !rel)
    vehicles: &'static [Vehicle],
}

const SET_PIECES: &[SetPiece] = &[SetPiece {
    // MQ101: Ralof, Ulfric, Lokir and the player's cart; the second cart carries four Stormcloak prisoners.
    seat_of_player: 0x000BB970,
    player_seat: [-15.0, -68.0], // measured in the game (2026-10-24): the player in seat C, (-15, -68, 173)
    seat_height: 173.0,
    vehicles: &[
        // Riders face each other across the bed, two a side; the player's seat C is measured, the rest mirror it.
        Vehicle { form: 0x000BB970, bed: [-40.0, 40.0, -95.0, 45.0], taken: &[[15.0, -68.0], [-15.0, 20.0], [15.0, 20.0], [0.0, 75.0]] },
        Vehicle { form: 0x000B9DF3, bed: [-40.0, 40.0, -95.0, 45.0], taken: &[[-15.0, -68.0], [15.0, -68.0], [-15.0, 20.0], [15.0, 20.0], [0.0, 75.0]] },
    ],
}];

/// Seats for a party of any size: slot 1 keeps the script's seat; each later slot goes to the vehicle with
/// the fewest players, at the point of its bed farthest from everyone already there (riders included),
/// facing the middle of the bed. Deterministic, so every game and every rejoin agrees. Returns
/// (vehicle, [x, y, z, yaw]) for `slot` >= 2.
fn seat(piece: &SetPiece, slot: usize) -> (u32, [f32; 4]) {
    seat_in(piece, slot, false)
}

/// `seat`, or with `one_cart` every slot on the player's own vehicle (r858 owncarts.rs: everyone in the conversation cart).
fn seat_in(piece: &SetPiece, slot: usize, one_cart: bool) -> (u32, [f32; 4]) {
    const STEP: f32 = 5.0;
    let mut occupied: Vec<Vec<[f32; 2]>> = piece.vehicles.iter().map(|v| v.taken.to_vec()).collect();
    let mut players = vec![0usize; piece.vehicles.len()];
    if let Some(k) = piece.vehicles.iter().position(|v| v.form == piece.seat_of_player) {
        occupied[k].push(piece.player_seat);
        players[k] += 1;
    }
    let mut last = (piece.seat_of_player, [piece.player_seat[0], piece.player_seat[1], piece.seat_height, 0.0]);
    for _ in 2..=slot {
        let own = piece.vehicles.iter().position(|v| v.form == piece.seat_of_player).filter(|_| one_cart);
        let k = own.unwrap_or_else(|| (0..players.len()).min_by_key(|&k| (players[k], k)).unwrap());
        let v = &piece.vehicles[k];
        let mut best = ([0.0f32; 2], f32::MIN);
        let mut y = v.bed[2];
        while y <= v.bed[3] {
            let mut x = v.bed[0];
            while x <= v.bed[1] {
                let d = occupied[k].iter().map(|o| (o[0] - x).hypot(o[1] - y)).fold(f32::MAX, f32::min);
                if d > best.1 + 1e-3 {
                    best = ([x, y], d);
                }
                x += STEP;
            }
            y += STEP;
        }
        occupied[k].push(best.0);
        players[k] += 1;
        let yaw = if best.0[0] > 0.0 { -90.0 } else { 90.0 }; // face across the bed, like the riders
        last = (v.form, [best.0[0], best.0[1], piece.seat_height, yaw]);
    }
    last
}

/// (mq-run round 392, rideseats.rs) A party slot's seat on the ride whose script seats the player on `vehicle`: (cart, [x, y, z, yaw]) in
/// the cart's frame. Slot 1 (the host) has the script's own measured seat, facing across the bed as the riders do; slots 2+ as `seat`.
pub fn ride_seat(vehicle: u32, slot: usize) -> Option<(u32, [f32; 4])> {
    let piece = SET_PIECES.iter().find(|p| p.seat_of_player == vehicle)?;
    let (cart, mut s) = seat(piece, slot.max(1));
    if slot <= 1 {
        s[3] = if s[0] > 0.0 { -90.0 } else { 90.0 };
    }
    Some((cart, s))
}

/// (r858, owncarts.rs) `ride_seat` with every slot in the player's own cart (the conversation cart): a player's seat in its private copy
/// is its seat in the real cart after the fold.
pub fn ride_seat_one_cart(vehicle: u32, slot: usize) -> Option<(u32, [f32; 4])> {
    let piece = SET_PIECES.iter().find(|p| p.seat_of_player == vehicle)?;
    let (cart, mut s) = seat_in(piece, slot.max(1), true);
    if slot <= 1 {
        s[3] = if s[0] > 0.0 { -90.0 } else { 90.0 };
    }
    Some((cart, s))
}

/// The seat-of-player vehicle of every ride with seats (MQ101's).
pub fn ride_vehicles() -> Vec<u32> {
    SET_PIECES.iter().map(|p| p.seat_of_player).collect()
}

/// The riders' own seats on a ride's cart (theirs: no player's seat is one of them).
pub fn ride_riders(cart: u32) -> Vec<[f32; 2]> {
    SET_PIECES.iter().flat_map(|p| p.vehicles.iter()).find(|v| v.form == cart).map_or(Vec::new(), |v| v.taken.to_vec())
}

fn is_player_move(native: &str) -> bool {
    matches!(native, "game.playerdelayedmoveto" | "game.playermovetofacing" | "objectreference.moveto" | "objectreference.movetonode")
}

/// Where players stand when a script moves "the player" to one marker: a ring around it (slot 1 on the
/// marker), so four players don't land inside each other.
fn ring(slot: usize) -> (f32, f32) {
    if slot <= 1 {
        return (0.0, 0.0);
    }
    let k = (slot - 2) as f32;
    let (r, a) = (60.0 + 40.0 * (k / 6.0).floor(), std::f32::consts::TAU * (k % 6.0) / 6.0);
    (r * a.cos(), r * a.sin())
}

/// The commands one player's game gets for a call routed to everyone (fix patterns P0/P1/P2): the call as
/// it is, except where the script poses or moves "the player", which each party slot gets its own
/// version of. `slot` is 1-based.
pub fn personalize(c: &Call, slot: usize) -> Vec<Call> {
    let mut out = vec![c.clone()];
    if c.target != PLAYER_REF && c.target != 0 || slot <= 1 {
        return out;
    }
    let native = c.native.to_ascii_lowercase();
    let custom = |name: &str, args: Vec<CmdArg>| Call { native: name.into(), target: PLAYER_REF, alias: -1, args, route: Route::Everyone, root: Default::default() };
    if native == "actor.setvehicle" {
        let Some(CmdArg::Form(vehicle, ty)) = c.args.first() else { return out };
        if let Some(piece) = SET_PIECES.iter().find(|p| p.seat_of_player == *vehicle) {
            let (cart, [x, y, z, yaw]) = seat(piece, slot);
            out[0].args[0] = CmdArg::Form(cart, ty.clone());
            out.push(custom("ShieldKin.SeatOffset", vec![CmdArg::Form(cart, ty.clone()), CmdArg::Float(x), CmdArg::Float(y), CmdArg::Float(z), CmdArg::Float(yaw)]));
        }
    } else if is_player_move(&native) {
        // Without a navmesh: a ring around the marker (the game checks the line from the marker before
        // stepping anyone off it, so nobody ends up in or behind a wall).
        let (dx, dy) = ring(slot);
        out.push(custom("ShieldKin.Nudge", vec![CmdArg::Float(dx), CmdArg::Float(dy), CmdArg::Float(0.0)]));
    }
    out
}

#[derive(Clone, Debug)]
pub struct Call {
    pub native: String,
    pub target: u32,
    pub alias: i32, // on a quest alias (the target is the quest): its id; -1 otherwise
    pub args: Vec<CmdArg>,
    pub route: Route,
    /// (r494) the VM thread it came from (sk-papyrus model.rs `Root`): main.rs `story_outcome_run` sends a command whose root is a
    /// fragment the host's engine does not run to the world host too (`hostpuppet::root_reaches_host`)
    pub root: crate::papyrus::model::Root,
}

/// World-state natives: every game applies them, whoever the object is.
const WORLD_STATE: [&str; 17] = [
    "enable", "enablenowait", "disable", "disablenowait", "setopen", "lock", "blockactivation", "additem", "removeitem", "removeallitems", "setdestroyed", "delete",
    "addtofaction", "removefromfaction", "setfactionrank", "modfactionrank", "setrelationshiprank",
];

/// Where a script puts an NPC is the world's state too; what it does there is its owner's. (Sent to the owner
/// only, MQ101's MoveTos never reached the other games: Ulfric stayed in Windhelm's palace there, out of the
/// cart and the line-up, and Elenwen, sent home to the embassy, stood in Helgen; a replica is driven only where
/// its own copy is loaded.)
const PLACEMENT: [&str; 3] = ["moveto", "movetomyeditorlocation", "movetonode"];

/// (r620) The player's own relation to an actor: each game's own player's, so every game, not the actor's owner alone. MQ201 70's
/// Fragment_7 makes Alias_PlayerGearContainerHidden (00039F1E) the player's teammate and opens its inventory: Malborn's smuggle menu,
/// each member's own choice from their own pack (tests/mq201_gear_fanout.rs). SK_PLAYER_MENU_ALL=0: the owner alone, as before.
const PLAYER_RELATION: [&str; 2] = ["setplayerteammate", "openinventory"];

fn player_menu_all_on() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var("SK_PLAYER_MENU_ALL").map_or(true, |v| v != "0"))
}

fn wire_arg(v: &Value) -> CmdArg {
    match v.t {
        T::Int => CmdArg::Int(v.i),
        T::Float => CmdArg::Float(v.f),
        T::Bool => CmdArg::Bool(v.b),
        T::Str => CmdArg::Str(v.s.clone()),
        T::Object if v.h.form != 0 => CmdArg::Form(v.h.form, v.ty.clone()),
        _ => CmdArg::None, // None objects; arrays (no engine command in the main quest takes one yet)
    }
}

/// Story choices the party votes on (fix pattern P7, PLAN M1 criterion 10): mutually exclusive stages a
/// player's game sets when that player chooses (talking to Hadvar or Ralof). The first player to choose
/// opens the vote; the stage the party picks is the one that's set.
pub struct Decision {
    pub quest: u32,
    pub question: &'static str,
    pub options: &'static [(u16, &'static str)],
}

pub const DECISIONS: &[Decision] = &[Decision {
    quest: 0x0003372B, // MQ101: after the dragon, into the keep with one of them (sets the quest's FactionPath)
    question: "Who do you follow into the keep?",
    options: &[(210, "Hadvar, with the Imperials"), (220, "Ralof, with the Stormcloaks")],
}];

/// The decision (index) and option a stage request belongs to, if any.
pub fn decision_of(quest: u32, stage: u16) -> Option<(usize, usize)> {
    DECISIONS.iter().enumerate().find_map(|(d, dec)| (dec.quest == quest).then(|| dec.options.iter().position(|o| o.0 == stage).map(|k| (d, k))).flatten())
}

pub struct Story {
    model: Model,
    vm: Vm,
    /// (r807) the alias packages' quest order reads (`alias_order_reads`: a work count, read-only for the rules)
    alias_order_reads: std::cell::Cell<u64>,
    /// (r1140, `box_waits_for_scene`) a scene -> the stages its phases' fragments set, each with its phase (read once: the text never changes)
    scene_stage_phases: BTreeMap<u32, Vec<(u16, i32)>>,
    /// (r1032) who has which marker of which furniture (`seat_marker`)
    pub seats: crate::seatmarkers::Seats,
    forms: BTreeMap<String, u32>, // quest editor id -> form id (the timeline names quests)
    navmesh: Option<std::rc::Rc<crate::groundways::StoryNav>>,   // where players can stand (placing a party at one marker)
    /// dialogue.txt as the dialogue rules read it (sk-sim ai/dialogue.rs): the server decides conversations (talk.rs)
    pub dialogue: Option<sk_sim::ai::dialogue::Dialogue>,
    /// Scene playback (sk-papyrus scenes.rs: the same code the model gym runs), when the scene export (scenes.txt) is there:
    /// the server plays the scenes its scripts start, so a scene-end fragment sets its stage once for everyone. Without it the
    /// `Scene.*` commands stay the host game's (Route::Host).
    scenes: Option<crate::papyrus::scenes::Scenes>,
    scene_clock: Option<f64>,
    /// (round 401) `kill_stages`' table, read once (pathsetters.rs)
    kill_stages: Option<BTreeMap<(u32, u16), pathsetters::KillStage>>,
    /// (r466) `ref_anim_setters`' table, read once from the data: (quest, stage) -> (source, event)
    ref_anim: Option<BTreeMap<(u32, u16), Vec<(u32, String)>>>,
    /// (r796, 12-17) the story bodies the last taken runtime record placed (its `body` lines, `apply_bodies`): (reference, cell,
    /// position), for `record_npc_bodies`
    record_bodies: Vec<(u32, u32, [f32; 3])>,
    /// (r1102, `two_states_held`) the two-state activators whose script the last taken runtime record named. It writes only what is off a script's
    /// creation values, so a gate opened and shut again is there by name alone and the restore makes no instance of it.
    record_two: BTreeSet<u32>,
    /// (r1025) the created actors the last taken runtime record named, by this run's numbers: placed by it, not by the checkpoint's world.
    record_made: BTreeSet<u32>,
    /// (r1037, SK_CREATED_KEEPS_NUMBER) the characters the campaign's record names (its `bmade` lines: number -> quest, alias), from
    /// `keep_numbers`; None: this server did not restore with them.
    kept: Option<BTreeMap<u32, (u32, i32)>>,
    pub stages_run: u64,
    pub commands: u64,
    pub errors: u64,
    /// each restored quest's current stage when the ledger was restored (`restore`): the seed's or the last session's place in it
    restored_at: BTreeMap<u32, u16>,
    /// (r471) the server's story fights the last `restore` rebuilt (`restored_foes`)
    restored_foes: Vec<u32>,
    /// (r1021) and its fights between two actors, one of them created: (attacker, target)
    restored_pairs: Vec<(u32, u32)>,
    /// (r625) the actors a done stage's fragment restrained (Actor.SetRestrained(true)) and no later one let go, as the last `restore`'s
    /// re-read found them (`restored_restraints`): the story actors hold them as the live SetRestrained would (storyactors.rs)
    restored_restraints: Vec<u32>,
    /// (bench restore-replays, 12-25) The ledger's stage lines the last `restore` replayed, in order, and the scenes its re-read began
    /// for a done stage's fragment: (scene, quest, that stage). `restore_record_scenes` reads both.
    restored_ledger: Vec<(u32, u16)>,
    restored_scene_at: Vec<(u32, u32, i32)>,
    /// (mq-run round 150) the quests `seed_quests` started because the start saves run them (a game's own Story Manager started them
    /// before the checkpoint), not the server's own story: `own_spawn_quest` does not count them as the server's
    seeded_running: BTreeSet<u32>,
    /// (mq-run round 181) the start save's update registrations, armed once the shared clock reads the save's time (`arm_seed_timers`)
    seed_timers: Vec<crate::savefile::SavedTimer>,
    // Actors with authoritative checkpoint positions, including those at their placed spots.
    /// (mq-run round 131) the runtime-created quest items (a Create Reference to Object alias) a party member took: each one's take runs
    /// its scripts once (`created_item_taken`)
    items_taken: BTreeSet<u32>,
    /// (mq-run round 252) what the party took out of a holder's starting inventory (inventories.rs): (holder, item) -> count
    inv_taken: BTreeMap<(u32, u32), i32>,
    /// (round 131) the load doors (load_doors.txt `LD`): door -> (the door on the other side, where one is put: its cell's space, the
    /// position), for a crossing the story makes the party's (`party_crossing`)
    crossings: BTreeMap<u32, (u32, [f32; 3])>,
    /// (mq-run round 163) the story's fights between two of its actors (duels.rs: MQ206 140's Paarthurnax.StartCombat(Alduin)), whose
    /// blows are OnHit on the struck one with the other as the aggressor
    pub duels: crate::duels::Duels,
    /// (mq-run round 163) a dragon Dragonrend grounded (not a script's SetAllowFlying(false)) -> its last word's time: the Prevent
    /// Flying effect lapses `REND_SECS` later (`rend_lapses`)
    rend: BTreeMap<u32, f64>,
    /// (r1019) the model's enables are a runtime record's own (`apply_bodies`), not re-derived from the done stages
    pub enables_exact: bool,
    /// (r836, `SK_FACT_GRID_CELL`, on since batch 455, =0 off: `fact_grid_cell_on`) `place_of` gives a placed reference outside that the plugin keeps
    /// in its worldspace's persistent cell the exterior cell of the grid square it stands in: the cell every game files it under. Off:
    /// the persistent cell, which no game ever lists (`FactCells`).
    pub fact_grid_cell: bool,
    /// (r836) the world's persistent cells and exterior grid, built once from the world data (`fact_cells`)
    fact_cells: std::cell::OnceCell<FactCells>,
}

/// (r836) Where the games file a placed reference outside. A worldspace's persistent references sit in its persistent cell in the
/// plugin (world.txt R lines: Helgen's tower door 0010757B, its gates 000A9D96 / 000AA79F, the attack's markers: Tamriel's 00000D74),
/// but a game's engine has each one, once loaded, in the exterior cell of the grid square it stands in (`GetParentCell`: client
/// StatePipe.cpp `CellOf` for its reports, `ShownValue` for its digest, `near` on attach), and it never lists a persistent cell. So the
/// server's own fact on such a reference, filed under the persistent cell, was owed by no game (desync.rs `on_change`), in no cell's
/// digest the games compare, and never re-sent on approach: batch-1218-0407/96c3c152's door 0010757B, every one of that run's 15
/// server door / lock / enable facts. The export's persistent flag is not set for them (their CELL records carry XCLC 0,0), so a
/// persistent cell is read from the data: an exterior cell flagged persistent or without a grid, or one claiming the origin square
/// whose references mostly stand outside it (the catalogue: 46 cells, 24 371 references; no ordinary cell has more than a few strays).
#[derive(Default)]
pub struct FactCells {
    pub persistent: BTreeSet<u32>,
    /// (worldspace, grid x, grid y) -> its exterior cell (the persistent cells left out)
    pub grid: BTreeMap<(u32, i32, i32), u32>,
}

/// The grid square (4096 units) a position stands in.
pub fn grid_square(pos: [f32; 3]) -> (i32, i32) {
    ((pos[0] / 4096.0).floor() as i32, (pos[1] / 4096.0).floor() as i32)
}

impl FactCells {
    pub fn of(w: &crate::papyrus::model::WorldData) -> FactCells {
        let outside = |c: &crate::papyrus::model::CellData| !c.interior && c.world != 0;
        let mut out = FactCells::default();
        let mut origin: BTreeMap<u32, (u32, u32)> = BTreeMap::new(); // a cell claiming (0, 0) -> (its references, those outside the square)
        for (&id, c) in w.cells.iter().filter(|(_, c)| outside(c)) {
            if c.persistent || c.grid.is_none() {
                out.persistent.insert(id);
            } else if c.grid == Some((0, 0)) {
                origin.insert(id, (0, 0));
            }
        }
        if !origin.is_empty() {
            for r in w.refs.values() {
                if let Some(t) = origin.get_mut(&r.cell) {
                    t.0 += 1;
                    t.1 += (grid_square(r.pos) != (0, 0)) as u32;
                }
            }
        }
        out.persistent.extend(origin.into_iter().filter(|(_, (n, away))| away * 2 > *n).map(|(c, _)| c));
        for (&id, c) in w.cells.iter().filter(|(id, c)| outside(c) && !out.persistent.contains(id)) {
            if let Some((gx, gy)) = c.grid {
                out.grid.entry((c.world, gx, gy)).or_insert(id);
            }
        }
        out
    }
}

/// SK_FACT_GRID_CELL (r836, on since batch 455, =0 off): `Story::fact_grid_cell`.
pub fn fact_grid_cell_on() -> bool {
    std::env::var("SK_FACT_GRID_CELL").map_or(true, |v| v.trim() != "0") // (r836, 12-18; on since batch 455)
}

/// (mq-run round 163) VoiceDragonrendEffectScript (MGEF 0003EA30, Prevent Flying)'s duration in VoiceDragonrend3 (SPEL 00028345, the
/// catalogue's combat.json: 22 s; words 1 and 2 have 15 and 18, taken as 22: the words' level is not in `effects_applied`, a stand-in)
pub const REND_SECS: f64 = 22.0;

/// SK_STORY_REND_LAPSE=0: Dragonrend's grounding never lapses and a bleedout never ends (as before round 163)
pub fn rend_lapse_on() -> bool {
    std::env::var("SK_STORY_REND_LAPSE").map_or(true, |v| v != "0")
}

/// (round 522) `Model::placed_doors` from every `*-doors.json` of the first directory that has any: the story's own `dir`, then
/// SK_CATALOG, then the shared catalogue (`simhost::find_catalog`). Returns how many doors were read.
fn load_placed_doors(model: &mut crate::papyrus::model::Model, dir: &Path) -> usize {
    let mut dirs: Vec<std::path::PathBuf> = vec![dir.to_path_buf()];
    if let Ok(c) = std::env::var("SK_CATALOG") {
        dirs.push(c.into());
    }
    if let Some(d) = crate::simhost::find_catalog("helgen-doors.json").and_then(|p| p.parent().map(Path::to_path_buf)) {
        dirs.push(d);
    }
    placed_doors_from(model, &dirs)
}

/// (r737) `load_placed_doors` reads the doors files of every folder, not the first that has any
/// (a door an earlier folder gave keeps that folder's flags). The gym's server has SK_CATALOG=~/skyrimvr/sim/catalog (gym.sh), whose two
/// doors files (Helgen's and the keep's) are pretty-printed, which `Model::load_placed_doors` reads as none: that folder was taken, the
/// shared catalogue after it (~/sk-allq/catalog, every exported cell's) never read, and the gym's server had no placed door at all
/// (batch-1213-2313: "0 placed doors' record flags"): GetOpenState's placed state never served there, and a lever's door child
/// (SK_DOOR_CHILDREN) never moved for want of its state. (`SK_PLACED_DOORS_ALL`, r737, productionized by r760: on with SK_DOOR_CHILDREN
/// in section-03-mq103-180-182's PASS on build 433, batch-1214-0407/07e18a40, and leg 03's, batch-1214-0501/07e18a40; the Mac's catalogue
/// reads its 4022 entries either way. Its off path, the first folder with doors files only, is gone.)

/// The placed doors from every one of `dirs` with any `*-doors.json`, the earlier folder's word first. How many door entries were read
/// (a door two files list counts twice: the catalogue's 827 files hold 4022 entries, 2410 doors).
fn placed_doors_from(model: &mut crate::papyrus::model::Model, dirs: &[std::path::PathBuf]) -> usize {
    let mut read: Vec<&std::path::PathBuf> = Vec::new();
    let mut n = 0;
    for d in dirs {
        if read.contains(&d) {
            continue; // (SK_CATALOG is often the shared catalogue itself)
        }
        read.push(d);
        // (r603: with SK_CATALOG_EXTRA=1 the folder's add-on too, crate::catalog_extra; the catalogue's own file wins)
        let files: Vec<std::path::PathBuf> = crate::catalog_extra::list(d).into_iter().filter(|(n, _)| n.ends_with("-doors.json")).map(|(_, p)| p).collect();
        if files.is_empty() {
            continue;
        }
        let earlier = model.placed_doors.clone();
        for t in files.iter().filter_map(|p| std::fs::read_to_string(p).ok()) {
            n += model.load_placed_doors(&t);
        }
        model.placed_doors.extend(earlier);
    }
    n
}

impl Story {
    /// Loads a prepared game-data cache (gamedata::prepare): bindings.txt, world.txt, scripts/ (and dialogue.txt when
    /// present).
    pub fn load(dir: &Path) -> Result<Story, String> {
        let (mut model, vm) = crate::papyrus::runtime::load(dir)?;
        let forms = model.bindings.iter().filter(|(_, b)| b.editor_id != "-").map(|(&f, b)| (b.editor_id.clone(), f)).collect();
        let navmesh = std::fs::read(dir.join("navmesh.bin")).ok().and_then(|b| Navmeshes::read(&b).ok()).map(|n| std::rc::Rc::new(crate::groundways::StoryNav::new(n)));
        // (mq-run round 250) the scenes' escort walks path on this navmesh, as the story's puppets do (storyactors.rs: step 64, 4000 nodes)
        model.nav_path = navmesh.clone().map(|n| -> crate::papyrus::model::NavPath { std::rc::Rc::new(move |w, c, a, b| n.route(w, c, a, b, 64.0, 4000)) });
        // (r1158) the scenes' own walks: the way storyactors.rs `walk_goal` puts the body on
        model.walk_way = navmesh.clone().map(|n| -> crate::papyrus::model::NavPath { std::rc::Rc::new(move |w, c, a, b| crate::storyactors::scene_way(&n, w, c, a, b)) });
        // (r761, SK_SCENE_WAIT_REACH) the scenes' party wait asks whether a member can walk to its place: `nav_reach_of`
        model.nav_reach = navmesh.clone().map(|n| -> crate::papyrus::model::NavReach { std::rc::Rc::new(move |w, c, a, b| nav_reach_of(&n, w, c, a, b)) });
        // (r862) the leveled character lists' members (loadout.txt), for GetInFaction on an actor no pick decided (`base_faction_rank`)
        model.leveled_members = crate::simhost::loadout_catalog().map(|c| c.char_list_members()).unwrap_or_default();
        let dialogue_text = std::fs::read_to_string(dir.join("dialogue.txt")).ok();
        // the quests' DNAM flags: Run Once (0x100) never starts again once stopped (shared with the model gym)
        if let Some(t) = dialogue_text.as_deref() {
            crate::papyrus::runtime::load_run_once(&mut model, t);
        }
        let dialogue = dialogue_text.and_then(|t| sk_sim::ai::dialogue::Dialogue::parse(&t).ok());
        if let Some(d) = dialogue.as_ref() {
            crate::papyrus::runtime::start_game_enabled(&mut model, d); // the generic greeting quests are running from the first moment
        }
        // the load doors (a scene's walk across them: model.rs `walk_length`)
        // (a per-build export given as SK_CELL_CACHE -- the gym's story-data, extracted from the game's own Data -- wins over the
        // catalogue's copy, which can predate the export's newer fields: the scene actions' INAM `id=`)
        let mut load_text: Option<String> = None;
        let per_build = |name: &str| std::env::var("SK_CELL_CACHE").ok().map(|d| Path::new(&d).join(name)).filter(|p| p.exists());
        if let Some(t) = per_build("load_doors.txt").or_else(|| Some(dir.join("load_doors.txt")).filter(|p| p.exists())).or_else(|| crate::simhost::find_catalog("load_doors.txt")).and_then(|p| std::fs::read_to_string(p).ok()) {
            model.load_doors(&t);
            load_text = Some(t);
        }
        // (round 522) the cell data's placed doors (the catalogue's `*-doors.json`: each door's record flags), GetOpenState's placed
        // state for a door no fact or script has moved (sk-papyrus `Model::open_state_known`); the first directory that has them
        let n = load_placed_doors(&mut model, dir);
        println!("story: {n} placed doors' record flags (*-doors.json): GetOpenState's placed state");
        let scenes = std::env::var("SK_NO_SCENES").is_err().then(|| per_build("scenes.txt").or_else(|| Some(dir.join("scenes.txt")).filter(|p| p.exists()))).flatten().or_else(|| std::env::var("SK_NO_SCENES").is_err().then(|| crate::simhost::find_catalog("scenes.txt")).flatten())
            .and_then(|p| crate::papyrus::scenes::Scenes::load(&p, dialogue.as_ref().map(|d| std::rc::Rc::new(d.clone()))));
        // the AI packages' fragments ride in the same per-build export (scene_export.py `PF`): the server runs them when its sim's
        // package begins, ends or is changed away from (`package_event`)
        let mut scenes = scenes;
        if let Some(sc) = scenes.as_mut() {
            // how long the engine takes to say each line (gym.sh: voice_export.py, per build): a scene's dialogue action is done then
            if let Some(t) = per_build("line_secs.txt").or_else(|| crate::simhost::find_catalog("line_secs.txt")).and_then(|p| std::fs::read_to_string(p).ok()) {
                let n = sc.set_line_secs(&t);
                println!("story: {n} lines' speech times (line_secs.txt): a scene's line lasts the engine's speech time");
            }
        }
        if let Some(sc) = scenes.as_ref() {
            model.load_package_fragments(&sc.text());
            // (round 161) the SCEN/PACK records' own VMAD properties (scene_export.py `FP`); none: the stand-ins answer, logged once each
            println!("story: {} scene/package fragment script properties (scenes.txt FP)", model.world.fragment_props);
            model.load_world_locations(&sc.text()); // (the worldspaces' own locations ride there too: `WL`)
        }
        // the quests' Start Up and Shut Down stages (gym.sh: quest_catalog.py --startup; the catalogue's stages.txt predates its U lines)
        if let Some(p) = per_build("startup.txt").or_else(|| crate::simhost::find_catalog("startup.txt")) {
            let _ = model.load_stages(&p.to_string_lossy());
        }
        model.quests_started.clear();
        let mut st = Story { model, vm, forms, navmesh, dialogue, scenes, scene_clock: None, stages_run: 0, commands: 0, errors: 0, restored_at: BTreeMap::new(), restored_foes: Vec::new(), restored_pairs: Vec::new(), restored_restraints: Vec::new(), restored_ledger: Vec::new(), restored_scene_at: Vec::new(), seeded_running: BTreeSet::new(), seed_timers: Vec::new(), items_taken: BTreeSet::new(), inv_taken: BTreeMap::new(), crossings: BTreeMap::new(), duels: Default::default(), rend: BTreeMap::new(), kill_stages: None, ref_anim: None, enables_exact: false, record_bodies: Vec::new(), record_made: BTreeSet::new(), record_two: BTreeSet::new(), kept: None, alias_order_reads: Default::default(), seats: Default::default(), fact_grid_cell: fact_grid_cell_on(), fact_cells: Default::default(), scene_stage_phases: Default::default() };
        // (mq-run round 383) the reference script variables the lines read (`talk_parts`)
        if crate::papyrus::model::dlg_ref_vars_on() {
            let d = st.dialogue.as_ref();
            let vars: BTreeSet<(u32, String)> = d.into_iter().flat_map(|d| d.infos.values()).flat_map(|i| i.conds.iter()).filter(|c| c.func == 630 && c.p1 != 0).map(|c| (c.p1, c.text.as_str().to_ascii_lowercase())).filter(|k| k.1 != "::isopen_var").collect();
            st.model.dialogue_ref_vars = vars.into_iter().collect();
        }
        for w in load_text.iter().flat_map(|t| t.lines()).map(|l| l.split_whitespace().collect::<Vec<&str>>()).filter(|w| w.len() == 10 && w[0] == "LD") {
            let h = |x: &str| u32::from_str_radix(x, 16).ok();
            let f = |x: &str| x.parse::<f32>().ok();
            if let (Some(door), Some(dest), Some(x), Some(y), Some(z)) = (h(w[1]), h(w[6]), f(w[7]), f(w[8]), f(w[9])) {
                st.crossings.insert(door, (dest, [x, y, z]));
            }
        }
        st.hold_decisions();
        // (r1136, SK_CHARACTERS_BY_SPACE) the index of the characters by space is made here, not in the tick that first asks who stands near
        if crate::papyrus::model::characters_by_space_on() {
            let _ = st.model.characters_in(0);
        }
        Ok(st)
    }

    /// The TopicInfo event of a server-decided line (talk.rs): the info's Begin or End fragment runs in the VM; what it
    /// did (a stage set, commands) comes back like a stage's outcome. Nothing ran: an empty outcome.
    pub fn topic_info(&mut self, info: u32, speaker: u32, end: bool, now: f64) -> Outcome {
        let mut out = topic_info_parts(&mut self.model, &mut self.vm, &self.forms, info, speaker, end, now);
        self.play_scenes(&mut out);
        self.note(&out);
        out
    }

    /// The model, the VM and the editor-id table apart: the dialogue rules hold the model in their condition environment
    /// while a line's fragment runs in the VM (talk.rs `flush`'s `on_fragment`).
    pub fn parts(&mut self) -> (&mut Model, &mut Vm, &BTreeMap<String, u32>) {
        (&mut self.model, &mut self.vm, &self.forms)
    }

    /// (mq-run round 383) `parts` for deciding a conversation (main.rs `flush_talk`, hello.rs, the dialogue lab): first the reference
    /// script variables the lines' GetVMScriptVariable conditions name are copied from the VM to the model's `quest_vars`, which the
    /// dialogue rules read (`ModelEnv::vm_variable`). The leg mqrun-07-mq201 runs: Delphine's "not everyone is here" goodbye 000410D9
    /// (GetVMScriptVariable(000212FF, ::bAllTargetsInTrigger_var) == 0) was served for ever with the party and Delphine inside the
    /// cellar's defaultOnEnter box and the VM's variable at 1: the model's copy followed the VM for the quests' scripts and for scene
    /// conditions only, so MQ201DelphineIntroRiverwoodTopic never reached 000410DA and MQ201 40. `SK_DLG_REF_VARS=0`: as before.
    pub fn talk_parts(&mut self) -> (&mut Model, &mut Vm, &BTreeMap<String, u32>) {
        for (key, v) in self.vm.conditional_vars_of(&self.model.dialogue_ref_vars) {
            self.model.quest_vars.insert(key, v);
        }
        (&mut self.model, &mut self.vm, &self.forms)
    }

    /// Whether `quest`'s own scripts or its aliases' set `stage` with a literal (a function of theirs, its stage fragments included), or
    /// an alias's `stage` property does (defaultSetStageAliasScript): a stage a game may reach by its own rule, not only by a line or a
    /// scene the server runs (`line_setters`, `scene_setters`).
    fn quest_scripts_set(&mut self, quest: u32, stage: u16) -> bool {
        self.quest_scripts_set_on(quest, stage, false)
    }

    /// (mq-run round 381) `own`: a `SetStage(<stage>)` on a property of the quest's script that holds another quest does not count
    /// (QF_MQ103_000D0800 Fragment_5, the debug stage 1: `MQ102.SetStage(80)`, read as "MQ103's own scripts set MQ103 80", so the
    /// Irileth scene's 80 was never a scene's stage). `self`, a local (GetOwningQuest's) and an alias script's calls count as before.
    fn quest_scripts_set_on(&mut self, quest: u32, stage: u16, own: bool) -> bool {
        use crate::papyrus::pex::{Arg, Op};
        let Some(b) = self.model.bindings.get(&quest) else { return false };
        let by_prop = b.alias_props.values().flat_map(|s| s.values()).any(|p| p.get("stage").map(|v| v.as_int()) == Some(stage as i32));
        if by_prop {
            return true;
        }
        // (script, the variables of its properties that hold another quest's form)
        let mut scripts: Vec<(String, Vec<String>)> = Vec::new();
        for s in &b.scripts {
            let others = match b.props.get(&s.to_lowercase()) {
                Some(props) if own => props.iter().filter(|(_, v)| v.h.alias < 0 && v.h.form != 0 && v.h.form != quest && self.model.bindings.contains_key(&v.h.form)).map(|(k, _)| format!("::{}_var", k.to_lowercase())).collect(),
                _ => Vec::new(),
            };
            scripts.push((s.clone(), others));
        }
        scripts.extend(b.alias_scripts.values().flatten().map(|s| (s.clone(), Vec::new())));
        scripts.iter().any(|(s, others)| {
            self.vm.get_script(s).is_some_and(|sc| {
                sc.states.values().flat_map(|fns| fns.values()).any(|f| {
                    f.code.iter().any(|ins| {
                        ins.op == Op::CallMethod
                            && ins.args.len() >= 4
                            && ins.args[0].s().eq_ignore_ascii_case("SetStage")
                            && matches!(ins.args[3], Arg::Int(n) if n == stage as i32)
                            && !others.iter().any(|o| ins.args[1].s().eq_ignore_ascii_case(o))
                    })
                })
            })
        })
    }

    /// The scenes of `quest` the server plays now whose own fragments (begin, end, phase start and end: `Scenes::stages_set`) set
    /// `stage` with a literal, when nothing else of the quest sets it (`quest_scripts_set`). A game that reports such a stage played the
    /// scene in its own engine against its own copies of the actors. mq-run round 79, leg 9 (batch-1128-1729): MQ203RiverwoodScene
    /// 00037BDF phase 0 held on the server (no player in the inn with Delphine and Esbern) while the host's engine played its own copy
    /// of the scene with its own Delphine out on the road (that game's Delphine walked out of the inn to its own Esbern), ran phase 1's
    /// start fragment (`SetStage(40)`), and 40 came by its report. The server's scene sets it when its own phase ends.
    pub fn scene_setters(&mut self, quest: u32, stage: u16) -> Vec<u32> {
        // (r879: SK_REPORT_SCENE_STRICT retired, always on: its off path took a scene's stage from a game's report)
        if self.quest_scripts_set_on(quest, stage, true) {
            return Vec::new();
        }
        let Some(sc) = self.scenes.as_ref() else { return Vec::new() };
        // (mq-run round 288) and a playing scene flagged Stop Quest on End, for its quest's Shut Down stage: the scene's end stops the
        // quest (Model::stop_quest sets that stage). MQHighHrothgarTraining1 300 (leg 12, batch-1203-1207): Bjorn's engine played its
        // saved copy of MQHighHrothgarTraining1Scene 0010C04A (flags 0x13) to its end, and 300 came by his report.
        let shutdown = restore_start_scenes_on() && self.model.shutdown_stage.get(&quest) == Some(&(stage as i32));
        sc.of_quest(quest)
            .into_iter()
            .filter(|&f| {
                sc.is_playing(f)
                    && ((shutdown && sc.flags_of(f) & crate::papyrus::scenes::STOP_QUEST_ON_END != 0) || sc.stages_set(f, &mut self.vm).contains(&(stage as i32)))
            })
            .collect()
    }

    /// (mq-run round 381) The scenes of `quest` whose own fragments set `stage` with a literal, playing or not (waiting to begin, not
    /// started yet), when nothing else of the quest's scripts sets it (`quest_scripts_set`): `scene_setters` without its "plays now".
    /// The server plays every scene of the quests it runs; a game that reports such a stage played its own copy, whatever the server's
    /// copy does. Leg 1 (batch-1206-0850, 379cc960): MQ103 80 (MQ103IrilethScene 000D5323's Fragment_2) by the host's report while the
    /// server's copy waited to begin (Irileth still in MQ102DragonsreachScene2), accepted: `scene_setters` asks `is_playing`, and
    /// `quest_scripts_set` read QF_MQ103's `MQ102.SetStage(80)` as MQ103's own setter of 80 (`quest_scripts_set_on`'s `own`).
    pub fn scene_owned_setters(&mut self, quest: u32, stage: u16) -> Vec<u32> {
        if self.quest_scripts_set_on(quest, stage, true) {
            return Vec::new();
        }
        let Some(sc) = self.scenes.as_ref() else { return Vec::new() };
        sc.of_quest(quest).into_iter().filter(|&f| sc.stages_set(f, &mut self.vm).contains(&(stage as i32))).collect()
    }

    /// (mq-run round 381) The stages of other quests whose own fragment calls `SetStage(stage)` on a property of its script that holds
    /// `quest` (MQ102 0004E50D 150's Fragment_115: `MQ103.SetStage(8)`): (quest, stage). `stage_fragment_setters` across quests.
    pub fn cross_fragment_setters(&mut self, quest: u32, stage: u16) -> Vec<(u32, u16)> {
        use crate::papyrus::pex::{Arg, Op};
        let mut cands: Vec<(u32, u16, String, String, Vec<String>)> = Vec::new();
        for (&oq, b) in self.model.bindings.iter().filter(|(oq, _)| **oq != quest) {
            for f in b.fragments.iter().filter(|f| f.stage >= 0) {
                let Some(props) = b.props.get(&f.script.to_lowercase()) else { continue };
                let names: Vec<String> = props.iter().filter(|(_, v)| v.h.alias < 0 && v.h.form == quest).map(|(k, _)| format!("::{}_var", k.to_lowercase())).collect();
                if !names.is_empty() {
                    cands.push((oq, f.stage as u16, f.script.clone(), f.function.clone(), names));
                }
            }
        }
        let mut out = Vec::new();
        for (oq, at, script, function, names) in cands {
            let Some(f) = self.vm.get_script(&script).and_then(|sc| sc.states.get("").and_then(|fns| fns.get(&function.to_lowercase())).cloned()) else { continue };
            let sets = f.code.iter().any(|ins| {
                ins.op == Op::CallMethod
                    && ins.args.len() >= 4
                    && ins.args[0].s().eq_ignore_ascii_case("SetStage")
                    && names.iter().any(|n| ins.args[1].s().eq_ignore_ascii_case(n))
                    && matches!(ins.args[3], Arg::Int(n) if n == stage as i32)
            });
            if sets && !out.contains(&(oq, at)) {
                out.push((oq, at));
            }
        }
        out
    }

    /// (mq-run round 381, `SK_REPORT_SCENE_STRICT`) Why a game's report of (quest, stage) is not the game's to make, beyond the rules
    /// before it (`scene_setters`: a playing scene; round 190's follow rule: a refused stage of the same quest), or None:
    /// (a) only a scene of the quest sets it (`scene_owned_setters`), whether the server's copy plays, waits to begin or has not started;
    /// (b) a stage fragment sets it (this quest's or another's: `stage_fragment_setters`, `cross_fragment_setters`), and that stage is
    ///     not reached here and is itself the server's: its report was refused (`refused`), or only a scene sets it (a).
    /// The server's own VM sets the stage when its scene's fragment or the refused stage's fragment runs. Leg 1 (batch-1206-0850):
    /// MQ102 150 refused from the host (MQ102DragonsreachScene2 plays here), then MQ103 8 (150's Fragment_115) and MQ103 80
    /// (MQ103IrilethScene's fragment; the server's copy waited to begin) from the same game, both accepted.
    pub fn strict_report_block(&mut self, quest: u32, stage: u16, refused: &dyn Fn(u32, u16) -> bool) -> Option<String> {
        // (r879: SK_REPORT_SCENE_STRICT retired, always on)
        if std::env::var("SK_STORY_SCENE_REPORTS").is_err() {
            let scenes = self.scene_owned_setters(quest, stage);
            if !scenes.is_empty() {
                let names: Vec<String> = scenes.iter().take(4).map(|f| format!("{f:08X}")).collect();
                return Some(format!("a scene's stage (set by a fragment of {}, the server's scene, not playing here yet)", names.join(" ")));
            }
        }
        if std::env::var("SK_STORY_FOLLOW_REPORTS").is_err() {
            let mut from: Vec<(u32, u16)> = self.stage_fragment_setters(quest, stage).into_iter().map(|t| (quest, t)).collect();
            from.extend(self.cross_fragment_setters(quest, stage));
            let mut waits = Vec::new();
            for (q, t) in from {
                // (not past: a quest restored beyond the stage never runs its fragment again, so nothing waits for it)
                if !self.is_past(q, t) && (refused(q, t) || (std::env::var("SK_STORY_SCENE_REPORTS").is_err() && !self.scene_owned_setters(q, t).is_empty())) {
                    waits.push(format!("{q:08X} {t}"));
                }
            }
            if !waits.is_empty() {
                return Some(format!("the fragment of {} sets it, the server's own stage (refused from a game or a scene's) and not reached here", waits.join(", ")));
            }
        }
        None
    }

    /// (r1140, partygate.rs `story_first_on`) The playing scene that says the trigger box `volume` is entered before its turn, as (scene, its phase,
    /// the later phase, the stage that one sets): of a main-quest stage the box would set now, a scene of its quest playing here will set
    /// that same stage itself, in a phase after the one it is in: the story gets there without the box. Helgen's keep: 00020167 sets
    /// 240 255 265 268 270 300 in phases 7 8 14 22 27 31, so in phase 6 001041AB (270) is still to come. A stage already done does not
    /// count; a scene's begin and end fragments do not either (what ends the scene may be the box). A phase gone by no longer speaks, so
    /// no box waits longer than its scene plays.
    pub fn box_waits_for_scene(&mut self, volume: u32) -> Option<(u32, i32, i32, u16)> {
        let own = self.trigger_story_stages(volume);
        for (q, s) in own {
            let Some(sc) = self.scenes.as_ref() else { return None };
            let playing: Vec<(u32, i32)> = sc.playing_phases().into_iter().filter(|p| p.1 == q).map(|p| (p.0, p.2)).collect();
            for (f, phase) in playing {
                if !self.scene_stage_phases.contains_key(&f) {
                    let v: Vec<(u16, i32)> = self.scenes.as_ref()?.stage_phases(f, &mut self.vm).into_iter().filter(|x| x.1 >= 0 && x.1 != i32::MAX).filter_map(|x| Some((u16::try_from(x.0).ok()?, x.1))).collect();
                    self.scene_stage_phases.insert(f, v);
                }
                // (`own` holds undone stages only)
                if let Some(x) = self.scene_stage_phases[&f].iter().find(|x| x.0 == s && x.1 > phase) {
                    return Some((f, phase, x.1, x.0));
                }
            }
        }
        None
    }

    /// (r624) The scenes of `quest` whose own fragments set `stage` (`Scenes::stages_set`), playing or not, and whether any plays.
    pub fn scenes_setting(&mut self, quest: u32, stage: u16) -> (Vec<u32>, bool) {
        let Some(sc) = self.scenes.as_ref() else { return (Vec::new(), false) };
        let scenes: Vec<u32> = sc.of_quest(quest).into_iter().filter(|&f| sc.stages_set(f, &mut self.vm).contains(&(stage as i32))).collect();
        let playing = scenes.iter().any(|&f| sc.is_playing(f));
        (scenes, playing)
    }

    /// (mq-run round 155) For a stage only a scene of `quest` sets (its own fragments: `Scenes::stages_set`) and no such scene is
    /// playing: the quest's stages whose fragments start one of those scenes (`Start` / `ForceStart` on the scene property, the
    /// rule `restore_scenes` reads), as (scene, stage). MQ105 56/58/59/60/75/80 are MQ105EinarthTeachScene 0002F5BE's fragments;
    /// its starter is stage 20's Fragment_96, set by the High Hrothgar box 000649BC (prereq 5) that the mqrun path never lists.
    pub fn scene_starters(&mut self, quest: u32, stage: u16) -> Vec<(u32, u16)> {
        use crate::papyrus::pex::Op;
        let Some(sc) = self.scenes.as_ref() else { return Vec::new() };
        let scenes: Vec<u32> = sc.of_quest(quest).into_iter().filter(|&f| sc.stages_set(f, &mut self.vm).contains(&(stage as i32))).collect();
        if scenes.is_empty() || scenes.iter().any(|&f| sc.is_playing(f)) {
            return Vec::new();
        }
        let Some(b) = self.model.bindings.get(&quest) else { return Vec::new() };
        let props = b.props.clone();
        let frags: Vec<(i32, String, String)> = b.fragments.iter().map(|f| (f.stage, f.script.clone(), f.function.clone())).collect();
        let mut out = Vec::new();
        for (at, script, function) in frags {
            let Some(f) = self.vm.get_script(&script).and_then(|sc| sc.states.get("").and_then(|fns| fns.get(&function.to_lowercase())).cloned()) else { continue };
            for ins in f.code.iter().filter(|i| i.op == Op::CallMethod && i.args.len() >= 2) {
                let method = ins.args[0].s().to_lowercase();
                let var = ins.args[1].s().to_lowercase();
                let Some(prop) = var.strip_prefix("::").and_then(|v| v.strip_suffix("_var")) else { continue };
                let form = props.get(&script.to_lowercase()).and_then(|p| p.get(prop)).map_or(0, |v| v.h.form);
                if (method == "start" || method == "forcestart") && scenes.contains(&form) && at >= 0 && !out.contains(&(form, at as u16)) {
                    out.push((form, at as u16));
                }
            }
        }
        out
    }

    /// (mq-run round 128) The placed references whose own `defaultSetStageActSCRIPT` sets `quest`'s `stage` on an activation by anyone
    /// (`requirePlayerActivation` false), when nothing else of the quest's scripts sets it (`quest_scripts_set`). Both who can pull one
    /// are the server's: a player's activation is the arbitration's grant (an activator's `act`, a lever furniture's `furn`), run here
    /// (Story::activated); an NPC's is its scene package on the server (scenes.rs `ScenePackages::activate`). A game that reports such a
    /// stage had its own engine's NPC pull its own copy. Leg 14 (round 123's run): MQ303 40 by #1's report, its own gatekeeper at its
    /// own TrapLever 0004DE4D / 000D2E7A (stage 40, prereq 10). Empty with `SK_STORY_ACTIVATE_REPORTS=1` (the caller's switch).
    pub fn activate_setters(&mut self, quest: u32, stage: u16) -> Vec<u32> {
        let w = &self.model.world;
        let refs: Vec<u32> = w
            .props
            .iter()
            .filter_map(|(&r, by_script)| {
                let p = by_script.get("defaultsetstageactscript")?;
                let mine = p.get("myquest").is_some_and(|v| v.h.form == quest) && p.get("stage").is_some_and(|v| v.as_int() == stage as i32);
                let anyone = !p.get("requireplayeractivation").is_some_and(|v| v.truthy());
                (mine && anyone && w.refs.contains_key(&r)).then_some(r)
            })
            .collect();
        if refs.is_empty() || self.quest_scripts_set(quest, stage) {
            return Vec::new();
        }
        refs
    }

    /// The animation events the server watches for `quest` whose handler sets `stage` with a literal: (source, event) for each of the
    /// model's live `RegisterForAnimationEvent` watches on the quest or one of its aliases, when one of the quest's (or its aliases')
    /// scripts' `OnAnimationEvent` sets it. Those events are the server's to decide (host.rs `seated`, `anim_tick`: the stated stand-ins
    /// for a server NPC's behaviour graph). mq-run round 81: MQ203 48 is MQ203QuestScript.OnAnimationEvent's, on Esbern's
    /// `AnimObjectUnequip` (registered by QF_MQ203 Fragment_52 at 40 and MQ203EsbernScript.OnLoad for 40..47), which the server sends
    /// when its MQ203RiverwoodScene phase 14 seats him at the table (MQ203EsbernToTable); leg 9's 48 came by the host's report, from
    /// its own engine's Esbern. Empty when no such watch is live (the server would not set it then: a report stays accepted).
    pub fn anim_setters(&mut self, quest: u32, stage: u16) -> Vec<(u32, String)> {
        use crate::papyrus::pex::{Arg, Op};
        let watches: Vec<(u32, String)> =
            self.model.anim_watches.iter().filter(|w| w.h.form == quest).map(|w| (w.source, w.event.clone())).collect();
        let scripts: Vec<String> =
            self.model.bindings.get(&quest).map(|b| b.scripts.iter().chain(b.alias_scripts.values().flatten()).cloned().collect()).unwrap_or_default();
        let sets = !watches.is_empty()
            && scripts.iter().any(|s| {
                self.vm.get_script(s).is_some_and(|sc| {
                    sc.states.values().filter_map(|fns| fns.get("onanimationevent")).any(|f| {
                        f.code.iter().any(|ins| {
                            ins.op == Op::CallMethod && ins.args.len() >= 4 && ins.args[0].s().eq_ignore_ascii_case("SetStage") && matches!(ins.args[3], Arg::Int(n) if n == stage as i32)
                        })
                    })
                })
            });
        let mut out = if sets { watches } else { Vec::new() };
        // (r466) and the placed references' own scripts: a ref script that registers for an animation event and whose
        // OnAnimationEvent sets the stage through its properties (dragonTowerWallScript on 0006CF54: myQuest / myQuestStage 103, its
        // base's myEvent "Begin"). Its registration is made when its OnLoad runs (host.rs `cell_load_except`), so it is read here from
        // the data, not from the live watches.
        for w in self.ref_anim_setters(quest, stage) {
            if !out.contains(&w) {
                out.push(w);
            }
        }
        out
    }

    /// (r466) The placed references whose own scripts (on the reference or its base) set `stage` of `quest` in OnAnimationEvent, with the
    /// event their RegisterForAnimationEvent names (a literal, or a string property of the reference or its base): (source, event). The
    /// source is the reference itself when the script registers for its own graph (`self`), else 0 (not resolved statically).
    pub fn ref_anim_setters(&mut self, quest: u32, stage: u16) -> Vec<(u32, String)> {
        if self.ref_anim.is_none() {
            self.ref_anim = Some(self.ref_anim_table());
        }
        self.ref_anim.as_ref().and_then(|t| t.get(&(quest, stage)).cloned()).unwrap_or_default()
    }

    /// (r466) Every (quest, stage) a placed reference's own OnAnimationEvent sets (`ref_anim_setters`' table), with its setters.
    pub fn ref_anim_stages(&mut self) -> Vec<((u32, u16), Vec<(u32, String)>)> {
        if self.ref_anim.is_none() {
            self.ref_anim = Some(self.ref_anim_table());
        }
        self.ref_anim.as_ref().map(|t| t.iter().map(|(k, v)| (*k, v.clone())).collect()).unwrap_or_default()
    }

    /// (r1122, SK_REPORT_PREP) `ref_anim_setters`' table made now, before the server serves: it reads the scripts of every scripted
    /// placed reference (1346 files the opening has not read), from the data alone, so the first refused stage report of a campaign
    /// does not read them while three players wait. How many (quest, stage) it names; None when it stood already.
    pub fn prepare_reports(&mut self) -> Option<usize> {
        if self.ref_anim.is_some() {
            return None;
        }
        self.ref_anim = Some(self.ref_anim_table());
        self.ref_anim.as_ref().map(|t| t.len())
    }

    fn ref_anim_table(&mut self) -> BTreeMap<(u32, u16), Vec<(u32, String)>> {
        use crate::papyrus::pex::Op;
        use crate::papyrus::vm::Handle;
        let low = |s: &str| s.to_ascii_lowercase();
        let refs: BTreeSet<u32> = self.model.world.cell_scripted.values().flatten().copied().collect();
        let mut out: BTreeMap<(u32, u16), Vec<(u32, String)>> = BTreeMap::new();
        for r in refs {
            let base = self.model.world.refs.get(&r).map_or(0, |x| x.base);
            let mut scripts: Vec<String> = Vec::new();
            for owner in [r, base] {
                for s in self.model.world.scripts.get(&owner).into_iter().flatten() {
                    if !scripts.iter().any(|x| x.eq_ignore_ascii_case(s)) {
                        scripts.push(s.clone());
                    }
                }
            }
            for script in scripts {
                // the script (or a parent) handles OnAnimationEvent and calls RegisterForAnimationEvent
                let mut chain = Vec::new();
                let mut name = script.clone();
                while !name.is_empty() && chain.len() < 6 {
                    let Some(sc) = self.vm.get_script(&name) else { break };
                    name = sc.parent.clone();
                    chain.push(sc);
                }
                let has_handler = chain.iter().any(|sc| sc.states.values().any(|f| f.contains_key("onanimationevent")));
                if !has_handler {
                    continue;
                }
                let register = chain.iter().flat_map(|sc| sc.states.values().flat_map(|f| f.values())).find_map(|f| {
                    let code = &f.code;
                    let p = code.iter().position(|i| i.op == Op::CallMethod && i.args.first().is_some_and(|a| a.s().eq_ignore_ascii_case("registerForAnimationEvent")))?;
                    let ins = &code[p];
                    let src = ins.args.get(3).map(|a| low(a.s())).unwrap_or_default();
                    // `cast ::tempN self` before the call: the reference's own graph
                    let own = src == "self" || code[..p].iter().any(|c| c.op == Op::Cast && c.args.len() >= 2 && low(c.args[0].s()) == src && low(c.args[1].s()) == "self");
                    Some((own, ins.args.get(4).map(|a| a.s().to_string()).unwrap_or_default()))
                });
                let Some((own, ev)) = register else { continue };
                // the properties: the base's, then the reference's over them
                let mut props: BTreeMap<String, Value> = BTreeMap::new();
                for owner in [base, r] {
                    if let Some(p) = self.model.world.props.get(&owner).and_then(|m| m.iter().find(|(k, _)| k.eq_ignore_ascii_case(&script)).map(|(_, v)| v.clone())) {
                        props.extend(p);
                    }
                }
                let (_, stages) = scan_switches(&mut self.vm, &self.model, &script, Some(&props), Handle::form(r), "onanimationevent");
                if stages.is_empty() {
                    continue;
                }
                // the event: a literal, or an auto property's variable (`<prop>_var`) read from the properties
                let pname = low(ev.trim_start_matches("::")).trim_end_matches("_var").to_string();
                let event = props.iter().find(|(k, v)| low(k) == pname && v.t == T::Str).map(|(_, v)| v.s.clone()).unwrap_or(ev);
                for qs in stages {
                    let e = out.entry(qs).or_default();
                    let w = (if own { r } else { 0 }, event.clone());
                    if !e.contains(&w) {
                        e.push(w);
                    }
                }
            }
        }
        out
    }

    /// Starts scene `form` as its quest's scripts would (`Scene.Start`); false when it does not start (no scene export, its quest not
    /// running); true when it already plays. Tests and fixtures: a scene a script outside the seed started (MQ203RiverwoodScene, by Esbern's arrival).
    pub fn start_scene(&mut self, form: u32) -> bool {
        self.scenes.as_mut().is_some_and(|sc| sc.start(form))
    }

    /// The topic infos of `quest` whose own Begin or End fragment sets `stage` with a literal (`SetStage(<n>)`, as `Scenes::stages_set`
    /// reads a scene's): a line that advances the story. The server runs those lines (talk.rs, its scenes) and their fragments in its VM;
    /// a game that reports such a stage ran the line in its own engine (mq-run round 74, leg 6: MQ106 72 by Iddra's info 000C81D8 in the
    /// host's own Dialogue Menu while the server's conversation was Freya's). Only the infos the bindings give a fragment are read.
    /// Empty when anything else of the quest sets it too (a function of its own or its aliases' scripts with the literal, its stage
    /// fragments included, or an alias's `stage` property: defaultSetStageAliasScript): MQ106 70 is MQ106Script.OnGainLOS's as well as
    /// two guards' lines', so a game's 70 may be its line of sight, not a line.
    pub fn line_setters(&mut self, quest: u32, stage: u16) -> Vec<u32> {
        use crate::papyrus::pex::{Arg, Op};
        if self.quest_scripts_set(quest, stage) {
            return Vec::new();
        }
        let infos: Vec<(u32, String, Vec<String>)> = self
            .model
            .world
            .info_fragments
            .iter()
            .filter(|(i, _)| self.model.world.info_quests.get(i) == Some(&quest))
            .map(|(&i, (s, b, e))| (i, s.clone(), b.iter().chain(e.iter()).cloned().collect()))
            .collect();
        let mut out = Vec::new();
        for (info, script, functions) in infos {
            let Some(sc) = self.vm.get_script(&script) else { continue };
            let sets = functions.iter().any(|f| {
                sc.states.get("").and_then(|fns| fns.get(&f.to_lowercase())).is_some_and(|f| {
                    f.code.iter().any(|ins| {
                        ins.op == Op::CallMethod && ins.args.len() >= 4 && ins.args[0].s().eq_ignore_ascii_case("SetStage") && matches!(ins.args[3], Arg::Int(n) if n == stage as i32)
                    })
                })
            });
            if sets {
                out.push(info);
            }
        }
        out
    }

    /// (mq-run round 137) The Hello infos (topic category 7, subtype 79: an NPC's idle greeting) of `quest` whose Begin / End fragment
    /// sets `stage` with a literal: MQ102A 60, Hadvar's 0002C654 (MQ102Hello). The server says these itself (hello.rs), so a game's report
    /// of such a stage is its own engine's greeting (main.rs `stage_verdict`). Empty without dialogue.txt.
    pub fn hello_setters(&mut self, quest: u32, stage: u16) -> Vec<u32> {
        use crate::papyrus::pex::{Arg, Op};
        let Some(d) = self.dialogue.as_ref() else { return Vec::new() };
        let infos: Vec<(u32, String, Vec<String>)> = self
            .model
            .world
            .info_fragments
            .iter()
            .filter(|(i, _)| self.model.world.info_quests.get(i) == Some(&quest))
            .filter(|(i, _)| d.infos.get(i).and_then(|x| d.topics.get(&x.topic)).is_some_and(|t| t.category == 7 && t.subtype == sk_sim::ai::dialogue::SUB_HELLO))
            .map(|(&i, (s, b, e))| (i, s.clone(), b.iter().chain(e.iter()).cloned().collect()))
            .collect();
        let mut out = Vec::new();
        for (info, script, functions) in infos {
            let Some(sc) = self.vm.get_script(&script) else { continue };
            let sets = functions.iter().any(|f| {
                sc.states.get("").and_then(|fns| fns.get(&f.to_lowercase())).is_some_and(|f| {
                    f.code.iter().any(|ins| ins.op == Op::CallMethod && ins.args.len() >= 4 && ins.args[0].s().eq_ignore_ascii_case("SetStage") && matches!(ins.args[3], Arg::Int(n) if n == stage as i32))
                })
            });
            if sets {
                out.push(info);
            }
        }
        out.sort_unstable();
        out
    }

    /// The actors whose own alias scripts are the only setters of `quest`'s `stage` (a literal `SetStage(n)` in an alias script that a
    /// running alias holding an actor carries): e.g. MQ106 110, MQ106DragonScript on alias 47 (Sahloknir), its OnCombatStateChanged and
    /// OnHit. Empty when anything else sets it too: the quest's own scripts (its stage fragments included), an alias's `stage` property,
    /// an info's fragment (`line_setters`), a package fragment, or a fragment of one of the quest's scenes that is not playing on the
    /// server (`Scenes::stages_set`; one playing here sets it when the server's scene gets there). A game that
    /// reports such a stage ran that actor's event in its own engine (mq-run round 80: MQ106 110 by Freya's report while the host's engine
    /// ran Sahloknir; its fragment set 100 and 102 and stopped the dragon scene before 80 and 90).
    pub fn alias_event_setters(&mut self, quest: u32, stage: u16) -> Vec<u32> {
        use crate::papyrus::pex::{Arg, Op};
        let lit = |ins: &crate::papyrus::pex::Instruction| {
            ins.op == Op::CallMethod && ins.args.len() >= 4 && ins.args[0].s().eq_ignore_ascii_case("SetStage") && matches!(ins.args[3], Arg::Int(n) if n == stage as i32)
        };
        let Some(b) = self.model.bindings.get(&quest).cloned() else { return Vec::new() };
        if b.alias_props.values().flat_map(|s| s.values()).any(|p| p.get("stage").map(|v| v.as_int()) == Some(stage as i32)) {
            return Vec::new();
        }
        let sets = |vm: &mut Vm, s: &str| vm.get_script(s).is_some_and(|sc| sc.states.values().flat_map(|fns| fns.values()).any(|f| f.code.iter().any(lit)));
        if b.scripts.iter().any(|s| sets(&mut self.vm, s)) {
            return Vec::new();
        }
        if self.line_setters_any(quest, stage) {
            return Vec::new();
        }
        // (the quest's own packages, as `set_elsewhere`: a package fragment sets its owner quest's stage. The whole game's held every
        // literal of any quest's: PF_MQ304AlduinDevourLostSoul4_000EA301 (MQ304's) has SetStage(110), so MQ106 110 read as "a package
        // sets it too" and a game's 110 was accepted while the server held Sahloknir: mq-run round 126)
        let pkg_scripts: Vec<String> =
            self.model.world.package_fragments.iter().filter(|(&p, _)| self.model.package_quest(p) == quest).map(|(_, (s, _))| s.clone()).collect();
        if pkg_scripts.iter().any(|s| sets(&mut self.vm, s)) {
            return Vec::new();
        }
        if let Some(sc) = self.scenes.as_ref() {
            let text = sc.text();
            let q = format!("quest={quest:08X}");
            let forms: Vec<u32> = text
                .lines()
                .filter(|l| l.starts_with("S ") && l.split_whitespace().any(|w| w == q))
                .filter_map(|l| l.split_whitespace().nth(1).and_then(|f| u32::from_str_radix(f, 16).ok()))
                .collect();
            // a scene that sets it and is playing on the server does not count: the server's scene sets it when it gets there (MQ106
            // 110 is also MQ106AlduinScene's end and phase-16 fragment: a game's 110 while the server's scene plays ran ahead of it). A
            // scene that sets it and is not playing here does: a game's engine may be playing it.
            if forms.iter().any(|&f| !sc.is_playing(f) && sc.stages_set(f, &mut self.vm).contains(&(stage as i32))) {
                return Vec::new();
            }
        }
        let holders: BTreeMap<i32, u32> = self.alias_holders(quest).into_iter().collect();
        let mut out = Vec::new();
        for (alias, scripts) in &b.alias_scripts {
            if scripts.iter().any(|s| sets(&mut self.vm, s)) {
                match holders.get(alias) {
                    Some(&actor) => out.push(actor),
                    None => return Vec::new(), // (an alias that holds no actor here, or a location's: not an actor's own event)
                }
            }
        }
        out
    }

    /// (mq-run round 144) `alias_event_setters`' actors when every alias script function that sets `stage` is an OnLocationChange: the
    /// actor's own location change, which the server raises itself from where it has the actor (host.rs `npc_location_tick`; its walks,
    /// its follows, its MoveTos). MQ106 80 (MQ106DelphineScript), MQ203 20 and 80 (MQ203EsbernScript). Empty otherwise.
    pub fn location_setters(&mut self, quest: u32, stage: u16) -> Vec<u32> {
        use crate::papyrus::pex::{Arg, Op};
        let actors = self.alias_event_setters(quest, stage);
        if actors.is_empty() {
            return actors;
        }
        let Some(b) = self.model.bindings.get(&quest).cloned() else { return Vec::new() };
        for s in b.alias_scripts.values().flatten() {
            let Some(sc) = self.vm.get_script(s) else { continue };
            let other = sc.states.values().flat_map(|fns| fns.iter()).any(|(n, f)| {
                !n.eq_ignore_ascii_case("OnLocationChange")
                    && f.code.iter().any(|ins| ins.op == Op::CallMethod && ins.args.len() >= 4 && ins.args[0].s().eq_ignore_ascii_case("SetStage") && matches!(ins.args[3], Arg::Int(n) if n == stage as i32))
            });
            if other {
                return Vec::new();
            }
        }
        actors
    }

    /// Whether something of `quest` other than the two a game may run on its own copy of the story sets `stage` with a literal: an
    /// alias's `stage` property, the quest's own scripts but its stage fragments (QF_: the server runs each when it sets that stage, so a
    /// game's copy only repeats the server's), an info's fragment, a fragment of one of its scenes that is not playing on the server, and
    /// (by the flags) its aliases' scripts and the package fragments. The exclusive half of `player_alias_event_setters` and `package_setters`.
    fn set_elsewhere(&mut self, quest: u32, stage: u16, alias_scripts: bool, packages: bool) -> bool {
        use crate::papyrus::pex::{Arg, Op};
        let lit = |ins: &crate::papyrus::pex::Instruction| {
            ins.op == Op::CallMethod && ins.args.len() >= 4 && ins.args[0].s().eq_ignore_ascii_case("SetStage") && matches!(ins.args[3], Arg::Int(n) if n == stage as i32)
        };
        let Some(b) = self.model.bindings.get(&quest).cloned() else { return true };
        if b.alias_props.values().flat_map(|s| s.values()).any(|p| p.get("stage").map(|v| v.as_int()) == Some(stage as i32)) {
            return true;
        }
        let sets = |vm: &mut Vm, s: &str| vm.get_script(s).is_some_and(|sc| sc.states.values().flat_map(|fns| fns.values()).any(|f| f.code.iter().any(lit)));
        if b.scripts.iter().filter(|s| !s.to_ascii_lowercase().starts_with("qf_")).any(|s| sets(&mut self.vm, s)) {
            return true;
        }
        if alias_scripts && b.alias_scripts.values().flatten().any(|s| sets(&mut self.vm, s)) {
            return true;
        }
        if self.line_setters_any(quest, stage) {
            return true;
        }
        if packages {
            // (the quest's own packages: a package fragment sets its owner quest's stage. The whole game's would hold every literal
            // 110 of any quest's package: MQ104 110 is set by some other quest's package fragment's SetStage(110))
            let pkg_scripts: Vec<String> =
                self.model.world.package_fragments.iter().filter(|(&p, _)| self.model.package_quest(p) == quest).map(|(_, (s, _))| s.clone()).collect();
            if pkg_scripts.iter().any(|s| sets(&mut self.vm, s)) {
                return true;
            }
        }
        if let Some(sc) = self.scenes.as_ref() {
            let q = format!("quest={quest:08X}");
            let forms: Vec<u32> = sc
                .text()
                .lines()
                .filter(|l| l.starts_with("S ") && l.split_whitespace().any(|w| w == q))
                .filter_map(|l| l.split_whitespace().nth(1).and_then(|f| u32::from_str_radix(f, 16).ok()))
                .collect();
            if forms.iter().any(|&f| !sc.is_playing(f) && sc.stages_set(f, &mut self.vm).contains(&(stage as i32))) {
                return true;
            }
        }
        false
    }

    /// The player-alias event handlers (`Script.Event`) that are the only setters of `quest`'s `stage` besides its stage fragments: a
    /// literal `SetStage(n)` in a script on an alias the player fills, in one of the events the server itself sends to every player's
    /// alias scripts (`SERVER_PLAYER_EVENTS`: host.rs `location_change`, `object_equipped`, `spell_cast`). Empty when anything else
    /// sets it (`set_elsewhere`), when an alias that is not the player's sets it, or when another of the player's events does (one the
    /// server does not send: a game's engine may be the only one to see it). A game that reports such a stage ran the event on its own
    /// copy of the quest, whose variables only the server's stage fragments set: mq-run round 101, leg 4 (batch-1129-1011): MQ104 110
    /// by Bjorn's report 0.7 s after the server's 92, at the watchtower. MQ104PlayerScript.OnLocationChange sets 110 on entering
    /// Whiterun or High Hrothgar, or anywhere outdoors out of combat once GameDaysPassed passes greybeardSummonsTimer, which stage 90's
    /// fragment sets to GameDaysPassed + 1. Bjorn's game never ran that fragment (it is the server's), so its timer was 0 and leaving
    /// the watchtower set 110. The server's own OnLocationChange (timer set) sets 110 on the party's way into Whiterun.
    pub fn player_alias_event_setters(&mut self, quest: u32, stage: u16) -> Vec<String> {
        use crate::papyrus::pex::{Arg, Op};
        if self.set_elsewhere(quest, stage, false, true) {
            return Vec::new();
        }
        let Some(b) = self.model.bindings.get(&quest).cloned() else { return Vec::new() };
        let mut out = Vec::new();
        for (alias, scripts) in &b.alias_scripts {
            for s in scripts {
                let Some(sc) = self.vm.get_script(s) else { continue };
                let fns: Vec<String> = sc
                    .states
                    .values()
                    .flat_map(|fns| fns.iter())
                    .filter(|(_, f)| {
                        f.code.iter().any(|ins| {
                            ins.op == Op::CallMethod && ins.args.len() >= 4 && ins.args[0].s().eq_ignore_ascii_case("SetStage") && matches!(ins.args[3], Arg::Int(n) if n == stage as i32)
                        })
                    })
                    .map(|(n, _)| n.to_ascii_lowercase())
                    .collect();
                if fns.is_empty() {
                    continue;
                }
                if self.model.start_fill(quest, *alias) != PLAYER_REF || fns.iter().any(|n| !SERVER_PLAYER_EVENTS.contains(&n.as_str())) {
                    return Vec::new();
                }
                out.extend(fns.into_iter().map(|n| format!("{}.{n}", s.to_ascii_lowercase())));
            }
        }
        out.sort();
        out.dedup();
        out
    }

    /// The actors whose alias package's own fragment (PF_, a package of `quest`) is the only setter of `quest`'s `stage` besides its
    /// stage fragments: the holders of the aliases whose package stack carries such a package. Empty when anything else sets it
    /// (`set_elsewhere`, the alias scripts included), or when such a package is on no alias of the quest that an actor holds. The server
    /// ends an owner-reported actor's alias package by the owner's report (simhost.rs `away_packages`) and runs its End fragment; a game
    /// whose copy of the actor is a replica ran the package in its own engine: mq-run round 101, leg 4 (batch-1129-1011): MQ104 48 by
    /// Freya's report 56 s after 46. Irileth (owner-reported, the host's) was in Whiterun; Freya's own engine had her copy in Tamriel
    /// ("not our world: left where this game's story has it"), its low process finished MQ104IrilethToFortExterior at the fort (her probe:
    /// (6474,-13917), the alias target 0005A6D2 at (6427,-13913)) and PF_MQ104IrilethToFortExterio_0005C9EB set 48.
    pub fn package_setters(&mut self, quest: u32, stage: u16) -> Vec<u32> {
        if self.set_elsewhere(quest, stage, true, false) {
            return Vec::new();
        }
        let pkgs = self.stage_packages(quest, stage);
        let Some(b) = self.model.bindings.get(&quest) else { return Vec::new() };
        let mut out = Vec::new();
        for p in pkgs {
            let holders: Vec<u32> = b.alias_packages.iter().filter(|(_, st)| st.contains(&p)).map(|(&a, _)| self.model.start_fill(quest, a)).collect();
            if holders.is_empty() || holders.iter().any(|&h| h == 0 || h == PLAYER_REF) {
                return Vec::new();
            }
            out.extend(holders);
        }
        out.sort_unstable();
        out.dedup();
        out
    }

    /// (mq-run round 190) The stages of `quest` whose own stage fragment sets `stage` of the same quest with a literal (`SetStage` on
    /// `self`): MQ104 200 is MQ104 170's Fragment_75 (`SetStage(200)`), and 180's and another's. main.rs `stage_verdict` refuses a
    /// game's report of such a stage while one of these was refused from a game (the server's own rule sets it, e.g. its scene's end)
    /// and is not done here: the game reached it only through its own run of that refused stage's fragment.
    pub fn stage_fragment_setters(&mut self, quest: u32, stage: u16) -> Vec<u16> {
        use crate::papyrus::pex::{Arg, Op};
        let Some(b) = self.model.bindings.get(&quest) else { return Vec::new() };
        let frags: Vec<(i32, String, String)> = b.fragments.iter().map(|f| (f.stage, f.script.clone(), f.function.clone())).collect();
        let mut out = Vec::new();
        for (at, script, function) in frags {
            if at < 0 || at as u16 == stage {
                continue;
            }
            let Some(f) = self.vm.get_script(&script).and_then(|sc| sc.states.get("").and_then(|fns| fns.get(&function.to_lowercase())).cloned()) else { continue };
            let sets = f.code.iter().any(|ins| {
                ins.op == Op::CallMethod
                    && ins.args.len() >= 4
                    && ins.args[0].s().eq_ignore_ascii_case("SetStage")
                    && ins.args[1].s().eq_ignore_ascii_case("self")
                    && matches!(ins.args[3], Arg::Int(n) if n == stage as i32)
            });
            if sets && !out.contains(&(at as u16)) {
                out.push(at as u16);
            }
        }
        out
    }

    /// (mq-run round 144) The packages of `quest` whose own fragment sets `stage` with a literal (`package_setters`' packages).
    pub fn stage_packages(&mut self, quest: u32, stage: u16) -> Vec<u32> {
        use crate::papyrus::pex::{Arg, Op};
        let lit = |ins: &crate::papyrus::pex::Instruction| {
            ins.op == Op::CallMethod && ins.args.len() >= 4 && ins.args[0].s().eq_ignore_ascii_case("SetStage") && matches!(ins.args[3], Arg::Int(n) if n == stage as i32)
        };
        let frags: Vec<(u32, String, Vec<String>)> = self
            .model
            .world
            .package_fragments
            .iter()
            .filter(|(&p, _)| self.model.package_quest(p) == quest)
            .map(|(&p, (s, f))| (p, s.clone(), f.iter().flatten().map(|n| n.to_ascii_lowercase()).collect()))
            .collect();
        let mut pkgs = Vec::new();
        for (p, script, fns) in frags {
            let Some(sc) = self.vm.get_script(&script) else { continue };
            if fns.iter().any(|n| sc.states.get("").and_then(|m| m.get(n)).is_some_and(|f| f.code.iter().any(lit))) {
                pkgs.push(p);
            }
        }
        pkgs
    }

    /// Whether any info's fragment of `quest` sets `stage` (line_setters' info half, whatever else sets it).
    fn line_setters_any(&mut self, quest: u32, stage: u16) -> bool {
        use crate::papyrus::pex::{Arg, Op};
        let infos: Vec<(String, Vec<String>)> = self
            .model
            .world
            .info_fragments
            .iter()
            .filter(|(i, _)| self.model.world.info_quests.get(i) == Some(&quest))
            .map(|(_, (s, b, e))| (s.clone(), b.iter().chain(e.iter()).cloned().collect()))
            .collect();
        infos.into_iter().any(|(script, functions)| {
            let Some(sc) = self.vm.get_script(&script) else { return false };
            functions.iter().any(|f| {
                sc.states.get("").and_then(|fns| fns.get(&f.to_lowercase())).is_some_and(|f| {
                    f.code.iter().any(|ins| ins.op == Op::CallMethod && ins.args.len() >= 4 && ins.args[0].s().eq_ignore_ascii_case("SetStage") && matches!(ins.args[3], Arg::Int(n) if n == stage as i32))
                })
            })
        })
    }

    /// Counts an outcome that was produced through `topic_info_parts`.
    pub fn note(&mut self, out: &Outcome) {
        self.commands += out.commands as u64;
        self.errors += out.errors.len() as u64;
    }

    /// (r1065) Whether the server's own run of `script`'s handler of `event` is the whole of it (ownevents.rs `handler_read`).
    pub fn handler_read(&mut self, script: &str, event: &str) -> Option<Option<crate::ownevents::Keep>> {
        crate::ownevents::handler_read(&self.model, &mut self.vm, script, event)
    }

    /// The model, read only (party travel's ways out of interiors over its load doors: main.rs `travel_with`).
    pub fn model(&self) -> &Model {
        &self.model
    }

    /// The model, for the dialogue rules' condition environment (papyrus::model::ModelEnv).
    pub fn model_mut(&mut self) -> &mut Model {
        &mut self.model
    }

    /// A running quest's alias holds this reference (filled, or a forced / unique-actor alias the engine filled at the quest's start):
    /// a story NPC (the server's view of the Story Guardian's critical set, client/src/Story.cpp `Scan`).
    pub fn holds(&self, form: u32) -> bool {
        form != 0 && form != PLAYER_REF && !crate::papyrus::host::alias_handles(&self.model, form).is_empty()
    }

    /// The running quests (the Story Manager's list is built from these, in form order: talk.rs).
    pub fn running_quests(&self) -> Vec<u32> {
        self.model.quests.iter().filter(|(_, q)| q.running).map(|(&f, _)| f).collect()
    }

    /// (mq-run round 125) The actor bases (NPC_ / LVLN, the world export's record type) a Story Manager event quest creates for its
    /// aliases (ALCO), when the server's own story does not run it; empty otherwise (not an event quest, no created actor, or running
    /// here: the server's own Story Manager started it). A game that reports such a quest's stage had it started by its own Story
    /// Manager, and its created actors exist in that game only (leg 6, batch-1130-0338: DLC2CultistAmbush 0403546D's Cultists, alias 6
    /// = 040365F6, in Freya's game; accepted by her report, the server's VM ran stage 10 and DLC2MQ01 5 from it).
    /// (mq-run round 150) A quest running only because the start saves ran it (`seed_quests`: its Story Manager start was a game's,
    /// before the checkpoint) is not the server's: leg 6 (batch-1130-1418/285677df-1) seeded from m9h4-cave, whose three saves run
    /// DLC2CultistAmbush at stage 1; the server started it from the seed and accepted #1's report of 10 as "running here".
    /// A stage the server's own rule sets on it since (`set_stage`) makes it the server's. `SK_STORY_SEEDED_SPAWN=1`: the old way.
    pub fn own_spawn_quest(&self, quest: u32) -> Vec<u32> {
        let seeded = self.seeded_running.contains(&quest) && std::env::var("SK_STORY_SEEDED_SPAWN").map_or(true, |v| v != "1");
        if !seeded && self.model.quests.get(&quest).is_some_and(|q| q.running) {
            return Vec::new();
        }
        let Some(b) = self.model.bindings.get(&quest) else { return Vec::new() };
        if b.start_event.is_empty() && !self.radiant(quest) {
            return Vec::new();
        }
        let types = &self.model.world.types;
        b.creates.values().copied().filter(|base| matches!(types.get(base).map(String::as_str), Some("NPC_") | Some("LVLN"))).collect()
    }

    /// A quest the story manager starts (radiant): each game's own fills its aliases from that game's event.
    pub fn radiant(&self, quest: u32) -> bool {
        self.model.story_nodes.values().any(|n| n.quests.iter().any(|&(q, _)| q == quest))
    }

    /// Whether a quest's stage has already run here (a second request for it is a duplicate).
    /// The story decisions' option stages are the party's to set (DECISIONS): no script sets one itself. A script that tries (a
    /// trigger box a player walked into: MQ101's 210 from Hadvar's door ran with no vote, the mqchain's Ralof run) is noted instead.
    pub fn hold_decisions(&mut self) {
        for d in DECISIONS {
            for &(stage, _) in d.options {
                self.model.held_stages.insert((d.quest, stage as i32));
            }
        }
    }

    /// The decision stages the scripts asked for since the last call (see `hold_decisions`), in order, each once.
    pub fn take_held_asks(&mut self) -> Vec<(u32, u16)> {
        let mut out: Vec<(u32, u16)> = Vec::new();
        for (q, s) in std::mem::take(&mut self.model.held_asked) {
            if !out.contains(&(q, s as u16)) {
                out.push((q, s as u16));
            }
        }
        out
    }

    /// (mq-run round 237) The two-state activators the server's own activations flipped since the last call (papyrus host.rs
    /// `activate_ref`: an activate child of what a scene's Activate package pulled): (reference, open, its activate parent). The
    /// story already reads each as the reference's isOpen; the server makes each an `act2` fact for the games.
    /// (round 508b) The server's own open state of `r` for a causer-less report with no ledger value (statepipe.rs
    /// `unprompted_set_open`'s `placed`): a two-state activator's isOpen (its placed script property, or what the server's VM left), else
    /// a door the server's scripts moved (`door_state`). None: the server does not know (a door placed shut is not in the data).
    pub fn placed_open(&self, r: u32) -> Option<i32> {
        if let Some(open) = self.model.two_state_open(r) {
            return Some(open as i32);
        }
        if let Some(s) = self.model.door_state(r) {
            return Some(matches!(s, 1 | 2) as i32);
        }
        // (r883, SK_PLACED_OPEN_ANSWERED) a door nothing has moved: its placed state from the cell data's record flags
        crate::savetruth::placed_open_on().then(|| self.model.placed_door_open(r)).flatten().map(|o| o as i32)
    }

    /// (r883, savetruth.rs SK_KINDS_DIGEST) A placed door's lock as the cell data has it (the server's where no fact has moved it).
    pub fn placed_locked(&self, r: u32) -> Option<bool> {
        self.model.placed_locked.get(&r).copied()
    }

    /// (r1102, savetruth.rs SK_KINDS_DIGEST_DOORS) The placed doors that swing (no load door) whose placed state the server knows: door -> the
    /// cell its facts are filed under (`place_of`).
    pub fn swinging_doors(&self) -> Vec<(u32, u32)> {
        let known = self.model.placed_doors.keys().copied().filter(|&d| !self.crossings.contains_key(&d) && self.model.placed_door_open(d).is_some());
        known.map(|d| (d, self.place_of(d).0)).collect()
    }

    /// (r883) The placed doors the cell data has locked.
    pub fn placed_locked_doors(&self) -> Vec<u32> {
        self.model.placed_locked.iter().filter(|(_, &l)| l).map(|(&r, _)| r).collect()
    }

    /// (r883, clock.rs SK_CLOCK_OWN_CALENDAR) A new game's calendar from the data (Skyrim.esm GLOB, world.txt G lines): (GameDaysPassed's
    /// whole days + GameHour / 24, TimeScale). None: the export has no GameDaysPassed.
    pub fn record_calendar(&self) -> Option<(f64, f64)> {
        let g = &self.model.world.globals;
        let days = *g.get(&0x39)? as f64;
        let hour = g.get(&0x38).copied().unwrap_or(0.0) as f64;
        Some((days.floor() + hour / 24.0, g.get(&0x3A).copied().unwrap_or(20.0) as f64))
    }

    pub fn take_act2_flips(&mut self) -> Vec<(u32, bool, u32)> {
        std::mem::take(&mut self.model.act2_flips)
    }

    pub fn is_done(&self, quest: u32, stage: u16) -> bool {
        self.model.quests.get(&quest).is_some_and(|q| q.done.contains(&(stage as i32)))
    }

    /// A two-state activator's open state as the server holds it (its `act2` fact: a stage's lever pull, a game's accepted use):
    /// default2stateactivator's Conditional `isOpen`, which scene and package conditions read by GetVMScriptVariable (630) on the
    /// reference. The model's script variables were the quests' only, so the reference's read 0 for ever: batch-1124-1157 leg 0,
    /// MQ101KeepIntroSceneA 00020167 phase 15 ("::isOpen_var" of gate 00090A05 == 1) held for 600 s with the gate open on the server.
    pub fn set_two_state(&mut self, form: u32, open: bool) -> bool {
        let key = (form, "::isopen_var".to_string());
        let v = if open { 1.0 } else { 0.0 };
        self.model.quest_vars.insert(key, v) != Some(v)
    }

    /// (r1102, restorefacts.rs) The two-state activators the server holds a state of its own for, and that state: one whose `isOpen` was
    /// moved (a script, a lever, a record's), or whose script has run here or in the campaign's record, back at its placed state included.
    pub fn two_states_held(&self) -> Vec<(u32, bool)> {
        let moved = self.model.quest_vars.keys().filter(|(_, v)| v == "::isopen_var").map(|(r, _)| *r);
        let ran = self.vm.reference_states().into_iter().filter(|(_, s, _)| crate::storyact::TWO_STATE.contains(&s.as_str())).map(|(r, ..)| r);
        let all: BTreeSet<u32> = moved.chain(ran).chain(self.record_two.iter().copied()).collect();
        all.into_iter().filter_map(|r| Some((r, self.model.two_state_open(r)?))).collect()
    }

    /// (r1102) The puzzle pillars and claw rings whose script stands on a face here (`rotor_face`); one still turning has none yet.
    pub fn rotors_held(&self) -> Vec<(u32, i32)> {
        let on: BTreeSet<u32> = self.vm.reference_states().into_iter().filter(|(.., st)| st.starts_with("position")).map(|(r, ..)| r).collect();
        on.into_iter().filter_map(|r| Some((r, self.rotor_face(r).filter(|&f| f > 0)?))).collect()
    }

    /// (r1102) The claw doors' keyholes whose script is done here (playeruse.rs `tell_face`'s `solved`).
    pub fn keyholes_solved(&self) -> Vec<u32> {
        self.vm.reference_states().into_iter().filter(|(_, s, st)| s == "hallofstorieskeyholescript" && st == "done").map(|(r, ..)| r).collect()
    }

    /// (r1102) Every reference the server has on or off against its placed state, with what it has, in order.
    pub fn switched_from_placed(&self) -> Vec<(u32, bool)> {
        let m = &self.model;
        let mut out: Vec<(u32, bool)> = m.refs.iter().filter(|(r, s)| s.enabled == m.world.initially_disabled.contains(r)).map(|(&r, s)| (r, s.enabled)).collect();
        out.sort_unstable();
        out
    }

    /// The value a GetVMQuestVariable / GetVMScriptVariable condition reads for `form`'s variable `var` (lower-case, as conditions name it).
    pub fn script_var(&self, form: u32, var: &str) -> Option<f32> {
        self.model.quest_vars.get(&(form, var.to_string())).copied()
    }

    /// Whether a game's report of (quest, stage) is behind the story: the stage is done, or it is below the quest's current stage as
    /// the ledger was restored (a seed or a resumed campaign: the quest was past it before this session; the ledger does not list every
    /// stage the saves' quests ran, so a game loaded from an older save reports one again). mq-run round 26, leg 4: MQ103 60 (#3)
    /// with the restored ledger at MQ103 190, counted as first reached by a game's report.
    pub fn is_past(&self, quest: u32, stage: u16) -> bool {
        self.is_done(quest, stage) || self.restored_at.get(&quest).is_some_and(|&cur| stage < cur)
    }

    /// What each stage's lever pull drives (storyact.rs): the alias scripts that set a stage on activation, their references' activate
    /// children that are two-state activators, and the state they are left in.
    pub fn activation_rules(&self) -> crate::storyact::Rules {
        crate::storyact::Rules::from_model(&self.model)
    }

    /// The puzzle pillars the server holds (puzzles.rs, mq-run round 111): every pillar script of the world export whose code is a
    /// rotor, its rule read from that code by the story's script loader.
    pub fn puzzles(&mut self) -> crate::puzzles::Puzzles {
        let Story { model, vm, .. } = self;
        crate::puzzles::Puzzles::from_model(model, &mut |name| vm.get_script(name))
    }

    /// A placed reference's position in the world export (mq-run round 116: the pilot's pillar table, puzzles.rs `pilot_json`).
    pub fn ref_pos(&self, form: u32) -> Option<[f32; 3]> {
        self.model.world.refs.get(&form).map(|r| r.pos)
    }

    /// How many load doors the story knows (0: a scene's Travel to another space never arrives).
    pub fn load_doors(&self) -> usize {
        self.model.doors.len()
    }

    /// Activate parents from a file of world.txt `XA <ref> <parent>` lines (`--activate-parents`: a catalogue made before world.txt
    /// carried them), and the trigger volumes' primitives from its `XP <ref> <bx> <by> <bz> <type> <scale>` lines (the same catalogue
    /// has none: no story trigger fired from the players' poses, mq-run round 12's MQ106 20). Returns how many lines were read.
    /// The linked references (world.txt R lines' `<keyword>:<target>`) of every placed reference that has none here, from another
    /// world.txt: the gym's story catalogue predates its links (carts.rs `heal_links`: a patrol's route is its nodes' links). Returns
    /// how many references got theirs.
    pub fn add_links(&mut self, world_txt: &str) -> usize {
        let mut n = 0;
        let refs = std::rc::Rc::make_mut(&mut self.model.world.refs);
        for line in world_txt.lines().filter(|l| l.starts_with("R ") && l.contains(':')) {
            let t: Vec<&str> = line.split_whitespace().collect();
            let Some(Ok(r)) = t.get(1).map(|x| u32::from_str_radix(x, 16)) else { continue };
            let Some(rf) = refs.get_mut(&r) else { continue };
            if !rf.links.is_empty() {
                continue;
            }
            for l in t.iter().skip(10).filter(|x| x.contains(':')) {
                let (k, target) = l.split_once(':').unwrap();
                if let (Ok(k), Ok(target)) = (u32::from_str_radix(k, 16), u32::from_str_radix(target, 16)) {
                    rf.links.push((k, target));
                }
            }
            n += usize::from(!rf.links.is_empty());
        }
        n
    }

    /// (r958) Reads what the alias fills' search needs of every placed actor (fillscan.rs), once the world's references are complete.
    pub fn warm_fills(&mut self) {
        self.model.warm_fills();
    }

    /// Drops every placed reference's linked references: the story's world as the gym's shared catalogue has it (an export from before
    /// the XLKR read), for the tests that replay a leg on that catalogue (mq-run round 106). Returns how many references had links.
    pub fn strip_links(&mut self) -> usize {
        let refs = std::rc::Rc::make_mut(&mut self.model.world.refs);
        let mut n = 0;
        for rf in refs.values_mut() {
            n += usize::from(!rf.links.is_empty());
            rf.links.clear();
        }
        n
    }

    pub fn add_activate_parents(&mut self, text: &str) -> usize {
        let mut n = 0;
        let mut enable_parents = 0;
        for line in text.lines() {
            let t: Vec<&str> = line.split_whitespace().collect();
            if let ["XP", r, bx, by, bz, kind, scale] = t.as_slice() {
                let f = |x: &str| x.parse::<f32>().ok();
                if let (Ok(r), Some(bx), Some(by), Some(bz), Ok(kind), Some(scale)) = (u32::from_str_radix(r, 16), f(bx), f(by), f(bz), kind.parse::<i32>(), f(scale)) {
                    // (as world.txt's own XP in model.rs: a box (1) or a sphere (2), its half-extents scaled)
                    if kind == 1 || kind == 2 {
                        self.model.world.primitives.insert(r, ([bx * scale, by * scale, bz * scale], kind == 2));
                        n += 1;
                    }
                }
                continue;
            }
            if let ["XE", r, p, flags] = t.as_slice() {
                // (enable parents, XESP: the shared catalogue's world.txt predates them; mq-run round 100, Skuldafn's Nahkriin)
                if let (Ok(r), Ok(p), Ok(flags)) = (u32::from_str_radix(r, 16), u32::from_str_radix(p, 16), flags.parse::<u32>()) {
                    self.model.world.add_enable_parent(r, p, flags & 1 != 0);
                    enable_parents += 1;
                    n += 1;
                }
                continue;
            }
            if let ["D", r] = t.as_slice() {
                // (references that start disabled: the shared catalogue's world.txt predates its D lines)
                if let Ok(r) = u32::from_str_radix(r, 16) {
                    self.model.start_disabled(r);
                    n += 1;
                }
                continue;
            }
            if let [tag, r, p] = t.as_slice() {
                if let (true, Ok(r), Ok(p)) = (*tag == "XA", u32::from_str_radix(r, 16), u32::from_str_radix(p, 16)) {
                    let v = self.model.world.activate_parents.entry(r).or_default();
                    if !v.contains(&p) {
                        v.push(p);
                    }
                    n += 1;
                }
            }
        }
        if enable_parents > 0 {
            // (the children of a parent that starts off start off; D lines in the same file came first)
            self.model.settle_enable_parents();
        }
        n
    }

    /// How many references have an enable parent (world.txt or --activate-parents XE lines).
    pub fn enable_parents(&self) -> usize {
        self.model.world.enable_parent.len()
    }

    /// A placed reference's cell and space (its worldspace outside, the cell itself inside): where its facts belong (0, 0: unknown).
    /// (r836, `fact_grid_cell`) Outside, the cell the games file it under: a reference in its worldspace's persistent cell is in the
    /// exterior cell of its grid square (`grid_cell_of`). An actor keeps its placed cell: where it stands now is not the data's.
    pub fn place_of(&self, r: u32) -> (u32, u32) {
        let w = &self.model.world;
        let Some(placed) = w.refs.get(&r) else { return (0, 0) };
        let cell = placed.cell;
        let space = w.cells.get(&cell).filter(|c| !c.interior && c.world != 0).map_or(cell, |c| c.world);
        if self.fact_grid_cell && space != cell {
            if let Some(g) = self.grid_cell_of(r) {
                return (g, space);
            }
        }
        (cell, space)
    }

    /// (r836) The world's persistent cells and exterior grid (`FactCells`), read from the world data at the first use.
    pub fn fact_cells(&self) -> &FactCells {
        self.fact_cells.get_or_init(|| FactCells::of(&self.model.world))
    }

    /// (r836) The exterior cell a placed reference that the plugin keeps in its worldspace's persistent cell stands in: its grid
    /// square's (the position the data places it at). None: not in a persistent cell (an ordinary cell's reference stays where the
    /// plugin put it, a stray past the square's edge included), an actor, or a square with no cell in the data (the server cannot
    /// know its cell; the persistent cell is kept).
    pub fn grid_cell_of(&self, r: u32) -> Option<u32> {
        let w = &self.model.world;
        let placed = w.refs.get(&r)?;
        let world = w.cells.get(&placed.cell).filter(|c| !c.interior && c.world != 0)?.world;
        if self.is_actor(r) || w.types.get(&r).is_some_and(|t| t == "ACHR") {
            return None;
        }
        let fc = self.fact_cells();
        if !fc.persistent.contains(&placed.cell) {
            return None;
        }
        let (gx, gy) = grid_square(placed.pos);
        fc.grid.get(&(world, gx, gy)).copied()
    }

    /// (r836, `fact_grid_cell`) The cell of a fact about something the server's own sim or fight has standing at `pos` in `space` (an
    /// actor's death, seat, hand): an interior space is its own cell; in a worldspace, the exterior cell of that grid square, where every
    /// game's engine has an actor standing there. Off, or a square with no cell in the data: `space`, as before (no game lists it).
    pub fn fact_cell_at(&self, space: u32, pos: [f32; 3]) -> u32 {
        if !self.fact_grid_cell || space == 0 || self.model.world.cells.get(&space).is_some_and(|c| c.interior || c.world == 0) {
            return space;
        }
        let (gx, gy) = grid_square(pos);
        self.fact_cells().grid.get(&(space, gx, gy)).copied().unwrap_or(space)
    }

    /// (mq-run round 402) Every reference under `form` through enable parents (world.txt XE lines: its enable children, theirs, and so
    /// on; a cycle walked once), `form` itself not among them: what follows it when a script switches it (`Model::follow_enable_parent`).
    pub fn enable_tree(&self, form: u32) -> Vec<u32> {
        let kids = &self.model.world.enable_children;
        let mut seen = std::collections::BTreeSet::from([form]);
        let (mut out, mut todo) = (Vec::new(), vec![form]);
        while let Some(p) = todo.pop() {
            for &(kid, _) in kids.get(&p).into_iter().flatten() {
                if seen.insert(kid) {
                    out.push(kid);
                    todo.push(kid);
                }
            }
        }
        out
    }

    /// (mq-run round 413, partygate.rs) The walls a player's entry into the trigger box `volume` would switch ON, read from the data
    /// the server loads and with nothing run: the box's scripts' OnTriggerEnter (the reference's and its base's; `scan_switches`) give
    /// the references they Enable / Disable and the stages they set; each stage not done yet gives its fragments' the same way (a
    /// fragment's own SetStage followed too); and each switched reference's enable-parent subtree (world.txt XE lines, the "opposite"
    /// flag turned) gives the CollisionMarkers (base 00000021: the class "marker" of tools/linux/barriers.py) that are off now and
    /// would be on. Empty: an ordinary box. An over-count is possible (a branch the script would not take is read as taken); a wall
    /// switched by a script this does not follow (a scene's end, a timer, a stage held in a variable) is not seen.
    /// (r444, the lock-down's exceptions table) The placed trigger boxes whose own OnTriggerEnter scripts set (quest, stage), read as
    /// `trigger_walls` reads them (`scan_switches`, nothing run): the server runs those boxes from its own player poses (storytrig.rs),
    /// so a stage set here is the server's rule, not a game's report.
    pub fn trigger_setters(&mut self, quest: u32, stage: u16) -> Vec<u32> {
        use crate::papyrus::vm::Handle;
        let mut out = Vec::new();
        for (volume, ..) in self.trigger_volumes() {
            let Some(base) = self.model.world.refs.get(&volume).map(|r| r.base) else { continue };
            let mut hit = false;
            for owner in [volume, base] {
                let scripts: Vec<String> = self.model.world.scripts.get(&owner).cloned().unwrap_or_default().into_iter().collect();
                for script in scripts {
                    let props = self.ref_script_props(volume, &script);
                    let (_, stages) = scan_switches(&mut self.vm, &self.model, &script, props.as_ref(), Handle::form(volume), "ontriggerenter");
                    hit |= stages.contains(&(quest, stage));
                }
            }
            if hit {
                out.push(volume);
            }
        }
        out
    }

    /// (r528) A placed reference's property values for `script`, as the engine binds them: its base's (world.txt `P <base>` rows),
    /// then the reference's own over them, property by property. None: neither has any. Before r528 the static reads
    /// (`trigger_setters`, `trigger_stages_static`, `trigger_walls`) took the first owner's map WHOLE, so a reference that overrides
    /// one property lost the rest: Helgen Keep's follow-who boxes 00103AF4/5 carry only `iFactionStage` (210/220) while their base
    /// 00103AF3 carries `MQ101`, and `MQ101.SetStage(iFactionStage)` read as setting nothing; the party gate never held them
    /// (diag-tower-403 Q2).
    pub fn ref_script_props(&self, r: u32, script: &str) -> Option<BTreeMap<String, Value>> {
        let base = self.model.world.refs.get(&r).map_or(0, |x| x.base);
        let mut out: Option<BTreeMap<String, Value>> = None;
        for owner in [base, r] {
            if let Some(p) = self.model.world.props.get(&owner).and_then(|m| m.iter().find(|(k, _)| k.eq_ignore_ascii_case(script)).map(|(_, v)| v)) {
                out.get_or_insert_with(BTreeMap::new).extend(p.iter().map(|(k, v)| (k.clone(), v.clone())));
            }
        }
        out
    }

    /// (r518, partygate.rs "Story triggers") The main-quest stages a player's entry into the trigger box `volume` would set NOW: the
    /// (quest, stage) pairs its own OnTriggerEnter scripts (the reference's and its base's, read as `trigger_setters` reads them:
    /// `scan_switches`, nothing run) call SetStage on, kept when the quest is a main-quest one (editor id "MQ..", dialogueaudit.rs
    /// `is_main_quest`), is running and not completed, and the stage is not done. Sorted, no repeats. Empty: the box advances no story
    /// beat now (a quest not started yet, a stage already set, a side quest's box, an ordinary box).
    pub fn trigger_story_stages(&mut self, volume: u32) -> Vec<(u32, u16)> {
        let mut out = BTreeSet::new();
        // (12-14, Codex) SK_PARTY_GATE_PREREQ=0 restores the conservative prediction even for a known unmet prerequisite.
        let check = std::env::var("SK_PARTY_GATE_PREREQ").as_deref() != Ok("0");
        for (q, s) in self.trigger_stages(volume, check, true) {
            let live = self.model.quests.get(&q).is_some_and(|st| st.running && !st.completed);
            if live && !self.is_done(q, s) {
                out.insert((q, s));
            }
        }
        out.into_iter().collect()
    }

    /// (r884) The scripts placed on reference `r` and on its base (world.txt S lines).
    pub fn ref_scripts(&self, r: u32) -> Vec<String> {
        let base = self.model.world.refs.get(&r).map_or(0, |x| x.base);
        [r, base].iter().flat_map(|o| self.model.world.scripts.get(o).cloned().unwrap_or_default()).collect()
    }

    /// (r884) Whether `script` on the trigger box `volume` can never run its OnTriggerEnter body for a player (`player_filtered_out`).
    pub fn player_filtered_out(&mut self, volume: u32, script: &str) -> bool {
        let props = self.ref_script_props(volume, script);
        player_filtered_out(&mut self.vm, script, props.as_ref(), "ontriggerenter")
    }

    /// (r518) Every main-quest (quest, stage) the box's own OnTriggerEnter scripts set, whatever the quest's state (the static count).
    pub fn trigger_stages_static(&mut self, volume: u32) -> Vec<(u32, u16)> {
        self.trigger_stages(volume, false, false)
    }

    /// (r1044, gatesides.rs) `own` and every main-quest stage their stage fragments set in turn (Helgen's 000E151B: MQ101DragonAttack
    /// 190, whose fragment sets MQ101 180): where the box stands in each quest's order. Static, nothing run.
    pub fn trigger_stages_chain(&mut self, own: &[(u32, u16)]) -> Vec<(u32, u16)> {
        let mut out: BTreeSet<(u32, u16)> = own.iter().copied().collect();
        let mut todo = own.to_vec();
        while let Some((q, stage)) = todo.pop() {
            let Some(b) = self.model.bindings.get(&q) else { continue };
            let frags: Vec<(String, String)> = b.fragments.iter().filter(|f| f.stage == stage as i32).map(|f| (f.script.clone(), f.function.to_lowercase())).collect();
            for (script, function) in frags {
                let props = self.model.bindings.get(&q).and_then(|b| b.props.iter().find(|(k, _)| k.eq_ignore_ascii_case(&script)).map(|(_, v)| v.clone()));
                let (_, stages) = scan_switches(&mut self.vm, &self.model, &script, props.as_ref(), crate::papyrus::vm::Handle::form(q), &function);
                for (q2, s2) in stages {
                    let main = self.model.bindings.get(&q2).is_some_and(|b| crate::dialogueaudit::is_main_quest(&b.editor_id));
                    if main && out.len() < 16 && out.insert((q2, s2)) {
                        todo.push((q2, s2));
                    }
                }
            }
        }
        out.into_iter().collect()
    }

    /// (r1125, partygate.rs `nothing_shuts_on`) Whether a player's entry into the box `volume` can shut no way and change no place: every
    /// call its OnTriggerEnter scripts make, and those of the fragments of every stage they set in turn, is on a short list (stages,
    /// objectives, registrations, an actor's idle or package choice, reads). Read, nothing run. Err: the first call that is not (an
    /// Enable, a PlayAnimation, a MoveTo, a scene's Start, a function of another script ...) or cannot be read; what is not known is refused.
    /// LIMIT: what other scripts and scene conditions do about the stage later is not followed (the engine's own order for one player).
    pub fn trigger_shuts_nothing(&mut self, volume: u32) -> Result<(), String> {
        use crate::papyrus::pex::Op;
        use crate::papyrus::vm::Handle;
        const HARMLESS: [&str; 15] = [
            "getreference", "getref", "getactorreference", "getactorref", "getstage", "getstagedone", "isrunning", "setobjectivedisplayed",
            "setobjectivecompleted", "registerforanimationevent", "registerforsingleupdate", "unregisterforupdate", "playidle", "evaluatepackage", "gotostate",
        ];
        let base = self.model.world.refs.get(&volume).map(|r| r.base).ok_or("it is not placed")?;
        let mut jobs: Vec<(String, Option<BTreeMap<String, Value>>, Handle, String)> = Vec::new();
        for owner in [volume, base] {
            for s in self.model.world.scripts.get(&owner).cloned().unwrap_or_default() {
                jobs.push((s.clone(), self.ref_script_props(volume, &s), Handle::form(volume), "ontriggerenter".into()));
            }
        }
        let mut seen: BTreeSet<(u32, u16)> = BTreeSet::new();
        while let Some((script, props, me, function)) = jobs.pop() {
            let mut chain = Vec::new();
            let mut name = script.clone();
            while !name.is_empty() {
                // (the engine's own classes have no body here; a script the catalogue lacks cannot be read)
                let Some(sc) = self.vm.get_script(&name) else {
                    if chain.is_empty() { return Err(format!("{script} cannot be read")) } else { break }
                };
                name = sc.parent.clone();
                chain.push(sc);
            }
            let (_, set) = scan_switches(&mut self.vm, &self.model, &script, props.as_ref(), me, &function);
            let (mut todo, mut read, mut setters) = (vec![function], BTreeSet::new(), 0);
            while let Some(f) = todo.pop() {
                if !read.insert(f.clone()) {
                    continue;
                }
                for body in chain.iter().flat_map(|sc| sc.states.values().filter_map(|fns| fns.get(&f))) {
                    if body.is_native {
                        return Err(format!("{script} calls the engine's own {f}"));
                    }
                    for ins in &body.code {
                        let arg = |i: usize| ins.args.get(i).map(|x| x.s().to_ascii_lowercase()).unwrap_or_default();
                        match ins.op {
                            Op::CallMethod => match (arg(0), arg(1)) {
                                (m, _) if m == "setstage" || m == "setcurrentstageid" => setters += 1,
                                (m, _) if HARMLESS.contains(&m.as_str()) => {}
                                // (the box's own script puts itself away)
                                (m, o) if me.form == volume && o == "self" && (m == "disable" || m == "delete") => {}
                                // (it starts its own quest when that is not running: a box is gated for a running quest only)
                                (m, o) if me.form == volume && o == "::myquest_var" && m == "start" => {}
                                (m, o) if o == "self" && chain.iter().any(|sc| sc.states.values().any(|fns| fns.contains_key(&m))) => todo.push(m),
                                (m, o) => return Err(format!("{script}'s {f} calls {o}.{m}")),
                            },
                            Op::CallStatic if arg(0) == "game" && arg(1) == "getplayer" => {}
                            Op::CallStatic if arg(0) == "debug" => {}
                            Op::CallParent if arg(0) == f => {} // (the parent's own of the same name is read above, with the chain)
                            Op::CallStatic | Op::CallParent => return Err(format!("{script}'s {f} calls {}.{}", arg(0), arg(1))),
                            _ => {}
                        }
                    }
                }
            }
            if setters > set.len() {
                return Err(format!("a stage {script} sets cannot be read"));
            }
            for (q, s) in set {
                if !seen.insert((q, s)) {
                    continue;
                }
                let Some(b) = self.model.bindings.get(&q) else { return Err(format!("the quest {q:08X} it sets is not known")) };
                let frags: Vec<(String, String)> = b.fragments.iter().filter(|f| f.stage == s as i32).map(|f| (f.script.clone(), f.function.to_lowercase())).collect();
                for (fs, ff) in frags {
                    let p = b.props.iter().find(|(k, _)| k.eq_ignore_ascii_case(&fs)).map(|(_, v)| v.clone());
                    jobs.push((fs, p, Handle::form(q), ff));
                }
            }
        }
        if seen.is_empty() { Err("it sets no stage".into()) } else { Ok(()) }
    }

    /// `player`: a player's entry (r884: a script whose filter rejects every player is left out); false: whoever enters (the static count).
    fn trigger_stages(&mut self, volume: u32, check_prereq: bool, player: bool) -> Vec<(u32, u16)> {
        use crate::papyrus::vm::Handle;
        let Some(base) = self.model.world.refs.get(&volume).map(|r| r.base) else { return Vec::new() };
        let mut out = BTreeSet::new();
        let filter = player && actor_filter_on();
        for owner in [volume, base] {
            let scripts: Vec<String> = self.model.world.scripts.get(&owner).cloned().unwrap_or_default().into_iter().collect();
            for script in scripts {
                let props = self.ref_script_props(volume, &script);
                // (r884, SK_TRIG_ACTOR_FILTER) a script whose OnTriggerEnter only runs for one other actor (Hadvar's 0010326D and
                // 0010D966, the cart horses', Alduin's) sets nothing on a player's entry: its stages are not the party's to hold for
                if filter && player_filtered_out(&mut self.vm, &script, props.as_ref(), "ontriggerenter") {
                    continue;
                }
                let (_, stages) = scan_switches(&mut self.vm, &self.model, &script, props.as_ref(), Handle::form(volume), "ontriggerenter");
                // defaultSetStageTrigSCRIPT.OnTriggerEnter checks -1 or myQuest.GetStageDone(prereqStageOPT)
                // before SetStage. A higher current stage does not satisfy it. Filter this script only, before
                // combining the box's setters. Unknown conditions stay conservative (`trigger_walls` reads the same: r953).
                let prereq = if check_prereq { self.box_prereq(volume, &script, props.as_ref()) } else { None };
                for (q, s) in stages {
                    if prereq.is_some_and(|required| !self.is_done(q, required)) {
                        continue;
                    }
                    if self.model.bindings.get(&q).is_some_and(|b| crate::dialogueaudit::is_main_quest(&b.editor_id)) {
                        out.insert((q, s));
                    }
                }
            }
        }
        out.into_iter().collect()
    }

    /// defaultSetStageTrigSCRIPT's prereqStageOPT on the box `volume` (the running script's, else the data's): the stage of its own quest
    /// that must be done before its OnTriggerEnter does anything. None: another script, or no prerequisite (-1).
    fn box_prereq(&self, volume: u32, script: &str, props: Option<&BTreeMap<String, Value>>) -> Option<u16> {
        if !script.eq_ignore_ascii_case("defaultsetstagetrigscript") {
            return None;
        }
        self.vm.script_int(volume, "defaultsetstagetrigscript", "::prereqstageopt_var")
            .or_else(|| props?.iter().find(|(k, v)| k.eq_ignore_ascii_case("prereqStageOPT") && v.t == T::Int).map(|(_, v)| v.i))
            .and_then(|n| u16::try_from(n).ok())
    }

    /// (r747, storytrig.rs `Hold`) Whether the trigger volume `volume` (one the server runs, storytrig.rs `Triggers`) is the server's alone,
    /// read from its scripts as `trigger_setters` reads them (nothing run): the reference's, its base's and the scripts of the quest aliases
    /// forced to it (r591: they hear its events too). The first reason that holds, in `Hold`'s order: a script the VM cannot load; a trap's
    /// (extends TrapTriggerBase, TrapHitBase or TrapBase); an OnTrigger event of its own (ObjectReference's empty declaration aside); an
    /// Activate in its OnTriggerEnter / OnTriggerLeave (or a function of its own they call); else `Server` when those set a stage or switch
    /// an enable state (`scan_switches`), `NoState` when they do neither.
    pub fn trigger_hold(&mut self, volume: u32) -> crate::storytrig::Hold {
        self.trigger_hold_in(volume, &mut HoldCache::default())
    }

    /// (r747) `trigger_hold` with the reads that do not depend on the reference kept in `cache` across a whole classification (main.rs at
    /// the server's start: 5011 volumes in about a second without it, most of it the same scripts read again).
    pub fn trigger_hold_in(&mut self, volume: u32, cache: &mut HoldCache) -> crate::storytrig::Hold {
        use crate::papyrus::vm::Handle;
        use crate::storytrig::Hold;
        let Some(base) = self.model.world.refs.get(&volume).map(|r| r.base) else { return Hold::Unloaded };
        // (r955, racks.rs) a rack's trigger switches its linked activator (GetLinkedRef, which `scan_switches` does not follow): the server's
        if self.is_rack(volume) {
            return if self.vm.get_script(crate::racks::TRIGGER_SCRIPT).is_some() { Hold::Server } else { Hold::Unloaded };
        }
        // (script, the handle its `self` is, its properties)
        let mut jobs: Vec<(String, Handle, Option<BTreeMap<String, Value>>)> = Vec::new();
        for owner in [volume, base] {
            for s in self.model.world.scripts.get(&owner).cloned().unwrap_or_default() {
                if !jobs.iter().any(|j| j.0.eq_ignore_ascii_case(&s)) {
                    let props = self.ref_script_props(volume, &s);
                    jobs.push((s, Handle::form(volume), props));
                }
            }
        }
        let forced = cache.forced.get_or_insert_with(|| {
            let mut m: BTreeMap<u32, Vec<(u32, i32)>> = BTreeMap::new();
            for (&quest, b) in &self.model.bindings {
                for (&alias, &r) in &b.forced_refs {
                    m.entry(r).or_default().push((quest, alias));
                }
            }
            m
        });
        for &(quest, alias) in forced.get(&volume).into_iter().flatten() {
            let Some(b) = self.model.bindings.get(&quest) else { continue };
            for s in b.alias_scripts.get(&alias).cloned().unwrap_or_default() {
                let props = b.alias_props.get(&alias).and_then(|m| m.get(&s.to_ascii_lowercase())).cloned();
                jobs.push((s, Handle { form: quest, alias }, props));
            }
        }
        let mut held = Vec::new();
        let mut state = false;
        for (script, me, props) in &jobs {
            let key = script.to_ascii_lowercase();
            let facts = match cache.scripts.get(&key) {
                Some(f) => *f,
                None => {
                    let f = hold_facts(&mut self.vm, script);
                    cache.scripts.insert(key, f);
                    f
                }
            };
            if !facts.loaded {
                held.push(Hold::Unloaded);
                continue;
            }
            for (yes, why) in [(facts.trap, Hold::Trap), (facts.on_trigger, Hold::OnTrigger), (facts.activates, Hold::Activates)] {
                if yes {
                    held.push(why);
                }
            }
            if facts.may_switch && held.is_empty() && !state {
                for f in HOLD_ENTRY {
                    let (switched, stages) = scan_switches(&mut self.vm, &self.model, script, props.as_ref(), *me, f);
                    state |= !switched.is_empty() || !stages.is_empty();
                }
            }
        }
        // (r888, SK_HOLD_SERVER_ACTIVATED) a box kept only for its Activate is the server's alone when the server carries that activation
        // whole (`server_carries_activation`: Bleak Falls' ambush boxes, defaultActivateSelf over sleeping draugr)
        if !held.is_empty() && held.iter().all(|h| *h == Hold::Activates) && hold_server_activated_on() && self.server_carries_activation(volume) {
            return Hold::Server;
        }
        if held.is_empty() && !state && hold_shared_boxes_on() && self.server_carries_box(volume, jobs.iter().map(|j| j.0.as_str())) {
            cache.carried.insert(volume);
            return Hold::Server;
        }
        held.into_iter().min().unwrap_or(if state { Hold::Server } else { Hold::NoState })
    }

    /// (r981, `SK_HOLD_SHARED_BOXES`) A box that sets no stage and switches nothing `scan_switches` reads may still change what every game
    /// shows (Helgen's explosions, its dragon's fight, an encounter's story event): the server's alone when one of its scripts makes such a
    /// call (ownevents.rs `shared_call`) and all of them make only calls the server carries.
    fn server_carries_box<'a>(&mut self, volume: u32, scripts: impl Iterator<Item = &'a str>) -> bool {
        let reads = self.box_reads(volume, scripts);
        reads.iter().all(|r| r.2.is_none()) && reads.iter().any(|r| r.1)
    }

    /// (r981) Each of `scripts` that hears a crossing of the box: whether it makes a shared call, and why the server cannot carry it (None: it can).
    pub fn box_reads<'a>(&mut self, volume: u32, scripts: impl Iterator<Item = &'a str>) -> Vec<(String, bool, Option<crate::ownevents::Keep>)> {
        let mut out = Vec::new();
        for script in scripts {
            let props = self.ref_script_props(volume, script);
            let types = &self.model.world.types;
            let place_ok = |var: &str| -> bool {
                let prop = var.trim_start_matches("::").trim_end_matches("_var");
                let form = props.as_ref().and_then(|p| p.iter().find(|(k, _)| k.eq_ignore_ascii_case(prop))).map(|(_, v)| v.h.form);
                form.is_some_and(|f| f == 0 || matches!(types.get(&f).map(String::as_str), Some("EXPL" | "HAZD")))
            };
            if let Some((shared, keep)) = crate::ownevents::box_read(&self.model, &mut self.vm, script, &place_ok) {
                out.push((script.to_string(), shared, keep));
            }
        }
        out
    }


    /// (r974, ownuse.rs) Whose the OnActivate of the placed reference `r` is; `boxed`: a trigger volume this server tests.
    pub fn use_hold(&mut self, r: u32, boxed: &dyn Fn(u32) -> bool, cache: &mut crate::ownuse::Cache) -> crate::ownuse::UseHold {
        crate::ownuse::hold(&self.model, &mut self.vm, r, boxed, cache)
    }

    /// (r975, ownevents.rs) Whose the family's events of the placed reference `r` are.
    pub fn event_hold(&mut self, r: u32, fam: crate::ownevents::Family, cache: &mut crate::ownevents::Cache) -> crate::ownevents::Keep {
        crate::ownevents::hold(&self.model, &mut self.vm, r, fam, cache)
    }

    /// (r978, `Keep::Own`) How many references' event works on each copy itself: every game runs it for its own copy, the server for the server's.
    /// No shared state is in it, so it is no double run and `own_events` does not count it among what is left to the games.
    pub fn own_copies(&mut self, fam: crate::ownevents::Family) -> usize {
        let mut cache = crate::ownevents::Cache::default();
        self.scripted_refs().into_iter().filter(|&r| matches!(self.event_hold(r, fam, &mut cache), crate::ownevents::Keep::Own(_))).count()
    }

    /// (r975, ownevents.rs) The family's references the server runs alone, ascending, and how many of the rest each reason keeps.
    pub fn own_events(&mut self, fam: crate::ownevents::Family) -> (Vec<u32>, BTreeMap<&'static str, usize>) {
        let (mut cache, mut alone, mut kept) = (crate::ownevents::Cache::default(), Vec::new(), BTreeMap::new());
        for r in self.scripted_refs() {
            match self.event_hold(r, fam, &mut cache) {
                crate::ownevents::Keep::Server => alone.push(r),
                crate::ownevents::Keep::NotHeard | crate::ownevents::Keep::Own(_) => {}
                k => *kept.entry(k.name()).or_insert(0) += 1,
            }
        }
        (alone, kept)
    }

    /// (r1082, ownevents.rs `graph_hold`) The placed references whose own graph events set a stage and are the server's alone, ascending; and
    /// the ones left to each game, with why.
    pub fn own_graph_events(&mut self) -> (Vec<u32>, Vec<(u32, crate::ownevents::Keep)>) {
        let (mut alone, mut kept) = (Vec::new(), Vec::new());
        for r in self.scripted_refs() {
            match crate::ownevents::graph_hold(&self.model, &mut self.vm, r) {
                Some(crate::ownevents::Keep::Server) => alone.push(r),
                Some(k) => kept.push((r, k)),
                None => {}
            }
        }
        (alone, kept)
    }

    /// (r975, ownevents.rs) The references whose every told family is the server's alone, for the explosions their scripts place.
    pub fn place_told(&mut self, refs: impl IntoIterator<Item = u32>) {
        self.model.place_told.extend(refs);
    }

    /// (r975, ownevents.rs `Family::Read`) A player read the placed book `form` (its press ran, playeruse.rs): `OnRead()` on its scripts and
    /// its aliases'. Nothing unless `form`'s base is a BOOK. SK_BOOK_READ_EVENT=0: as before, only a held book's read.
    pub fn placed_book_read(&mut self, form: u32, now: f64) -> Option<Outcome> {
        let base = self.model.world.refs.get(&form)?.base;
        if !book_read_event_on() || !self.model.world.types.get(&base).is_some_and(|t| t.eq_ignore_ascii_case("BOOK")) {
            return None;
        }
        self.vm.clock().set(now);
        let unbound = self.vm.stats.unbound;
        crate::papyrus::host::read(&mut self.model, &mut self.vm, form);
        Some(self.collect(unbound, None))
    }

    /// (r974, ownuse.rs) The placed references with a script on them or their base, ascending.
    pub fn scripted_refs(&self) -> Vec<u32> {
        let mut v: Vec<u32> = self.model.world.cell_scripted.values().flatten().copied().collect();
        v.sort_unstable();
        v.dedup();
        v
    }

    /// (r888) Whether the server carries the whole of `volume`'s own Activate(self): it is an activator with activate children
    /// (`Model::server_activates`: a script's Activate on it is the engine's ActivateRef on the server, host.rs `activate_ref`, and no
    /// game's command), and each child is one whose activation the server runs and every game is shown: an actor whose scripts the
    /// server loads (its OnActivate on the VM: masterAmbushScript's wake, Variable01 and Aggression read by the region and the fight,
    /// interiors.rs, serverfoes.rs), or a scripted activator that is not a trap's (its OnActivate on the VM, its flips the server's
    /// facts). A door, a trap, a container or an unscripted child keeps the box each game's (their engine activation is not carried).
    pub fn server_carries_activation(&mut self, volume: u32) -> bool {
        if !self.model.server_activates(volume) {
            return false;
        }
        let kids: Vec<u32> = self.model.world.activate_parents.iter().filter(|(_, ps)| ps.contains(&volume)).map(|(&k, _)| k).collect();
        if kids.is_empty() {
            return false;
        }
        for kid in kids {
            let w = &self.model.world;
            let Some(base) = w.refs.get(&kid).map(|r| r.base) else { return false };
            let kind = w.types.get(&base).cloned().unwrap_or_default();
            let names: Vec<String> = [kid, base].iter().flat_map(|f| w.scripts.get(f).cloned().unwrap_or_default()).collect();
            if names.is_empty() || !names.iter().all(|n| self.vm.get_script(n).is_some()) {
                return false;
            }
            let trap = names.iter().any(|n| ["traptriggerbase", "traphitbase", "trapbase"].iter().any(|t| self.vm.extends(n, t)));
            let ok = match kind.as_str() {
                "NPC_" => names.iter().any(|n| script_defines(&mut self.vm, n, "onactivate")),
                "ACTI" => !trap,
                _ => false,
            };
            if !ok {
                return false;
            }
        }
        true
    }

    /// (r518, partygate.rs) What the party gate keys a box's hold on: the walls its firing would switch on (`trigger_walls`, as since
    /// round 413) when there are any; else, with `stages` (`SK_PARTY_GATE_STAGES`, default on), the main-quest stages it would set now
    /// (`trigger_story_stages`), each as `partygate::stage_key`. Empty: the box is not gated.
    pub fn party_gate_key(&mut self, volume: u32, stages: bool) -> Vec<u32> {
        let walls = self.trigger_walls(volume);
        if !walls.is_empty() || !stages {
            return walls;
        }
        let mut keys: Vec<u32> = self.trigger_story_stages(volume).into_iter().map(|(q, s)| crate::partygate::stage_key(q, s)).collect();
        keys.sort_unstable();
        keys.dedup();
        keys
    }

    pub fn trigger_walls(&mut self, volume: u32) -> Vec<u32> {
        use crate::papyrus::vm::Handle;
        const COLLISION_MARKER: u32 = 0x21;
        let Some(base) = self.model.world.refs.get(&volume).map(|r| r.base) else { return Vec::new() };
        let walls_entry = gate_walls_entry_on();
        let mut jobs: Vec<(String, u32, bool, String)> = Vec::new(); // (script, the properties' owner, a quest's, function)
        for owner in [volume, base] {
            for s in self.model.world.scripts.get(&owner).into_iter().flatten() {
                jobs.push((s.clone(), owner, false, "ontriggerenter".into()));
            }
        }
        fn of<'a>(m: &'a BTreeMap<String, BTreeMap<String, Value>>, script: &str) -> Option<&'a BTreeMap<String, Value>> {
            m.iter().find(|(k, _)| k.eq_ignore_ascii_case(script)).map(|(_, v)| v)
        }
        let (mut switched, mut seen, mut ran) = (Vec::new(), BTreeSet::new(), 0);
        while let Some((script, owner, quest, function)) = jobs.pop() {
            ran += 1;
            if ran > 32 {
                break;
            }
            let props = if quest {
                self.model.bindings.get(&owner).and_then(|b| of(&b.props, &script)).cloned()
            } else {
                // (a base's script with the reference's own property values over the base's: `ref_script_props`)
                self.ref_script_props(volume, &script)
            };
            let me = Handle::form(if quest { owner } else { volume });
            // (r953, SK_GATE_WALLS_ENTRY) a box's script a player's entry runs nothing of predicts no wall: its actor filter rejects every
            // player (r884), or its prerequisite is not done (below), as `trigger_stages` reads both
            let own = !quest && walls_entry;
            if own && actor_filter_on() && player_filtered_out(&mut self.vm, &script, props.as_ref(), "ontriggerenter") {
                continue;
            }
            let (sw, mut stages) = scan_switches(&mut self.vm, &self.model, &script, props.as_ref(), me, &function);
            if let Some(required) = if own { self.box_prereq(volume, &script, props.as_ref()) } else { None } {
                stages.retain(|&(q, _)| self.is_done(q, required));
                if stages.is_empty() {
                    continue; // (the script's Disable of itself is behind the same condition)
                }
            }
            switched.extend(sw);
            for (q, stage) in stages {
                if self.is_done(q, stage) || !seen.insert((q, stage)) {
                    continue;
                }
                let Some(b) = self.model.bindings.get(&q) else { continue };
                jobs.extend(b.fragments.iter().filter(|f| f.stage == stage as i32).map(|f| (f.script.clone(), q, true, f.function.to_lowercase())));
            }
        }
        let kids = &self.model.world.enable_children;
        let mut walls = BTreeSet::new();
        for (target, on) in switched {
            let mut walked = BTreeSet::from([target]);
            let mut todo = vec![(target, on)];
            while let Some((r, on)) = todo.pop() {
                if on && self.model.base_of(r) == COLLISION_MARKER && !self.ref_enabled(r) {
                    walls.insert(r);
                }
                for &(kid, inv) in kids.get(&r).into_iter().flatten() {
                    if walked.insert(kid) {
                        todo.push((kid, on ^ inv));
                    }
                }
            }
        }
        walls.into_iter().collect()
    }

    /// The stage fragments of every decision's options: the games hold them back until the party has chosen.
    pub fn decision_fragments(&self) -> Vec<(u32, u16, String)> {
        let mut out = Vec::new();
        for d in DECISIONS {
            let Some(b) = self.model.bindings.get(&d.quest) else { continue };
            for &(stage, _) in d.options {
                out.extend(b.fragments.iter().filter(|f| f.stage == stage as i32).map(|f| (d.quest, stage, f.function.clone())));
            }
        }
        out
    }

    /// The navmeshes, if the game data was loaded (grudges.rs picks an ambush point on them).
    pub fn navmesh(&self) -> Option<&Navmeshes> {
        self.navmesh.as_deref().map(|n| &**n)
    }

    /// (r995) The navmesh with its walkers' long ways (groundways.rs).
    pub fn ground_ways(&self) -> Option<&crate::groundways::StoryNav> {
        self.navmesh.as_deref()
    }

    /// The floor triggers near `at` in `space` (a worldspace or an interior cell): pressure plates, tripwires, bear traps and trap
    /// trigger volumes, each as (where, radius): a reference whose own scripts or its base's are a trigger's (tools/linux/hazards.py
    /// TRIGGER_HALF, the same script names), its radius the trigger's half extent (XPRM where the reference has one, else the nominal)
    /// plus a body (30) and a margin (30), as hazards.py's zones (mq-run round 110: a respawn spot never sits in one).
    pub fn trap_zones(&self, space: u32, at: [f32; 3], radius: f32) -> Vec<([f32; 3], f32)> {
        // (r617, SK_TRAP_PLATES, default on; 0: as before) Karthspire's plate floor: dunKarthspirePlatePuzzleSCRIPT (extends TrapTriggerBase, 93
        // across on a 96 grid) casts fire at whoever steps on; a tile whose ref or base says bSafe 1 (the Dragonborn tiles) is no trigger. Leg 09
        // (build 413): a revived member was stood up on fire tile 00050FE7 (tests/party_gate_spots.rs).
        const TRIGGER_HALF: [(&str, f32); 7] = [("pressureplate", 64.0), ("pressurereleaseplate", 64.0), ("tripwire", 70.0), ("trapbear", 50.0),
            ("traptriggerbase", 100.0), ("traptriggertimeinterval", 100.0), ("dunkarthspireplatepuzzlescript", 46.5)];
        let plates = std::env::var("SK_TRAP_PLATES").map_or(true, |v| v != "0");
        let w = &self.model.world;
        let space_of = |cell: u32| w.cells.get(&cell).map_or(cell, |c| if c.interior || c.world == 0 { cell } else { c.world });
        let mut out = Vec::new();
        for (&form, r) in w.refs.iter() {
            if ((r.pos[0] - at[0]).powi(2) + (r.pos[1] - at[1]).powi(2)).sqrt() > radius + 200.0 || (r.pos[2] - at[2]).abs() > 1000.0 {
                continue;
            }
            if space_of(r.cell) != space {
                continue;
            }
            let half = [form, r.base].iter().filter_map(|f| w.scripts.get(f)).flatten().filter_map(|sc| {
                let sc = sc.to_ascii_lowercase();
                TRIGGER_HALF.iter().filter(|(n, _)| plates || *n != "dunkarthspireplatepuzzlescript").find(|(n, _)| *n == sc).map(|(_, h)| *h)
            }).fold(None, |a: Option<f32>, h| Some(a.map_or(h, |a| a.max(h))));
            let safe = plates && [form, r.base].iter().any(|f| w.props.get(f).and_then(|p| p.values().find_map(|q| q.get("bsafe"))).is_some_and(|v| v.truthy()));
            if let Some(h) = half.filter(|_| !safe) {
                let h = w.primitives.get(&form).map_or(h, |(e, _)| e[0].max(e[1]));
                out.push((r.pos, h + 60.0));
            }
        }
        out
    }

    /// The load door nearest `at` in `space` (the door's reference; a load door is persistent, so every game can MoveTo it wherever it is).
    pub fn door_anchor(&self, space: u32, at: [f32; 3]) -> Option<u32> {
        self.model.door_refs.iter().filter(|d| d.1 == space).min_by(|a, b| {
            let d = |p: [f32; 3]| (p[0] - at[0]).powi(2) + (p[1] - at[1]).powi(2) + (p[2] - at[2]).powi(2);
            d(a.2).total_cmp(&d(b.2))
        }).map(|d| d.0)
    }

    pub fn navmeshes(&self) -> usize {
        self.navmesh.as_ref().map_or(0, |n| n.meshes.len())
    }

    /// The commands one player's game gets for a call routed to everyone, with where a script moves "the
    /// player" to one marker resolved per party slot on the navmesh: on the walkable surface, clear of walls
    /// and reachable from the marker on foot (`personalize` otherwise).
    pub fn personalize(&self, c: &Call, slot: usize, party: usize) -> Vec<Call> {
        let mut out = personalize(c, slot);
        let native = c.native.to_ascii_lowercase();
        if slot <= 1 || !is_player_move(&native) || (c.target != PLAYER_REF && c.target != 0) {
            return out;
        }
        let marker = c.args.iter().find_map(|a| if let CmdArg::Form(f, _) = a { Some(*f) } else { None });
        let (Some(nm), Some(r)) = (self.navmesh.as_ref(), marker.and_then(|m| self.model.world.refs.get(&m))) else { return out };
        let cell = self.model.world.cells.get(&r.cell);
        let world = cell.map_or(0, |c| if c.interior { 0 } else { c.world });
        // (round 131: a MoveTo with offsets, a crossing's onto the far door: the spots are around the marker plus the offset)
        let mut base = r.pos;
        if native == "objectreference.moveto" {
            for k in 0..3 {
                if let Some(CmdArg::Float(o)) = c.args.get(1 + k) {
                    base[k] += *o;
                }
            }
        }
        if let Some(spots) = nm.spread(world, r.cell, base, party.max(slot), 80.0, 45.0, 20.0, 1.6) {
            let p = spots[slot - 1];
            if let Some(last) = out.last_mut().filter(|l| l.native == "ShieldKin.Nudge") {
                last.args = vec![CmdArg::Float(p[0] - base[0]), CmdArg::Float(p[1] - base[1]), CmdArg::Float(p[2] - base[2])];
            }
        }
        out
    }

    /// (r657, playermove.rs) Where a call routed to everyone moves "the player": its marker, the marker's space and place (with a
    /// MoveTo's offsets). None: not a move of the player, or a marker the server cannot place (a runtime reference).
    pub fn player_move_dest(&self, c: &Call) -> Option<(u32, u32, [f32; 3])> {
        let native = c.native.to_ascii_lowercase();
        if !is_player_move(&native) || (c.target != PLAYER_REF && c.target != 0) {
            return None;
        }
        let marker = c.args.iter().find_map(|a| if let CmdArg::Form(f, _) = a { Some(*f) } else { None })?;
        let (space, mut at) = self.ref_place(marker)?;
        if native == "objectreference.moveto" {
            for k in 0..3 {
                if let Some(CmdArg::Float(o)) = c.args.get(1 + k) {
                    at[k] += *o;
                }
            }
        }
        Some((marker, space, at))
    }

    /// Whether a form is a placed reference (what the games can report the state of).
    pub fn is_ref(&self, form: u32) -> bool {
        self.model.world.refs.contains_key(&form)
    }

    /// The world clock the scripts read (GetCurrentGameTime, WaitGameTime, game-time timers, the hour conditions): the shared one.
    pub fn set_game_clock(&mut self, c: crate::papyrus::vm::GameClock) {
        self.vm.set_game_clock(c);
    }

    /// The world clock the scripts read (its reading, anchor and timescale).
    pub fn game_clock(&self) -> crate::papyrus::vm::GameClock {
        self.vm.game_clock().get()
    }

    /// Game days passed on the clock the scripts see, at story time `now`.
    pub fn game_days(&self, now: f64) -> f64 {
        self.vm.game_clock().get().days_at(now)
    }

    pub fn quests(&self) -> usize {
        self.model.bindings.len()
    }

    /// (bench restore-replays) The story has this quest (a binding: fragments or aliases); one it lacks has nothing to run or restore.
    pub fn has_quest(&self, quest: u32) -> bool {
        self.model.bindings.contains_key(&quest)
    }

    pub fn name(&self, quest: u32) -> String {
        self.model.bindings.get(&quest).filter(|b| b.editor_id != "-").map_or(format!("{quest:08X}"), |b| b.editor_id.clone())
    }

    /// (r1037, 12-25, `SK_CREATED_KEEPS_NUMBER`) Before `restore`: a character the server made keeps its number across a restart. `record` is
    /// the campaign's runtime.txt, whose `bmade` lines say whose each number is (read whether or not the record is taken later: the ledger
    /// was written under the same numbers); `others` the campaign's other files that name such numbers (state.txt). Nothing new gets a
    /// number any of them names. `end_keep` ends it. The lines to log; none with the switch off or with nothing to keep.
    pub fn keep_numbers(&mut self, record: Option<&str>, others: &[&str]) -> Vec<String> {
        if !created_keeps_number_on() {
            return Vec::new();
        }
        let record = record.filter(|r| r.starts_with(RUNTIME_HEADER));
        let made: BTreeMap<u32, (u32, i32)> = record
            .iter()
            .flat_map(|r| r.lines())
            .filter_map(|l| match l.split(' ').collect::<Vec<_>>()[..] {
                ["bmade", r, q, a, _] => Some((u32::from_str_radix(r, 16).ok().filter(|&r| is_story_made(r))?, (u32::from_str_radix(q, 16).ok()?, a.parse().ok()?))),
                _ => None,
            })
            .collect();
        let above = record.iter().chain(others).flat_map(|t| numbers_named(t)).max().unwrap_or(0);
        let list: Vec<(u32, u32, i32)> = made.iter().map(|(&r, &(q, a))| (r, q, a)).collect();
        self.model.keep_numbers(&list, above);
        let mut out = Vec::new();
        if !made.is_empty() {
            out.push(format!("story: created characters: {} keep the number the record has for them; anything new is numbered above {above:08X} (SK_CREATED_KEEPS_NUMBER)", made.len()));
        } else if above != 0 || record.is_some_and(|r| r.lines().any(|l| l.starts_with("bodies "))) {
            out.push(format!("story: created characters: the campaign's record names none (written before r1017, or it had none): made anew, numbered above {above:08X} (SK_CREATED_KEEPS_NUMBER)"));
        }
        self.kept = Some(made);
        out
    }

    /// (r1037) The restore is over (`Model::end_kept_numbers`).
    pub fn end_keep(&mut self) {
        self.model.end_kept_numbers();
    }

    /// (r1037) Whether this server restored with `keep_numbers`: a run-time number in the ledger is then the character's who has it now, or
    /// nobody's. Off: a number of the last run says nothing (r1017).
    pub fn numbers_kept(&self) -> bool {
        self.kept.is_some()
    }

    /// (r1037) Why nobody has the run-time number `r` after a restore, for the log.
    pub fn why_nobodys(&self, r: u32) -> String {
        let Some(&(q, a)) = self.kept.as_ref().and_then(|k| k.get(&r)) else { return "no character of the record".into() };
        let who = format!("{q:08X}.{a}");
        if !self.model.quests.get(&q).is_some_and(|x| x.running) {
            return format!("{who}, whose quest does not run");
        }
        match self.model.quests.get(&q).and_then(|x| x.fills.get(&a)).copied().unwrap_or(0) {
            0 => format!("{who}, which holds nobody"),
            now => format!("{who}, which holds {now:08X}"),
        }
    }

    /// Resuming a campaign: replays the ledger's history (every stage set, in order) without running
    /// anything (it ran in an earlier session), so each quest is at its stage and every stage it went
    /// through is done and never runs again.
    pub fn restore(&mut self, history: &[(u32, u16)]) {
        self.restore_seeded(history, None);
    }

    /// (r801, 12-17) `restore` at a seeded load with the start saves' quests (savefile.rs `quests_from_dir`) given: before
    /// `restore_scenes` chooses the scenes that play again, the saves' facts about the quests the ledger has are applied -- the stages
    /// they have done below the restored current stage (`seed_ledger_gaps`) and the quests they have stopped (`seed_ledger_stops`) --,
    /// so the choice reads what every game has, not the ledger alone (main.rs applied both after the restore, when the scenes were
    /// already playing). Checkpoint 612d8ad3 (leg 06's section-06-mq106-200-300): the restore played again MQ101 250's 0004E1E2 (MQ101
    /// at 1000, not running in all three saves) and the Begin on Quest Start scenes of WIChangeLocation01 and WIGreeting, which the
    /// saves have stopped; each held its actors on the server for quests no game runs. Nothing runs (the games ran theirs). `saves`
    /// None: `restore`, exactly. Returns the (quest, stage) pairs filled and the quests stopped here.
    pub fn restore_seeded(&mut self, history: &[(u32, u16)], saves: Option<&BTreeMap<u32, crate::savefile::SavedQuest>>) -> (Vec<(u32, u16)>, Vec<u32>) {
        self.restored_ledger = history.to_vec(); // (bench restore-replays) what `restore_record_scenes` counts a record's `ledger` line against
        self.restored_scene_at.clear();
        let run = self.model.run_fragments;
        self.model.run_fragments = false;
        for &(quest, stage) in history {
            if self.model.bindings.contains_key(&quest) {
                self.model.set_stage(&mut self.vm, quest, stage as i32); // (the engine's rule: the current stage never goes down)
            }
        }
        // (r895, 12-20, SK_SEED_FRAGMENT_NOT_PAST) where the LEDGER left each quest, before the seed rule below: a stage that rule
        // reaches is done, but the campaign never reached the quest's lower stages by it. MQ104 150's Fragment_43 sets MQ105 10 first;
        // MQ105 5 (the Greybeards' call, a leg 04 row: Fragment_9) comes later in the game, a lower stage the engine still runs (the
        // current stage never goes down, the stage runs: docs/re/AI.md 21). Counted past (restored_at 10), leg 05's MQ105 5 was never
        // set (`is_past`), its trigger 000649C5 (defaultSetStageTrigSCRIPT, prereqStageOPT 5) never set 12 and 15 came by report.
        let ledger_at: Vec<(u32, i32)> = history.iter().filter_map(|&(q, _)| self.stage_of(q).map(|c| (q, c as i32))).collect();
        // (r885, 12-20, SK_SEED_FRAGMENT_SETSTAGES) the other quests' stages the done stages' fragments set (`done_stage_set_stages`),
        // done as the restore does them (nothing run), and read below with the history (fragment state, enables)
        let mut extended: Vec<(u32, u16)> = history.to_vec();
        if seed_fragment_setstages_on() {
            // (r889) ONE hop: a done stage's fragment's direct SetStage, never followed further. A reached stage's own fragment is not
            // applied: nothing re-runs the later stages that undo its effects (MQ101DragonAttack 5 disabled Hadvar for leg 00's restore)
            let frontier: Vec<(u32, u16)> = history.to_vec();
            let more = self.done_stage_set_stages(&frontier);
            if !more.is_empty() {
                for &(q, s) in &more {
                    self.model.set_stage(&mut self.vm, q, s as i32);
                }
                println!("story: restore: {} stages a done stage's fragment set on another quest, done (SK_SEED_FRAGMENT_SETSTAGES, r885): [{}]", more.len(), more.iter().map(|&(q, s)| format!("{} {s}", self.name(q))).collect::<Vec<_>>().join(", "));
                extended.extend(more.iter().copied());
            }
        }
        let history: &[(u32, u16)] = &extended;
        self.model.run_fragments = run;
        if seed_fragment_not_past_on() {
            for &(quest, cur) in &ledger_at {
                self.restored_at.insert(quest, cur as u16); // (r895) the ledger's stage, not the seed rule's
            }
        } else {
            for &(quest, _) in history {
                if let Some(cur) = self.stage_of(quest) {
                    self.restored_at.insert(quest, cur);
                }
            }
        }
        // (mq-run round 198) the runtime state the done stages' fragments made: created/forced aliases and script variables
        // (sk-papyrus `Model::restore_fragment_state`); SK_RESTORE_FRAGMENT_STATE=0 off
        let mut reread_scenes = Vec::new();
        if restore_fragment_state_on() {
            let done: Vec<(u32, i32)> = history.iter().filter(|(q, _)| self.model.bindings.contains_key(q)).map(|&(q, s)| (q, s as i32)).collect();
            let r = self.model.restore_fragment_state(&mut self.vm, &done);
            for line in &r.lines {
                println!("story: {line}");
            }
            // (mq-run round 298) what the kept script variables stand for: the scenes the re-read's calls started (to `restore_scenes`,
            // under its rules) and the update registrations it made (kept; a campaign's own timers.txt or the start save's replace
            // them: `restore_timers`, `drop_reread_timers`, `arm_seed_timers`). SK_RESTORE_FRAGMENT_RUNTIME=0: off, discarded as before.
            self.restored_foes = self.standing_foes(&r.combats);
            // (r1021) the same rule for a fight between two actors, one of them created: both alive, the quest still at that stage
            self.restored_pairs = r.pairs.iter().filter(|p| self.stage_of(p.2).map(i32::from) == Some(p.3) && [p.0, p.1].iter().any(|&x| self.model.created_actor(x).is_some()) && ![p.0, p.1].iter().any(|&x| self.is_dead(x))).map(|p| (p.0, p.1)).collect();
            // (r625) the restraints the done stages' fragments made that still stand (MQ301 200's Odahviing in the yoke until MQ303 40)
            self.restored_restraints = fold_restraints(&r.restraints);
            if !self.restored_restraints.is_empty() {
                println!("story: restore: restrained by a done stage's fragment, still: {}", self.restored_restraints.iter().map(|a| format!("{a:08X}")).collect::<Vec<_>>().join(" "));
            }
            if self.model.fragment_runtime_on {
                reread_scenes = r.scenes;
                for t in r.timers {
                    println!("story: restore: {:08X} alias {} {} registered by a re-read fragment ({}): kept, {} {:.3}", t.h.form, t.h.alias, t.event, t.script, if t.interval > 0.0 { "every" } else { "once in" }, if t.interval > 0.0 { t.interval } else { t.due - self.vm.now() });
                    self.model.timers.retain(|x| !(x.h == t.h && x.event == t.event));
                    self.model.timers.push(t);
                }
            }
        }
        self.restore_enables(history);
        // (r801) the saves' done stages and stops first (`restore_seeded`): `restore_scenes` reads the quests' running flags and done sets
        let (gaps, stops) = match saves {
            Some(q) => (self.seed_ledger_gaps(q, history), self.seed_ledger_stops(q, history)),
            None => (Vec::new(), Vec::new()),
        };
        if saves.is_some() {
            let g: Vec<String> = gaps.iter().map(|&(q, s)| format!("{q:08X} {s}")).collect();
            let s: Vec<String> = stops.iter().map(|q| format!("{q:08X}")).collect();
            println!("story: restore: the saves first (SK_RESTORE_SAVES_FIRST, r801): {} stages they have done below the current stage [{}], {} quests they have stopped [{}], before the scenes are chosen", g.len(), g.join(", "), s.len(), s.join(", "));
        }
        let (_, owed) = self.restore_scenes(&reread_scenes);
        // (r1025, SK_CREATED_AT_START) a marker the quest's first restored stage could not fill may fill now, as the restored quests stand
        self.model.create_missing_actors();
        self.model.quests_started.clear(); // (they started in an earlier session: their Begin on Quest Start scenes are not begun again)
        self.model.events.clear();
        self.model.commands.clear();
        self.vm.errors.clear();
        let _ = self.vm.take_var_changes(|_| true); // the games restored theirs from their saves
        // (mq-run round 167) a scene a restored stage started and a later restored stage stopped, whose stages are owed: its Stop
        // ran the end fragment in the engine (`Scenes::stop`), so it runs now; its stages and commands stay in the model for the
        // next tick's collect, so every game hears them as the server's own
        if restore_stopped_scene_end() {
            for (form, quest, at) in owed {
                let Some(sc) = self.scenes.as_mut() else { break };
                if sc.is_playing(form) || !sc.start(form) {
                    continue;
                }
                sc.stop(form, &mut self.model, &mut self.vm);
                sc.take_trace();
                println!("story: restore: scene {form:08X} ({} {at}'s stop): its end fragment runs (the stop the restored stages made; the quest now at {:?})", self.name(quest), self.stage_of(quest));
            }
        }
        (gaps, stops)
    }

    /// (r471) Of the fights a restore's re-read started on the player (`FragmentReread::combats`), the ones that still stand: a quest's
    /// created actor (main.rs `story_foe`) its alias still holds, not dead, started by the quest's current stage (a later stage is the
    /// story past that beat: its foes' deaths moved it on, or they were let go). The rule of a restore that has no record of the server's
    /// fights (no runtime.txt, or one written before r471); idempotent (the re-read keeps nothing else of these calls, and `story_foe`
    /// takes each actor once). Logged.
    fn standing_foes(&self, combats: &[(u32, u32, i32)]) -> Vec<u32> {
        let mut out: Vec<u32> = Vec::new();
        for &(r, quest, stage) in combats {
            let Some((q, alias, base)) = self.model.created_actor(r) else { continue };
            let cur = self.stage_of(quest).map(i32::from);
            let dead = self.is_dead(r);
            let stands = q == quest && !dead && cur == Some(stage);
            let why = if stands { "its fight stands (the server's again)".to_string() } else if dead { "dead: no fight".into() } else { format!("the quest is at {cur:?}: no fight") };
            println!("story: restore: {} {stage}'s StartCombat on {r:08X} (alias {alias}, base {base:08X}): {why}", self.name(quest));
            if stands && !out.contains(&r) {
                out.push(r);
            }
        }
        out
    }

    /// (r471) The server's story fights the last `restore` rebuilt from the done stages' fragments (`standing_foes`): the quests'
    /// created actors main.rs `story_foe` (and the leg replay) takes again when the campaign has no record of them.
    /// (r625) The restraints the last `restore` found standing (the done stages' fragments' SetRestrained, re-read).
    pub fn restored_restraints(&self) -> &[u32] {
        &self.restored_restraints
    }

    /// (r1021) The story's fights between two actors a restore found standing (`FragmentReread::pairs`): (attacker, target).
    pub fn restored_pairs(&self) -> &[(u32, u32)] {
        &self.restored_pairs
    }

    pub fn restored_foes(&self) -> &[u32] {
        &self.restored_foes
    }

    /// (r476, createdfoes.rs) The running quests' created actors that stand in the world now: an alias of a running quest holds it, it
    /// is a created NPC (`created_actor`), enabled, alive, and the server knows where it stands (`runtime_place`). Each with what the
    /// on-sight rule reads: its script-set factions plus its alias's factions (ALFC, which the engine adds while the alias holds it),
    /// the Aggression a script set, the scripts' faction reactions. Ascending reference order (deterministic).
    pub fn created_standing(&mut self) -> Vec<crate::createdfoes::Standing> {
        let mut rs: Vec<u32> = self.model.quests.values().filter(|q| q.running).flat_map(|q| q.fills.values().copied()).filter(|&r| (0xFD00_0000..0xFF00_0000).contains(&r)).collect();
        rs.sort_unstable();
        rs.dedup();
        let mut out = Vec::new();
        let by_ref = self.model.alias_factions_by_ref();   // (r711: one walk of the alias factions for the whole pass)
        for r in rs {
            let Some((quest, alias, base)) = self.model.created_actor(r) else { continue };
            if !self.model.is_enabled(r) || self.is_dead(r) {
                continue;
            }
            let Some((space, pos)) = self.model.runtime_place(r) else { continue };
            let exterior = self.space_is_exterior(space);
            let live = self.live_of_ref_in(r, by_ref.get(&r).map_or(&[][..], Vec::as_slice));
            out.push(crate::createdfoes::Standing { r, quest, alias, base, space, pos, exterior, live });
        }
        out
    }

    /// (r609) Is `space` an exterior (a worldspace, or a cell of one) as the story's world has it? An unknown space is an exterior.
    pub fn space_is_exterior(&self, space: u32) -> bool {
        !self.model.world.cells.get(&space).is_some_and(|c| c.interior || c.world == 0)
    }

    /// (r476, r609) What the engine's on-sight rule reads of reference `r` as the story has it now: its script-set factions plus the
    /// factions of the aliases that hold it (ALFC, which the engine adds while an alias holds it), the Aggression a script set, the
    /// scripts' faction reactions (fights.rs `Live`).
    pub fn live_of_ref(&self, r: u32) -> crate::fights::Live {
        self.live_of_ref_in(r, self.model.alias_factions_of(r).as_slice())
    }

    /// (r711) `live_of_ref` with `r`'s alias factions given (`Model::alias_factions_by_ref`, walked once for a pass over many actors).
    pub fn live_of_ref_in(&self, r: u32, alias_factions: &[u32]) -> crate::fights::Live {
        let x = self.model.refs.get(&r);
        let mut factions: BTreeMap<u32, i32> = x.map(|x| x.factions.clone()).unwrap_or_default();
        for &f in alias_factions {
            factions.entry(f).or_insert(0);
        }
        let aggression = x.and_then(|x| x.av.get("aggression").map(|&v| v as i32));
        crate::fights::Live { factions: (!factions.is_empty()).then_some(factions), aggression, reactions: self.model.faction_reactions.clone() }
    }

    /// (mq-run round 179) The scripts' pending update registrations (RegisterForUpdate / RegisterForSingleUpdate /
    /// RegisterForUpdateGameTime / RegisterForSingleUpdateGameTime), one line each for the campaign's `timers.txt`:
    /// `timer <form> <alias> <script> <event> game <due days> <interval days>` (game time: the due reading of the shared world
    /// clock, which the campaign keeps, so a stopped server's timer resumes with the game time it had left) or
    /// `timer <form> <alias> <script> <event> real <seconds left> <interval s>` (real time: the engine's own save keeps an
    /// OnUpdate's time left, and it runs only while the game does). A timer that fired and was not re-registered is not here.
    pub fn timers_record(&self) -> Vec<String> {
        let now = self.vm.now();
        self.model
            .timers
            .iter()
            .map(|t| {
                let (kind, due) = if t.game { ("game", t.due) } else { ("real", (t.due - now).max(0.0)) };
                format!("timer {:08X} {} {} {} {kind} {due:.9} {:.9}", t.h.form, t.h.alias, t.script, t.event, t.interval)
            })
            .collect()
    }

    /// (mq-run round 179) Re-arms the registrations a campaign's `timers.txt` kept (`timers_record`), after `restore` (which runs
    /// no fragment, so registers nothing): each as it was, one per object and event (the registration rule). Returns how many.
    pub fn restore_timers(&mut self, lines: &[String]) -> usize {
        let now = self.vm.now();
        let mut n = 0;
        for l in lines {
            let t: Vec<&str> = l.split_whitespace().collect();
            let [tag, form, alias, script, event, kind, due, interval] = t[..] else { continue };
            let (Ok(form), Ok(alias), Ok(due), Ok(interval)) = (u32::from_str_radix(form, 16), alias.parse::<i32>(), due.parse::<f64>(), interval.parse::<f64>()) else { continue };
            if tag != "timer" || !matches!(kind, "game" | "real") || !due.is_finite() || !interval.is_finite() {
                continue;
            }
            let game = kind == "game";
            let h = crate::papyrus::vm::Handle { form, alias };
            self.model.timers.retain(|x| !(x.h == h && x.event == event));
            self.model.timers.push(crate::papyrus::model::Timer { h, script: script.to_string(), event: event.to_string(), due: if game { due } else { now + due }, interval, game });
            n += 1;
        }
        n
    }

    /// (mq-run round 298) A resumed campaign's own record of its registrations (`timers.txt`, the server's state when it stopped) is the
    /// whole of them: the ones a restore re-derived (`restore`'s re-read fragments, a start-up OnInit) are dropped before it is re-armed,
    /// so a registration that had fired once or been unregistered does not come back. Returns how many were dropped.
    pub fn drop_restore_timers(&mut self) -> usize {
        let n = self.model.timers.len();
        self.model.timers.clear();
        n
    }

    /// (mq-run round 306) The server's own runtime story state, for the campaign's `runtime.txt` (main.rs `save_runtime`): a versioned
    /// header, the count of stages done it goes with (its generation: a restore whose ledger has another count does not take it), the
    /// update registrations (`timers_record`'s lines, time left for real-time ones), every script variable that differs from its
    /// instance's creation value (sk-papyrus `Vm::vars_record`), the playing scenes (`Scenes::record`), and an end line counting
    /// the body (a short file is refused). `restore_runtime` reads it back.
    pub fn runtime_record(&self) -> String {
        self.runtime_record_with(&[])
    }

    /// (mq-run round 308) `runtime_record` with the story actors' bodies (`bodies_record`) and `extra` lines in its body: the flight
    /// keepers the server runs beside the story (flyers.rs `record`: Aloft, Held, Flyers), which the caller holds.
    pub fn runtime_record_with(&self, extra: &[String]) -> String {
        self.runtime_record_full(extra, None)
    }

    /// (r656) `runtime_record_with` and the record's own acceptance test and instance list: `ledger <n>` (when `ledger` is Some: the
    /// count of stage lines in the ledger file this record was written beside, as `ledger_history` reads them, main.rs `save_runtime`)
    /// and a `vinst` line per script instance (sk-papyrus `Vm::instances_record`). Written whatever SK_RUNTIME_RECORD_WINS says (a
    /// checkpoint exported with the switch off can be loaded with it on); a reader with the switch off passes both by.
    pub fn runtime_record_full(&self, extra: &[String], ledger: Option<usize>) -> String {
        let stages: usize = self.stages_done().values().map(|s| s.len()).sum();
        let mut body: Vec<String> = ledger.map(|n| format!("ledger {n}")).into_iter().collect();
        body.extend(self.vm.instances_record());
        body.extend(self.timers_record());
        body.extend(self.vm.vars_record());
        if let Some(sc) = self.scenes.as_ref() {
            body.extend(sc.record());
        }
        body.extend(self.bodies_record());
        body.extend(extra.iter().cloned());
        let mut out = format!("{RUNTIME_HEADER}\nstages {stages}\n");
        for l in &body {
            out.push_str(l);
            out.push('\n');
        }
        out.push_str(&format!("end {}\n", body.len()));
        out
    }

    /// (mq-run round 306) A campaign's `runtime.txt` (`runtime_record`) made authoritative after `restore` (which rebuilt the same
    /// state by re-reading the done stages' fragments): its registrations replace every one the restore made, its variables replace
    /// the VM's (each reset to its creation value first), its scenes replace the ones the restore began. All or nothing: Err (the
    /// reason) when the header, the generation (the stages done now), the end count or any line does not read, and then nothing
    /// changed (the re-read's state stands: today's behaviour). Ok: a summary line.
    pub fn restore_runtime(&mut self, text: &str) -> Result<String, String> {
        self.restore_runtime_with(text, |x| if x.is_empty() { Ok(()) } else { Err(format!("{} flight lines and no flight keepers to take them", x.len())) })
    }

    /// (mq-run round 308) `restore_runtime` with the record's flight keepers' lines (flyers.rs `RECORD_TAGS`) handed to `extra`, which
    /// reads them (flyers.rs `check_record`) before anything is applied: its Err refuses the whole record, nothing changed. The story
    /// actors' bodies (`body`/`benabled`/`bflight` lines) replace the restore's; a record without them (round 306's) restores as before
    /// and says the bodies were rebuilt by the restore's rules.
    pub fn restore_runtime_with(&mut self, text: &str, extra: impl FnOnce(&[String]) -> Result<(), String>) -> Result<String, String> {
        self.restore_runtime_checked(text, None, false, extra)
    }

    /// (r656) `restore_runtime_with` with the record's acceptance test like with like, when `wins` (SK_RUNTIME_RECORD_WINS,
    /// `runtime_record_wins_on`): a record that carries `ledger <n>` (`runtime_record_full`) is in step when `ledger_lines` (the count
    /// of stage lines in the ledger this server restored, `ledger_history(..).len()`) is that n, whatever its `stages` count says (that
    /// one counts every stage the writer held, the ones its start's saves seeded too, which never reach the ledger: compared with a
    /// ledger-only restore it refused every checkpoint the gym loaded). A record with no `ledger` line (an older writer) or no ledger
    /// count given: the `stages` test, as before. And its variables restored item by item (`Vm::restore_vars_named`: the instances the
    /// record names go to its values, the others keep theirs). `wins` false: today's, exactly (the `ledger` and `vinst` lines passed by).
    pub fn restore_runtime_checked(&mut self, text: &str, ledger_lines: Option<usize>, wins: bool, extra: impl FnOnce(&[String]) -> Result<(), String>) -> Result<String, String> {
        let lines: Vec<&str> = text.lines().collect();
        if lines.first() != Some(&RUNTIME_HEADER) {
            return Err(format!("not a runtime record (header {:?})", lines.first()));
        }
        let stages: usize = self.stages_done().values().map(|s| s.len()).sum();
        let gen = lines.get(1).and_then(|l| l.strip_prefix("stages ")).and_then(|n| n.parse::<usize>().ok()).ok_or("no stages line")?;
        let rec_ledger = lines.iter().find_map(|l| l.strip_prefix("ledger ")).and_then(|n| n.parse::<usize>().ok());
        let test = match (wins, rec_ledger, ledger_lines) {
            (true, Some(n), Some(have)) if n != have => {
                return Err(format!("written beside a ledger of {n} stage lines; this ledger has {have} (a crash between the record and the ledger)"));
            }
            (true, Some(n), Some(_)) => format!("in step with its ledger ({n} stage lines; written with {gen} stages done, the ledger's restore has {stages})"),
            _ if gen != stages => return Err(format!("written with {gen} stages done; the ledger's restore has {stages} (a crash between the record and the ledger)")),
            _ => format!("{gen} stages done"),
        };
        let body = &lines[2..lines.len().saturating_sub(1).max(2)];
        let end = lines.last().and_then(|l| l.strip_prefix("end ")).and_then(|n| n.parse::<usize>().ok());
        if lines.len() < 3 || end != Some(body.len()) {
            return Err(format!("torn: {} body lines, the end line says {:?}", body.len(), end));
        }
        let (mut timers, mut vars, mut scenes, mut bodies, mut flights) = (Vec::new(), Vec::new(), Vec::new(), None, Vec::new());
        let mut named: BTreeSet<(u32, i32, String)> = BTreeSet::new();
        for l in body {
            let tag = l.split(' ').next().unwrap_or("");
            match tag {
                "ledger" => {}
                "vinst" => {
                    let t: Vec<&str> = l.split(' ').collect();
                    match t[..] {
                        [_, f, a, s] if u32::from_str_radix(f, 16).is_ok() && a.parse::<i32>().is_ok() => {
                            named.insert((u32::from_str_radix(f, 16).unwrap_or(0), a.parse().unwrap_or(-1), s.to_string()));
                        }
                        _ => return Err(format!("bad vinst line `{l}`")),
                    }
                }
                "bodies" | "body" | "bmade" | "bdead" | "benabled" | "bflight" => bodies.get_or_insert_with(Vec::new).push(l.to_string()),
                // (round 323: the party's lock fact's `plock` lines go to the caller with the flight keepers')
                // (r789, 12-17: the NPC bodies' trigger occupancy, `trigin`, too: whatever SK_TRIG_RECORD_INSIDE says, so a record that has
                // them is not refused; the caller applies them only with the switch on)
                // (r1035: r1022's `piece` line too: it was read as a scene's, so from Helgen's line on every restart refused the whole record)
                t if crate::flyers::RECORD_TAGS.contains(&t) || t == crate::playerlock::RECORD_TAG || t == crate::storytrig::RECORD_TAG || crate::setpiece::RECORD_TAGS.contains(&t) => flights.push(l.to_string()),
                "timer" => {
                    let t: Vec<&str> = l.split_whitespace().collect();
                    let ok = t.len() == 8 && u32::from_str_radix(t[1], 16).is_ok() && t[2].parse::<i32>().is_ok() && matches!(t[5], "game" | "real") && t[6].parse::<f64>().is_ok_and(f64::is_finite) && t[7].parse::<f64>().is_ok_and(f64::is_finite);
                    if !ok {
                        return Err(format!("bad timer line `{l}`"));
                    }
                    timers.push(l.to_string());
                }
                "var" => {
                    let t: Vec<&str> = l.splitn(6, ' ').collect();
                    if t.len() != 6 || u32::from_str_radix(t[1], 16).is_err() || t[2].parse::<i32>().is_err() || crate::papyrus::vm::decode_value(t[5]).is_none() {
                        return Err(format!("bad var line `{l}`"));
                    }
                    vars.push(l.to_string());
                }
                _ => scenes.push(l.to_string()),
            }
        }
        // (round 308) read before anything changes: the bodies and the flight keepers' lines
        let bodies = bodies.map(|b| read_bodies(&b)).transpose()?;
        extra(&flights)?;
        let n_scenes = match self.scenes.as_mut() {
            Some(sc) => sc.restore_record(&scenes, &mut self.model)?,
            None if scenes.is_empty() => 0,
            None => return Err("scene lines but the story plays no scenes".into()),
        };
        let mut items = String::new();
        let (set, bad) = if wins {
            // (the instances the record speaks for: its `vinst` lines, and any its `var` lines name)
            for l in &vars {
                let t: Vec<&str> = l.splitn(6, ' ').collect();
                named.insert((u32::from_str_radix(t[1], 16).unwrap_or(0), t[2].parse().unwrap_or(-1), t[3].to_string()));
            }
            let (set, bad, changed, kept, kept_vars) = self.vm.restore_vars_named(&mut self.model, &vars, &named);
            self.record_two = named.iter().filter(|(_, a, s)| *a < 0 && crate::storyact::TWO_STATE.contains(&s.as_str())).map(|n| n.0).collect();
            items = format!("; the record won: {changed} variables of its {} instances changed to its values; it lacks {kept} instances, kept as they were ({kept_vars} variables off their creation values)", named.len());
            (set, bad)
        } else {
            self.vm.restore_vars(&mut self.model, &vars)
        };
        for l in &bad {
            println!("story: runtime: variable line not set (no such instance): {l}");
        }
        // the conditions' copy of the quests' variables (GetVMQuestVariable) as the VM has them now
        let quests: BTreeSet<u32> = self.model.quest_vars.keys().map(|(q, _)| *q).chain(vars.iter().filter_map(|l| u32::from_str_radix(l.split(' ').nth(1)?, 16).ok())).collect();
        for q in quests {
            self.model.quest_vars.retain(|(x, _), _| *x != q);
            for (name, mut v) in self.vm.quest_vars(q) {
                // quest_vars merges conditional scripts by name. On a placed two-state
                // override this can substitute the inherited script's opposite isOpen.
                // Use the same instance as two_state_start, including any saved change.
                if name == "::isopen_var" {
                    if let Some((script, placed)) = self.model.two_state_override(q) {
                        v = self.vm.script_bool(q, &script, &name).unwrap_or(placed) as i32 as f32;
                    }
                }
                self.model.quest_vars.insert((q, name), v);
            }
        }
        let dropped = self.drop_restore_timers();
        let armed = self.restore_timers(&timers);
        let _ = self.vm.take_var_changes(|_| true); // the games restored theirs from their saves
        let bodies = match bodies {
            Some(b) => self.apply_bodies(b),
            None => {
                println!("story: runtime: the record has no story actors' bodies (round 306's): their places, enables and flights rebuilt by the restore's rules");
                "bodies rebuilt (an older record)".to_string()
            }
        };
        let lead = if wins { format!("{test}: ") } else { String::new() };
        Ok(format!("{lead}{armed} registrations (the restore's {dropped} replaced), {set} script variables, {n_scenes} playing scenes, {bodies}, {} flight lines{items}", flights.len()))
    }

    /// (mq-run round 308) The story's bodies for the runtime record: `bodies 1` (the record has them), every reference the server
    /// moved (`body <ref> <cell|-> <x:y:z|->`: `Model::ref_cell` / `ref_pos`), every reference whose enable differs from the
    /// plugin's (`benabled <ref> 0|1`) and every flight the model keeps (`bflight <actor> <state> <allow> <fight> <scene> <space>
    /// <t0> <speed> <path>`: `Model::flying`, the scene clock's t0). Floats as their bits.
    pub fn bodies_record(&self) -> Vec<String> {
        let m = &self.model;
        let f = |x: f32| format!("{:08X}", x.to_bits());
        let pt = |p: &[f32; 3]| format!("{}:{}:{}", f(p[0]), f(p[1]), f(p[2]));
        let mut out = vec!["bodies 1".to_string()];
        // (r1017) whose run-time references the lines below name: the next run numbers them anew
        if crate::storyfacts::created_enable_facts_on() {
            out.extend(self.created_cast().iter().map(|c| format!("bmade {:08X} {:08X} {} {}", c.r, c.quest, c.alias, c.switched as u8)));
        }
        // (r1025) the dead among them (a placed one's death is the ledger's: `adopt_ledger_deaths`)
        if m.created_at_start {
            out.extend(m.created_alias_actors().into_iter().filter(|&r| self.is_dead(r)).map(|r| format!("bdead {r:08X}")));
        }
        let moved: BTreeSet<u32> = m.ref_cell.keys().chain(m.ref_pos.keys()).copied().collect();
        for r in moved {
            out.push(format!("body {r:08X} {} {}", m.ref_cell.get(&r).map_or("-".into(), |c| format!("{c:08X}")), m.ref_pos.get(&r).map_or("-".into(), pt)));
        }
        for (r, s) in &m.refs {
            if s.enabled == m.world.initially_disabled.contains(r) {
                out.push(format!("benabled {r:08X} {}", s.enabled as u8));
            }
        }
        // (r1057) and a child at its start state against its switched parent: silent, the reader has it follow (`settle_record_children`)
        out.extend(m.unlike_their_parents().into_iter().map(|(r, on)| format!("benabled {r:08X} {}", on as u8)));
        for (a, x) in &m.flying {
            let path = if x.path.is_empty() { "-".to_string() } else { x.path.iter().map(pt).collect::<Vec<_>>().join(",") };
            out.push(format!("bflight {a:08X} {} {} {} {} {:08X} {} {} {path}", x.state, x.allow as u8, x.fight as u8, x.scene as u8, x.space, f(x.t0), f(x.speed)));
        }
        out
    }

    fn apply_bodies(&mut self, mut b: Bodies) -> String {
        self.enables_exact = true;
        let made = std::mem::take(&mut b.made);
        if !made.is_empty() && crate::storyfacts::created_enable_facts_on() {
            // (r1017) each character of the record is the one its alias holds in this run; one whose alias holds nobody now is dropped
            let mut now: BTreeMap<u32, u32> = BTreeMap::new();
            for &(old, quest, alias, switched) in &made {
                if !self.model.quests.get(&quest).is_some_and(|q| q.running) {
                    continue;
                }
                // (r1037: with the numbers kept `r` is `old`; another holder (the alias was refilled) still takes the record's state here)
                let r = self.model.made_for(quest, alias);
                if is_story_made(r) && self.model.runtime_alias_actor(r).is_some() {
                    now.insert(old, r);
                    self.model.refs.entry(r).or_default().switched |= switched;
                }
            }
            // (a number the record names for nobody, a torch's or an item's, stays as it was, unless a character has it now)
            let named: BTreeSet<u32> = made.iter().map(|m| m.0).collect();
            let theirs: BTreeSet<u32> = now.values().copied().collect();
            // (r1037) with the numbers kept, one that nothing has is nobody's: its state is not carried from record to record
            let nobodys: BTreeSet<u32> = match self.numbers_kept() {
                true => b.cells.keys().chain(b.pos.keys()).chain(b.flying.keys()).copied().chain(b.enabled.iter().map(|x| x.0)).filter(|&r| is_story_made(r) && !self.model.is_created(r)).collect(),
                false => BTreeSet::new(),
            };
            let at = |r: u32| if nobodys.contains(&r) && !named.contains(&r) { None } else if named.contains(&r) { now.get(&r).copied() } else { Some(r).filter(|r| !theirs.contains(r)) };
            b.cells = b.cells.into_iter().filter_map(|(r, x)| Some((at(r)?, x))).collect();
            b.pos = b.pos.into_iter().filter_map(|(r, x)| Some((at(r)?, x))).collect();
            b.flying = b.flying.into_iter().filter_map(|(r, x)| Some((at(r)?, x))).collect();
            b.enabled = b.enabled.into_iter().filter_map(|(r, x)| Some((at(r)?, x))).collect();
            b.dead = b.dead.into_iter().filter_map(&at).collect();
            self.record_made = theirs;
        }
        if self.model.created_at_start {
            // (r1025) one the record does not name (a record written before SK_CREATED_AT_START) stays as the restore made it
            let m = &self.model;
            for r in m.created_alias_actors().into_iter().filter(|r| !self.record_made.contains(r)) {
                // (a number the record used for somebody else, or named for nobody)
                (b.cells.remove(&r), b.pos.remove(&r), b.flying.remove(&r));
                b.enabled.retain(|x| x.0 != r);
                b.cells.extend(m.ref_cell.get(&r).map(|&c| (r, c)));
                b.pos.extend(m.ref_pos.get(&r).map(|&p| (r, p)));
                b.enabled.push((r, m.is_enabled(r)));
            }
        }
        // (r796, 12-17) the record's own places, kept apart from the model's (a seed load moves the actors on after this)
        self.record_bodies = b.pos.iter().filter_map(|(r, p)| b.cells.get(r).map(|c| (*r, *c, *p))).collect();
        let m = &mut self.model;
        let n = (b.cells.len().max(b.pos.len()), b.enabled.len(), b.flying.len());
        (m.ref_cell, m.ref_pos, m.flying) = (b.cells, b.pos, b.flying);
        let initially: Vec<(u32, bool)> = m.refs.keys().map(|r| (*r, !m.world.initially_disabled.contains(r))).collect();
        for (r, on) in initially {
            if let Some(s) = m.refs.get_mut(&r) {
                s.enabled = on;
            }
        }
        let named: BTreeSet<u32> = b.enabled.iter().map(|x| x.0).collect();
        for (r, on) in b.enabled {
            m.refs.entry(r).or_default().enabled = on;
        }
        // (r1057) a record of an older start rule is silent on a child its parent's switch left where that rule started it
        let followed = m.settle_record_children(&named);
        for r in b.dead {
            m.refs.entry(r).or_default().dead = true;
        }
        let more = if followed.is_empty() {
            String::new()
        } else {
            let some: Vec<String> = followed.iter().take(8).map(|(r, on)| format!("{r:08X}={}", *on as u8)).collect();
            format!(" ({} children it is silent on as their switched parents have them: {}{}; SK_RECORD_CHILD_FOLLOWS)", followed.len(), some.join(" "), if followed.len() > 8 { " .." } else { "" })
        };
        format!("{} story bodies placed, {} enables{more}, {} flights", n.0, n.1, n.2)
    }

    /// (r796, 12-17, `SK_TRIG_RECORD_INSIDE`, storytrig.rs `seed_npcs_at`) The NPC bodies the last taken runtime record placed (its
    /// `body` lines with a cell and a position): (form, space, feet) for each actor (an NPC_ base, not the player) the story has
    /// enabled now (a disabled actor has no body for a trigger to count), its space the cell's worldspace outside and the cell itself
    /// inside (`place_of`'s rule). The places are the record's own, not where a seed load moved the actors after it: the record's
    /// script variables were written with its bodies there. Empty when no record with bodies was taken.
    pub fn record_npc_bodies(&self) -> Vec<(u32, u32, [f32; 3])> {
        let w = &self.model.world;
        self.record_bodies
            .iter()
            .filter(|(r, _, _)| *r != PLAYER_REF && self.is_actor(*r) && self.model.is_enabled(*r))
            .map(|&(r, cell, pos)| (r, w.cells.get(&cell).filter(|c| !c.interior && c.world != 0).map_or(cell, |c| c.world), pos))
            .collect()
    }

    /// (mq-run round 306) The playing scenes' phases (form -> phase), for the runtime tests.
    pub fn scene_phases(&self) -> Vec<(u32, i32)> {
        let Some(sc) = self.scenes.as_ref() else { return Vec::new() };
        sc.record().iter().filter_map(|l| {
            let t: Vec<&str> = l.split(' ').collect();
            (t.first() == Some(&"scene")).then(|| Some((u32::from_str_radix(t[1], 16).ok()?, t[2].parse().ok()?))).flatten()
        }).collect()
    }

    /// (mq-run round 181) The start save's script update registrations (savefile.rs `timers_from_dir`: the Papyrus section's update
    /// lists, agreed across the games' saves), held until the shared world clock reads the save's time (`arm_seed_timers`): a game-time
    /// one's time left counts from that reading, not from the server's unseeded clock. Only for a campaign seeded from a save (no
    /// `timers.txt`: a resumed one re-arms its own); a second call replaces the first (never doubles).
    pub fn seed_timers(&mut self, regs: Vec<crate::savefile::SavedTimer>) {
        self.seed_timers = regs;
    }

    /// (mq-run round 181) Arms the held start-save registrations (`seed_timers`) against the clocks as they read now: each one per
    /// object and event (the registration rule: it replaces one the restore made), due after the time the save had left, repeating at
    /// its interval or single. Once: they are gone after. Returns a line per registration armed.
    pub fn arm_seed_timers(&mut self) -> Vec<String> {
        let (now, days) = (self.vm.now(), self.vm.game_days());
        let mut out = Vec::new();
        for t in std::mem::take(&mut self.seed_timers) {
            let h = crate::papyrus::vm::Handle { form: t.form, alias: t.alias };
            let event = t.event();
            let due = if t.game { days } else { now } + t.left_units();
            self.model.timers.retain(|x| !(x.h == h && x.event == event));
            self.model.timers.push(crate::papyrus::model::Timer { h, script: "save".into(), event: event.into(), due, interval: t.interval_units(), game: t.game });
            out.push(format!("{:08X} alias {} {event} in {:.3} {} ({})", t.form, t.alias, t.left_units(), if t.game { "game days" } else { "s" }, if t.single { "single".into() } else { format!("every {:.3}", t.interval_units()) }));
        }
        out
    }

    /// Whether start-save registrations wait for the clock (`seed_timers`).
    /// (r656) The held start-save registrations dropped unarmed (an accepted runtime record's own are the server's): how many.
    pub fn drop_seed_timers(&mut self) -> usize {
        std::mem::take(&mut self.seed_timers).len()
    }

    pub fn seed_timers_pending(&self) -> bool {
        !self.seed_timers.is_empty()
    }

    /// (mq-run round 223) The start save's location keyword data (savefile.rs `location_data_from_dir`): the values the campaign's
    /// scripts set before the save (CWScript's hold owners, CWOwner 0002A456: GetKeywordDataForLocation in MQ301's and MQ302's lines),
    /// which a seeded server never ran. Returns how many were set.
    pub fn seed_location_data(&mut self, data: &BTreeMap<(u32, u32), f32>) -> usize {
        for (&(l, k), &v) in data {
            self.model.seed_keyword_data(l, k, v);
        }
        data.len()
    }

    /// (mq-run round 226) The start saves' globals, quest script variables and player factions, each behind its switch (savefile.rs
    /// `seed_globals_on`, `seed_script_vars_on`, `seed_player_factions_on`), for main.rs's and legreplay.rs's seeded starts. The log.
    pub fn seed_campaign_state(&mut self, dir: &Path) -> Vec<String> {
        self.seed_campaign_state_counted(dir).0
    }

    /// (r656) `seed_campaign_state` and its counts: (globals that differ from the plugin's, quest script variables set, player factions).
    pub fn seed_campaign_state_counted(&mut self, dir: &Path) -> (Vec<String>, [usize; 3]) {
        let mut log = Vec::new();
        let mut n = [0usize; 3];
        if crate::savefile::seed_globals_on() {
            let (g, l) = crate::savefile::globals_from_dir(dir);
            log.extend(l);
            n[0] = self.seed_globals(&g);
            log.push(format!("seed: {} globals from the saves ({} differ from the plugin's)", g.len(), n[0]));
        }
        if crate::savefile::seed_script_vars_on() {
            let (sc, l) = crate::savefile::script_vars_from_dir(dir);
            log.extend(l);
            let (set, missing) = self.seed_script_vars(&sc);
            n[1] = set;
            log.push(format!("seed: {set} quest script variables from the saves ({missing} the loaded scripts do not declare)"));
        }
        if crate::savefile::seed_player_factions_on() {
            let (f, _, l) = crate::savefile::player_factions_from_dir(dir);
            log.extend(l);
            n[2] = self.seed_player_factions(&f);
            log.push(format!("seed: {} player factions from the saves", n[2]));
        }
        (log, n)
    }

    /// (mq-run round 226) The start save's global variables (savefile.rs `globals_from_dir`: the calendar's left out, the world clock
    /// keeps them): what the campaign's scripts and the engine set before the save (GetGlobalValue conditions, GlobalVariable.GetValue).
    /// Returns how many differ from what the server had.
    pub fn seed_globals(&mut self, globals: &BTreeMap<u32, f32>) -> usize {
        let mut n = 0;
        for (&g, &v) in globals {
            if crate::savefile::calendar_global(g) {
                continue;
            }
            n += (self.model.globals.insert(g, v) != Some(v)) as usize;
        }
        n
    }

    /// (mq-run round 226) The start save's quest script variables (savefile.rs `script_vars_from_dir`), set on the quests' script
    /// instances after `restore` and `seed_quests`: the save's values win over what restore's re-run fragments set (the save is what
    /// the games hold; a fragment re-run on the server sets what the stage set then, not what later stages and events left), and the
    /// ledger's own later stages are not undone (a resumed campaign takes no seed). Only quests the story binds; numeric ones also go to
    /// the model's GetVMQuestVariable table. Returns (variables set, variables the loaded scripts do not declare).
    pub fn seed_script_vars(&mut self, scripts: &[crate::savefile::SavedScript]) -> (usize, usize) {
        use crate::papyrus::vm::Handle;
        use crate::savefile::SavedVar;
        let (mut set, mut missing) = (0, 0);
        for sc in scripts {
            if !self.model.bindings.contains_key(&sc.form) {
                continue;
            }
            for (name, v) in &sc.vars {
                let val = match v {
                    SavedVar::Int(i) => Value::int(*i),
                    SavedVar::Float(f) => Value::float(*f),
                    SavedVar::Bool(b) => Value::boolean(*b),
                    SavedVar::Str(t) => Value::str(t.clone()),
                    SavedVar::Object { ty, form, alias } => Value::obj(Handle { form: *form, alias: *alias }, ty),
                    SavedVar::NoObject { .. } => Value::none(),
                };
                if !self.vm.seed_var(&mut self.model, Handle::form(sc.form), &sc.script, name, val) {
                    missing += 1;
                    continue;
                }
                set += 1;
                let n = match v {
                    SavedVar::Int(i) => *i as f32,
                    SavedVar::Float(f) => *f,
                    SavedVar::Bool(b) => *b as i32 as f32,
                    _ => continue,
                };
                self.model.quest_vars.insert((sc.form, name.to_lowercase()), n);
            }
        }
        (set, missing)
    }

    /// (mq-run round 226) The start save's player factions (savefile.rs `player_factions_from_dir`) on the story's player: the party, so
    /// the list the saves agree on (each game's own is its player's, logged; the story has one player record). A faction's rank as the
    /// save has it (-1: removed), which GetFactionRank / GetInFaction on the player read before the plugin's list. Returns how many.
    pub fn seed_player_factions(&mut self, factions: &BTreeMap<u32, i32>) -> usize {
        let st = self.model.refs.entry(PLAYER_REF).or_default();
        for (&f, &r) in factions {
            st.factions.insert(f, r);
        }
        self.model.touch_live(); // (round 459: tick_fights' live map reads them)
        factions.len()
    }

    /// The session's start save's quests (savefile.rs `quests_from_dir`, agreed across the games' saves), after `restore`: each quest the
    /// ledger has no stage of is set as the save has it (running or not, its done stages, completed, already run), running nothing. The
    /// ledger wins where it has the quest (it is this campaign's record; the save is where its games started). mq-run round 27: the
    /// m8ck-cave saves run WEJS21, WERoad07 and WE100 and m9f-cave Favor253, which the ledger never listed, so the server had them
    /// not running and their stages came first by a game's report. Returns how many quests were seeded.
    pub fn seed_quests(&mut self, quests: &BTreeMap<u32, crate::savefile::SavedQuest>, ledger: &[(u32, u16)]) -> usize {
        let in_ledger: std::collections::BTreeSet<u32> = ledger.iter().map(|h| h.0).collect();
        let mut n = 0;
        for (&quest, q) in quests {
            if in_ledger.contains(&quest) || !self.model.bindings.contains_key(&quest) {
                continue;
            }
            let done: Vec<i32> = q.done().into_iter().map(i32::from).collect();
            if !q.running() && done.is_empty() && !q.already_run && !q.completed() {
                continue; // (changed for something not read here: the plugin's state as far as the story goes)
            }
            self.model.seed_quest(&mut self.vm, quest, q.running(), q.completed(), q.already_run, &done);
            if let Some(&top) = done.iter().max() {
                self.restored_at.insert(quest, top as u16);
            }
            n += 1;
            if q.running() {
                self.seeded_running.insert(quest);
                self.seed_encounter_stop(quest);
            }
        }
        self.model.quests_started.clear();
        self.model.events.clear();
        self.model.commands.clear();
        self.vm.errors.clear();
        let _ = self.vm.take_var_changes(|_| true);
        n
    }

    /// The stages the start save's quests have done that the ledger never listed, for a quest the ledger does have (`seed_quests` keeps
    /// the ledger's own there): each is marked done, running nothing, when it is below the quest's restored current stage (the campaign
    /// was past it when the save was made; a stage above it is still the story's to reach). The ledger records the stages the server set
    /// or a game reported, never those a scene's fragment set in a game while SceneFragsServer was off: mq-run round 57, m9j2-cave's
    /// ledger has MQ104 10, 15 and on to 200 but not 12 or 13, which MQ104FortIntroScene's and MQ104's own scenes set in every game, so
    /// MQ103DelphineHoldPosition (GetStageDone MQ103 180 and not MQ104 12) stayed Delphine's package on the server (round 56's
    /// Dragonsreach seat in leg 7). Returns the (quest, stage) pairs filled, in order.
    pub fn seed_ledger_gaps(&mut self, quests: &BTreeMap<u32, crate::savefile::SavedQuest>, ledger: &[(u32, u16)]) -> Vec<(u32, u16)> {
        let in_ledger: std::collections::BTreeSet<u32> = ledger.iter().map(|h| h.0).collect();
        let mut filled = Vec::new();
        for (&quest, q) in quests {
            if !in_ledger.contains(&quest) || !self.model.bindings.contains_key(&quest) {
                continue;
            }
            let Some(cur) = self.model.quests.get(&quest).map(|x| x.stage).filter(|&c| c > 0) else { continue };
            for s in q.done() {
                if i32::from(s) < cur && !self.is_done(quest, s) {
                    self.model.quests.entry(quest).or_default().done.insert(i32::from(s));
                    filled.push((quest, s));
                }
            }
        }
        filled
    }

    /// The quests the ledger has that the start saves agree have stopped (not running, and done as far as the server's restored stage or
    /// further: the save is not behind), while the server's restore left them running: stopped here, nothing run (no Shut Down stage, no
    /// fragment: the games ran theirs before the save). `restore` replays the ledger's stages without their fragments, so a Stop() or
    /// CompleteQuest() in the last stage's fragment never ran on the server. mq-run round 59, the seeds of legs 8 and 11-14 (qMQ202a-cave
    /// .. qMQ302azf-cave): MQ201Party 00063B57 at 100 (its last stage) still ran on the server, and its aliases' sandboxes
    /// (MQ201ErikurSandbox 000FEAA7, MQ201GuestPartySandbox 00065A1C: GetStageDone MQ201 20 / 70 == 0, stages that branch never set) were
    /// Erikur's and two guests' packages there, the Embassy's party after it ended in every game. Returns the quests stopped.
    pub fn seed_ledger_stops(&mut self, quests: &BTreeMap<u32, crate::savefile::SavedQuest>, ledger: &[(u32, u16)]) -> Vec<u32> {
        let in_ledger: std::collections::BTreeSet<u32> = ledger.iter().map(|h| h.0).collect();
        let mut stopped = Vec::new();
        for (&quest, q) in quests {
            // (flags None: the change form does not say whether it runs: left as the ledger has it)
            if !in_ledger.contains(&quest) || q.flags.is_none() || q.running() || !self.model.bindings.contains_key(&quest) {
                continue;
            }
            let Some(st) = self.model.quests.get_mut(&quest) else { continue };
            let top = q.done().into_iter().max().map(i32::from).unwrap_or(-1);
            if !st.running || top < st.stage {
                continue;
            }
            st.running = false;
            st.stopped = true;
            st.completed |= q.completed();
            stopped.push(quest);
        }
        stopped
    }

    /// The quests a restored stage's own fragment stopped (mq-run round 108). `restore` replays the ledger's stages without their
    /// fragments, so a `<quest property>.Stop()` (or `Stop()` on the fragment's own quest: `self`, `GetOwningQuest()`) in a done stage's
    /// fragment never ran on the server; with no save to say so (`seed_ledger_stops` needs the start saves to agree) the quest stayed
    /// running at its last stage. Each such call that is unconditional (no jump before it in the fragment: a branch's Stop is not
    /// known to have run) stops its quest, in the history's order, unless the history sets a stage of that quest after the stop (it
    /// was started again). Nothing runs (the games ran theirs). Leg 11 (batch-1129-1506/742eda3b): MQ105Ustengrav 000713DC stood at
    /// 60 on the server, every game was told 60 at its join, started the quest again (its aliases made optional) and showed "Meet with
    /// whoever took the horn"; the party travelled to the Sleeping Giant. Returns (stopped quest, by quest, by stage) in history order.
    /// `SK_STORY_NO_FRAGMENT_STOPS=1`: off.
    pub fn restore_fragment_stops(&mut self, history: &[(u32, u16)]) -> Vec<(u32, u32, u16)> {
        let stops = self.fragment_stops(history);
        let mut out = Vec::new();
        for (target, by, stage) in stops {
            let Some(q) = self.model.quests.get_mut(&target) else { continue };
            if !q.running {
                continue;
            }
            q.running = false;
            q.stopped = true;
            out.push((target, by, stage));
        }
        out
    }

    /// The stops `restore_fragment_stops` makes, not applied: (quest, by quest, by stage), the last per quest, for the quests the
    /// history sets nothing of after the stop.
    pub fn fragment_stops(&mut self, history: &[(u32, u16)]) -> Vec<(u32, u32, u16)> {
        use crate::papyrus::pex::{Arg, Op};
        let mut last_set: BTreeMap<u32, usize> = BTreeMap::new();
        for (i, &(q, _)) in history.iter().enumerate() {
            last_set.insert(q, i);
        }
        let mut stopped_at: BTreeMap<u32, (usize, u32, u16)> = BTreeMap::new();
        let mut seen = std::collections::BTreeSet::new();
        for (i, &(quest, stage)) in history.iter().enumerate() {
            if !seen.insert((quest, stage)) {
                continue; // (a stage said again: its fragment ran once)
            }
            let Some(b) = self.model.bindings.get(&quest) else { continue };
            let frags: Vec<(String, String)> = b.fragments.iter().filter(|f| f.stage == stage as i32).map(|f| (f.script.clone(), f.function.clone())).collect();
            let props = b.props.clone();
            for (script, function) in frags {
                let Some(sc) = self.vm.get_script(&script) else { continue };
                let Some(func) = sc.states.get("").and_then(|fns| fns.get(&function.to_lowercase())).cloned() else { continue };
                let mut own: std::collections::BTreeSet<String> = ["self".to_string()].into();
                for ins in &func.code {
                    if matches!(ins.op, Op::Jmp | Op::JmpT | Op::JmpF) {
                        break; // (past a branch: what follows is not known to have run)
                    }
                    if matches!(ins.op, Op::Cast | Op::Assign) && ins.args.len() >= 2 {
                        // (`Quest __temp = self as Quest; MyScript kmyQuest = __temp as MyScript`: the fragment's own quest)
                        if own.contains(&ins.args[1].s().to_lowercase()) {
                            own.insert(ins.args[0].s().to_lowercase());
                        }
                        continue;
                    }
                    if ins.op != Op::CallMethod || ins.args.len() < 3 {
                        continue;
                    }
                    let method = ins.args[0].s().to_lowercase();
                    let obj = ins.args[1].s().to_lowercase();
                    if method == "getowningquest" {
                        if let Arg::Ident(r) = &ins.args[2] {
                            own.insert(r.to_lowercase());
                        }
                        continue;
                    }
                    if method != "stop" {
                        continue;
                    }
                    let target = if own.contains(&obj) {
                        Some(quest)
                    } else {
                        obj.strip_prefix("::")
                            .and_then(|v| v.strip_suffix("_var"))
                            .and_then(|p| props.get(&script.to_lowercase()).and_then(|m| m.get(p)))
                            .map(|v| v.h.form)
                            .filter(|&f| f != 0 && self.model.bindings.contains_key(&f))
                    };
                    if let Some(t) = target {
                        stopped_at.insert(t, (i, quest, stage));
                    }
                }
            }
        }
        let mut out: Vec<(usize, u32, u32, u16)> = stopped_at
            .into_iter()
            .filter(|(t, (i, _, _))| last_set.get(t).map_or(true, |&l| l <= *i))
            .map(|(t, (i, by, s))| (i, t, by, s))
            .collect();
        out.sort_unstable();
        out.into_iter().map(|(_, t, by, s)| (t, by, s)).collect()
    }

    /// Whether the server's story holds this quest stopped: it has the quest's scripts, and the quest ran and stopped (or completed) and
    /// is not running. A joining game is not told such a quest's ledger stage (a game starts a quest that is not running for a server
    /// stage: Quests.cpp `RetryStarts`), nor its objectives (mq-run round 108).
    pub fn holds_stopped(&self, quest: u32) -> bool {
        self.model.bindings.contains_key(&quest) && self.model.quests.get(&quest).is_some_and(|q| !q.running && (q.stopped || q.completed))
    }

    /// A world encounter seeded running (a quest whose script is WEScript or extends it): the save's script instance held its pending
    /// stop (RegisterForUpdateGameTime(StopQuestPollingFrequencey), registeredForUpdate) and its CountOfLoadedAliases, which the seed
    /// does not carry; the server's count starts at 0 (no alias attached on the server yet). WEScript.RegisterForStopQuest is exactly
    /// what the script runs on every alias count change, so it is run here once: the quest stops a poll after the seed unless one of
    /// its aliases' cells loads first (the attach counts it in). Leg 1: WEJS21, WERoad07 and WE100 255 came only from a game's
    /// WEScript (round 32, the replay). Returns whether it ran.
    fn seed_encounter_stop(&mut self, quest: u32) -> bool {
        let Some(script) = self.encounter_script(quest) else { return false };
        self.vm.call(&mut self.model, crate::papyrus::vm::Handle::form(quest), &script, "RegisterForStopQuest", Vec::new());
        true
    }

    /// The quest's script that is WEScript or extends it (a world encounter), if any.
    fn encounter_script(&mut self, quest: u32) -> Option<String> {
        let scripts = self.model.bindings.get(&quest).map(|b| b.scripts.clone())?;
        let is_we = |vm: &mut Vm, name: &str| {
            let mut cur = name.to_string();
            for _ in 0..8 {
                if cur.eq_ignore_ascii_case("WEScript") {
                    return true;
                }
                match vm.get_script(&cur).map(|s| s.parent.clone()) {
                    Some(p) if !p.is_empty() => cur = p,
                    _ => return false,
                }
            }
            false
        };
        scripts.iter().find(|s| is_we(&mut self.vm, s)).cloned()
    }

    /// A world encounter (a quest with a WEScript) that the server's story is not running: one a game's own Story Manager started (a
    /// location change in that game, its aliases filled from that game's surroundings). mq-run round 46: leg 1's WE01 / WEJS24 starts.
    pub fn foreign_encounter(&mut self, quest: u32) -> bool {
        !self.model.quests.get(&quest).is_some_and(|q| q.running) && self.encounter_script(quest).is_some()
    }

    /// What the restored stages' fragments enabled and disabled (they ran in an earlier session; `restore` runs nothing): each
    /// `<property>.Enable()` / `.Disable()` on a quest-script property that is a reference, in the history's order, so a reference
    /// that starts disabled (MQ106's room trigger) is on again in a campaign resumed past the stage that enabled it.
    /// (mq-run round 97) The doors and locks the done stages' fragments left: each `<property>.Lock(<bool>, ..)` and
    /// `<property>.SetOpen(<bool>)` with a literal argument, in the fragments of every done stage of every quest (in stage order: a
    /// later stage's call wins), as (class, reference, value) with the state pipe's classes (`lock` 1 locked, `door` 1 open). A seed
    /// that starts a campaign past a stage never ran its fragment on this server, so with no fact the sim kept the export's state and
    /// each game its own save's: leg 9's MQ106 32 (QF_MQ106_00032926 Fragment_65: DelphineSecretDoor.Lock(False), both wardrobe doors
    /// SetOpen(True)) left the wardrobe 00093BCD unlocked and open in the host's save, locked in Bjorn's, open but its panel shut in
    /// Freya's, and locked for the inn's sim, so Delphine's MQ203DelphineRiverwoodSceneToSecretRoom stalled at (-693, 760) and MQ203
    /// 48 never came (batch-1129-0710/da7a2163). main.rs `seed_fragment_doors` ledgers these where the ledger has no fact.
    /// (mq-run round 154) Whether the story has given `actor` one or more of `item` (the scripts' AddItem/RemoveItem on it; simhost
    /// `sync_keys`: an NPC's door keys).
    pub fn holds_item(&self, actor: u32, item: u32) -> bool {
        self.model.refs.get(&actor).and_then(|r| r.items.get(&item)).is_some_and(|&n| n > 0)
    }

    /// (r885, 12-20) The stages of OTHER quests that the fragments of `done` stages set: each `<quest property>.SetStage(<int literal>)`
    /// in the straight-line start of a done stage's fragment (before its first jump: a call under a condition is not taken), the
    /// property a quest other than the fragment's own, the stage not done yet. A restore runs no fragment, so a seeded campaign past
    /// MQ102 150/160 lacked MQ103 8/10 (Fragment_115 / Fragment_45) and past MQ104 150 lacked MQ105 10 (Fragment_43), and a game's
    /// report of them was an exception (data/story-report-exceptions.txt). Only a fragment of a log entry with no conditions: whether a
    /// conditioned one ran depended on the quests' state when its stage was set, which a restore does not know (the leg replays' path
    /// seeds are not even in the games' order). In order, each once.
    pub fn done_stage_set_stages(&mut self, done: &[(u32, u16)]) -> Vec<(u32, u16)> {
        use crate::papyrus::pex::{Arg, Op};
        let mut out: Vec<(u32, u16)> = Vec::new();
        let mut seen: std::collections::BTreeSet<(u32, u16)> = std::collections::BTreeSet::new();
        for &(quest, stage) in done {
            if !seen.insert((quest, stage)) {
                continue;
            }
            let Some(b) = self.model.bindings.get(&quest) else { continue };
            let frags: Vec<(String, String)> = b.fragments.iter().filter(|f| f.stage == stage as i32).map(|f| (f.script.clone(), f.function.clone())).collect();
            for (script, function) in frags {
                // (only a log entry with no conditions: a conditioned one ran or not by the quests' state WHEN its stage was set, which
                // a restore cannot know. MQ102 110's Fragment_122 (MQ102A 50/55 while MQ102A 50 is not done: a catch-up) and 150/160's
                // Fragment_125 / 98 (MQ102A 40 / 200 on Hadvar's side) are conditioned; Fragment_115 / 45 (MQ103) and MQ104 150's
                // Fragment_43 (MQ105) are entry 0, unconditioned)
                let entry = self.model.fragment_entry.get(&(quest, function.to_lowercase())).copied();
                let conditioned = entry.and_then(|e| self.model.stage_entries.get(&(quest, stage as i32)).and_then(|v| v.get(e as usize))).is_some_and(|c| !c.is_empty());
                if conditioned {
                    continue;
                }
                let Some(sc) = self.vm.get_script(&script) else { continue };
                let Some(func) = sc.states.get("").and_then(|fns| fns.get(&function.to_lowercase())) else { continue };
                let code = func.code.clone();
                // (a debug skip start is not a story beat: a quest's stage 0/1 fragment, or one that sets stages on another quest more
                // than once (MQ203 1: MQ202 1..300; MQ102 1: MQ102A 1/10/80/100 and MQ102B 5), sets the chain a console start skips)
                let cross = code.iter().filter(|i| i.op == Op::CallMethod && i.args.len() >= 4 && i.args[0].s().eq_ignore_ascii_case("setstage") && !i.args[1].s().eq_ignore_ascii_case("self")).count();
                if stage <= 1 || cross > 1 {
                    continue;
                }
                for ins in &code {
                    if matches!(ins.op, Op::Jmp | Op::JmpT | Op::JmpF | Op::Return) {
                        break;
                    }
                    if ins.op != Op::CallMethod || ins.args.len() < 4 || !ins.args[0].s().eq_ignore_ascii_case("setstage") {
                        continue;
                    }
                    let Arg::Int(to) = ins.args[3] else { continue };
                    let var = ins.args[1].s().to_lowercase();
                    let Some(prop) = var.strip_prefix("::").and_then(|v| v.strip_suffix("_var")) else { continue };
                    let Some(target) = self.model.bindings.get(&quest).and_then(|b| b.props.get(&script.to_lowercase())).and_then(|p| p.get(prop)).map(|v| v.h.form) else { continue };
                    if target == 0 || target == quest || !(0..=u16::MAX as i32).contains(&to) || !self.model.bindings.contains_key(&target) {
                        continue;
                    }
                    let to = to as u16;
                    if !SEED_FRAGMENT_TARGETS.iter().any(|&(q, st)| st == to && self.name(target).eq_ignore_ascii_case(q)) {
                        continue; // (r889) only the stages the exception rows were written for
                    }
                    if self.is_done(target, to) || self.model.quests.get(&target).is_some_and(|q| q.stopped) || out.contains(&(target, to)) {
                        continue;
                    }
                    out.push((target, to));
                }
            }
        }
        out
    }

    pub fn done_stage_doors(&mut self) -> Vec<(&'static str, u32, i32)> {
        use crate::papyrus::pex::{Arg, Op};
        let mut quests: Vec<u32> = self.model.bindings.keys().copied().collect();
        quests.sort_unstable();
        let mut calls: Vec<(u32, i32, &'static str, u32, i32)> = Vec::new();
        for quest in quests {
            let Some(b) = self.model.bindings.get(&quest) else { continue };
            for f in &b.fragments {
                if f.stage < 0 || f.stage > u16::MAX as i32 || !self.is_done(quest, f.stage as u16) {
                    continue;
                }
                let Some(sc) = self.vm.get_script(&f.script) else { continue };
                let Some(func) = sc.states.get("").and_then(|fns| fns.get(&f.function.to_lowercase())) else { continue };
                for ins in &func.code {
                    if ins.op != Op::CallMethod || ins.args.len() < 4 {
                        continue;
                    }
                    let cls = match ins.args[0].s().to_lowercase().as_str() {
                        "lock" => "lock",
                        "setopen" => "door",
                        _ => continue,
                    };
                    let Arg::Bool(on) = ins.args[3] else { continue };
                    let var = ins.args[1].s().to_lowercase();
                    let Some(prop) = var.strip_prefix("::").and_then(|v| v.strip_suffix("_var")) else { continue };
                    let Some(v) = b.props.get(&f.script.to_lowercase()).and_then(|p| p.get(prop)) else { continue };
                    if v.h.form != 0 {
                        calls.push((quest, f.stage, cls, v.h.form, on as i32));
                    }
                }
            }
        }
        last_door_states(calls)
    }

    /// Two entries test the same quest variable against different literal choices. Only
    /// skip a sibling if we have the value and can positively identify the chosen entry.
    /// Other tests (time, location, stage etc.) need not hold any more on a later save.
    fn other_enable_choice(&mut self, quest: u32, stage: i32, function: &str) -> bool {
        let Some(&index) = self.model.fragment_entry.get(&(quest, function.to_lowercase())) else { return false };
        let Some(entries) = self.model.stage_entries.get(&(quest, stage)) else { return false };
        let Some([test]) = entries.get(index as usize).map(Vec::as_slice) else { return false };
        let choice = |c: &crate::papyrus::model::Condition| {
            c.func == 629 && c.p1 == quest && c.op == 0 && !c.or_next && c.global == 0 && !c.var.is_empty()
        };
        if !choice(test) {
            return false;
        }
        let Some((_, value)) = self.vm.quest_vars(quest).into_iter().find(|(name, _)| name == &test.var) else { return false };
        let sibling = entries.iter().any(|e| {
            matches!(e.as_slice(), [c] if choice(c) && c.var == test.var && c.value != test.value && c.value == value)
        });
        sibling && !self.model.fragment_runs(&mut self.vm, quest, stage, function)
    }

    /// The enable state the done stages left, read from the code that ran with them (the restore runs none of it). For each done
    /// stage in history order (later stages win, so a Disable after an Enable holds): every `Enable`/`Disable` (and `NoWait`) in its
    /// fragments. (mq-run round 209, `SK_RESTORE_ENABLES_ALIAS`, default on) the reference is followed as the fragment's own code
    /// names it: a property, an alias's reference (`GetRef`/`GetReference`/`GetActorRef`/`GetActorReference` on an alias property:
    /// the alias's fill as the restore has it), and a local or temp assigned or cast from either; and the stage's *setter*: a
    /// straight-line block (no jump in or out between) of a function of the quest's own scripts that does `SetStage(self, stage)` ran
    /// whole when that stage is done, so its enables count at that stage (MQ301Script `AdvanceDragonAttackScene(2)` enables Odahviing
    /// in the block that sets MQ301 150). `0`: properties of the stage's fragments only (before round 209).
    fn restore_enables(&mut self, history: &[(u32, u16)]) {
        use crate::papyrus::pex::{Instruction, Op};
        // (12-14, Codex) Keep only the chosen branch's enables on resume. The other
        // MQ101 250 fragment disables the player's own guide. Set 0 for legacy restores.
        let entries = std::env::var("SK_RESTORE_ENABLE_ENTRIES").map_or(true, |v| v != "0");
        let full = restore_enables_alias_on();
        for &(quest, stage) in history {
            let Some(b) = self.model.bindings.get(&quest) else { continue };
            let props = b.props.clone();
            let mut blocks: Vec<(String, String, Vec<Instruction>)> = Vec::new(); // (script, where, code)
            for f in b.fragments.iter().filter(|f| f.stage == stage as i32) {
                let Some(s) = self.vm.get_script(&f.script) else { continue };
                let Some(code) = s.states.get("").and_then(|fns| fns.get(&f.function.to_lowercase())).map(|g| g.code.clone()) else { continue };
                blocks.push((f.script.clone(), f.function.clone(), code));
            }
            if entries {
                blocks.retain(|(_, function, _)| !self.other_enable_choice(quest, stage as i32, function));
            }
            if full {
                let mut own: Vec<String> = props.keys().cloned().collect();
                own.sort();
                for script in own {
                    let Some(s) = self.vm.get_script(&script) else { continue };
                    let fns: Vec<(String, Vec<Instruction>)> = s
                        .states
                        .values()
                        .flat_map(|fns| fns.iter())
                        .filter(|(n, g)| !g.is_native && !n.starts_with("fragment_"))
                        .map(|(n, g)| (n.clone(), g.code.clone()))
                        .collect();
                    for (name, code) in fns {
                        for (k, ins) in code.iter().enumerate() {
                            let sets = ins.op == Op::CallMethod
                                && ins.args.len() >= 4
                                && ins.args[0].s().eq_ignore_ascii_case("setstage")
                                && ins.args[1].s().eq_ignore_ascii_case("self")
                                && matches!(ins.args.last(), Some(crate::papyrus::pex::Arg::Int(n)) if *n == stage as i32);
                            if !sets {
                                continue;
                            }
                            let is_jump = |i: &Instruction| matches!(i.op, Op::Jmp | Op::JmpT | Op::JmpF | Op::Return);
                            let from = code[..k].iter().rposition(is_jump).map_or(0, |j| j + 1);
                            let to = code[k..].iter().position(is_jump).map_or(code.len(), |j| k + j);
                            // (a jump landing inside the block would make its start conditional: such a block is not taken)
                            let lands_inside = code.iter().enumerate().any(|(j, i)| {
                                matches!(i.op, Op::Jmp | Op::JmpT | Op::JmpF) && {
                                    let off = i.args.last().map_or(0, |a| a.i());
                                    let t = j as i64 + off as i64;
                                    t > from as i64 && t <= k as i64
                                }
                            });
                            if !lands_inside {
                                blocks.push((script.clone(), format!("{name} (sets {stage})"), code[from..to].to_vec()));
                            }
                        }
                    }
                }
            }
            for (script, place, code) in blocks {
                let sp = props.get(&script.to_lowercase()).cloned().unwrap_or_default();
                let mut held: BTreeMap<String, u32> = BTreeMap::new(); // a local/temp -> the reference it holds
                let prop_ref = |var: &str| -> Option<crate::papyrus::vm::Handle> {
                    let p = var.strip_prefix("::").and_then(|v| v.strip_suffix("_var"))?;
                    sp.get(p).map(|v| v.h)
                };
                for ins in &code {
                    let a = |i: usize| ins.args.get(i).map(|x| x.s().to_lowercase()).unwrap_or_default();
                    match ins.op {
                        Op::Assign | Op::Cast if full => {
                            let src = a(1);
                            let r = held.get(&src).copied().or_else(|| prop_ref(&src).filter(|h| h.alias < 0).map(|h| h.form)).unwrap_or(0);
                            held.insert(a(0), r);
                        }
                        Op::CallMethod if ins.args.len() >= 3 => {
                            let method = a(0);
                            if full && matches!(method.as_str(), "getref" | "getreference" | "getactorref" | "getactorreference") {
                                // (the alias's holder as the live GetRef finds it: filled on first ask, on a running quest)
                                let fill = match prop_ref(&a(1)).filter(|h| h.alias >= 0) {
                                    Some(h) if self.model.quests.get(&h.form).is_some_and(|q| q.running) => self.model.fill_pub(h.form, h.alias),
                                    _ => 0,
                                };
                                held.insert(a(2), fill);
                                continue;
                            }
                            // (build 420, `SK_RESTORE_ALIAS_HELPERS`) ReferenceAlias's own helpers: `TryToEnable` / `TryToDisable` and their
                            // NoWait forms are `GetReference().Enable()` / `.Disable()` (referencealias.pex), called on the alias itself
                            let helper = full && restore_alias_helpers_on() && matches!(method.as_str(), "trytoenable" | "trytoenablenowait" | "trytodisable" | "trytodisablenowait");
                            let on = match method.as_str() {
                                "enable" | "enablenowait" => true,
                                "disable" | "disablenowait" => false,
                                _ if helper => method.starts_with("trytoenable"),
                                // (round 214) a call into the reference's own script that leaves it to disable itself on unload
                                _ if full && restore_unload_disable_on() => {
                                    let var = a(1);
                                    let form = match prop_ref(&var) {
                                        Some(h) if h.alias < 0 => h.form,
                                        _ => held.get(&var).copied().unwrap_or(0),
                                    };
                                    if form != 0 && self.model.refs.get(&form).is_some_and(|r| r.enabled) {
                                        if let Some(state) = self.disables_on_unload(form, &method) {
                                            let s = self.model.refs.entry(form).or_default();
                                            (s.enabled, s.switched) = (false, true);
                                            self.model.follow_enable_parent(form, false, false);
                                            println!(
                                                "story: restore: {form:08X} disabled ({} {stage}'s {place} calls {method}: its script's state '{state}' disables it on unload)",
                                                self.name(quest)
                                            );
                                        }
                                    }
                                    continue;
                                }
                                _ => continue,
                            };
                            let var = a(1);
                            let form = match prop_ref(&var) {
                                // (the helper's alias: its holder as the live GetReference finds it, on a running quest)
                                Some(h) if helper => match h.alias >= 0 && self.model.quests.get(&h.form).is_some_and(|q| q.running) {
                                    true => self.model.fill_pub(h.form, h.alias),
                                    false => 0,
                                },
                                _ if helper => 0,
                                Some(h) if h.alias < 0 => h.form,
                                _ if full => held.get(&var).copied().unwrap_or(0),
                                _ => 0,
                            };
                            if form == 0 {
                                continue;
                            }

                            let was = self.model.refs.get(&form).map(|r| r.enabled);
                            let s = self.model.refs.entry(form).or_default();
                            (s.enabled, s.switched) = (on, true);
                            self.model.follow_enable_parent(form, on, false); // (state only, as the restore: the games' saves have theirs)
                            if full && was != Some(on) {
                                println!(
                                    "story: restore: {form:08X} {} ({} {stage}'s {place})",
                                    if on { "enabled" } else { "disabled" },
                                    self.name(quest)
                                );
                            }
                        }
                        _ => {}
                    }
                }
            }
        }
    }

    /// (mq-run round 214) A done stage's call `<ref>.<method>()` into a function of the reference's own script (its base's and its
    /// own, as the VM binds them) that sends it, through `GotoState(self, ..)` in that function and then in the event handlers of
    /// the states it reaches, to a state whose `OnUnload` does `Disable(self)`/`DisableNoWait(self)`: the state that disables it.
    /// The engine runs that chain live (FXGreybeardShoutScript `GoAway`: state "goingaway", the "Away" animation's End event goes
    /// to "done", whose OnUnload disables the word glow); a restore is a later session, every cell loaded anew, so the reference's
    /// last unload has run. MQ105 70's Fragment_25 `GoAway`s Einarth's word glow 000B604D that 60's Fragment_24 enabled.
    fn disables_on_unload(&mut self, form: u32, method: &str) -> Option<String> {
        use crate::papyrus::pex::{Instruction, Op};
        use crate::papyrus::vm::World;
        let scripts = self.model.scripts_on(crate::papyrus::vm::Handle::form(form));
        let goto = |code: &[Instruction]| -> Vec<String> {
            code.iter()
                .filter(|i| i.op == Op::CallMethod && i.args.len() >= 4 && i.args[0].s().eq_ignore_ascii_case("gotostate") && i.args[1].s().eq_ignore_ascii_case("self"))
                .map(|i| i.args[3].s().to_lowercase())
                .filter(|s| !s.is_empty())
                .collect()
        };
        let disables_self = |code: &[Instruction]| {
            code.iter().any(|i| {
                i.op == Op::CallMethod
                    && i.args.len() >= 2
                    && matches!(i.args[0].s().to_lowercase().as_str(), "disable" | "disablenowait")
                    && i.args[1].s().eq_ignore_ascii_case("self")
            })
        };
        for name in scripts {
            let Some(sc) = self.vm.get_script(&name) else { continue };
            let state_of = |st: &str| sc.states.iter().find(|(k, _)| k.eq_ignore_ascii_case(st)).map(|(_, v)| v);
            let Some(f) = state_of("").and_then(|fns| fns.iter().find(|(n, _)| n.eq_ignore_ascii_case(method)).map(|(_, f)| f.clone())) else { continue };
            let mut todo = goto(&f.code);
            let mut seen: Vec<String> = Vec::new();
            while let Some(st) = todo.pop() {
                if seen.contains(&st) || seen.len() > 8 {
                    continue;
                }
                seen.push(st.clone());
                let Some(fns) = state_of(&st) else { continue };
                for (n, g) in fns {
                    if n.eq_ignore_ascii_case("onunload") {
                        if disables_self(&g.code) {
                            return Some(st);
                        }
                    } else if n.to_lowercase().starts_with("on") {
                        todo.extend(goto(&g.code)); // an event handler of the state (the engine sends the event)
                    }
                }
            }
        }
        None
    }

    /// The scenes the restored quests' done stages started and no later done stage stopped (they ran in an earlier session, or in the
    /// seed's games; `restore` runs nothing): each `<property>.Start()` / `.ForceStart()` on a quest-script property that is a scene, in
    /// the fragments of the quest's done stages up to the one it is at now (in stage order), less the ones a later done stage's
    /// fragment `.Stop()`s, plays again on the server from its start. A scene whose own fragments set a stage of the quest already done
    /// has played that far and is left alone (scenes.rs `stages_set`). mq-run round 20: the m9f-cave seed's ledger has MQ104 at 10,
    /// whose Fragment_9 starts MQ104IntroScene 00058F93 (its phases set 12, 13 and 15): it played in the seed's games only, and 15 was
    /// first set by a game's report. Round 21 (leg 2, batch-1123-0548): mqrun-01-mq102's ledger has MQ103 at 15 with 10 done; 10's
    /// Fragment_69 starts MQ103IntroScene 000D50F6 (its end sets 20 and 60), which a current-stage-only rule missed, and MQ103 20 was
    /// first set by a game's report. A rule of this server's (not the engine's: a save keeps a scene's phase; the ledger does not), so
    /// the scene's lines already said are said again. Returns the scenes started.
    fn restore_scenes(&mut self, reread: &[(u32, u32, i32, bool)]) -> (Vec<u32>, Vec<(u32, u32, i32)>) {
        use crate::papyrus::pex::Op;
        let mut started = Vec::new();
        let mut owed = Vec::new(); // (the scene, its quest, the stage whose fragment stopped it)
        if self.scenes.is_none() {
            return (started, owed);
        }
        let current: Vec<(u32, i32, std::collections::BTreeSet<i32>)> = self
            .model
            .quests
            .iter()
            .filter(|(_, q)| q.running)
            .map(|(&f, q)| (f, q.stage, q.done.iter().copied().filter(|&d| d <= q.stage).chain(std::iter::once(q.stage)).collect()))
            .collect();
        for (quest, stage, done) in current {
            let Some(b) = self.model.bindings.get(&quest) else { continue };
            let props = b.props.clone();
            let frags: Vec<(i32, String, String)> =
                done.iter().flat_map(|&at| b.fragments.iter().filter(move |f| f.stage == at).map(move |f| (at, f.script.clone(), f.function.clone()))).collect();
            let mut want: Vec<(u32, i32)> = Vec::new(); // (the scene, the stage whose fragment started it), in stage order
            let mut stopped: Vec<(u32, i32)> = Vec::new(); // (round 167) (the scene, the stage whose fragment stopped it)
            for (at, script, function) in frags {
                // (mq-run round 243) only a fragment the engine ran: its log entry's conditions pass (MQ101 500's Fragment_154 starts
                // Ralof's KeepScene5B on FactionPath 2 only). SK_RESTORE_SCENE_ENTRIES=0: every fragment of a done stage, as before.
                if restore_scene_entries_on() && !self.model.fragment_runs(&mut self.vm, quest, at, &function) {
                    continue;
                }
                let Some(sc) = self.vm.get_script(&script) else { continue };
                let Some(f) = sc.states.get("").and_then(|fns| fns.get(&function.to_lowercase())).cloned() else { continue };
                for ins in &f.code {
                    if ins.op != Op::CallMethod || ins.args.len() < 2 {
                        continue;
                    }
                    let method = ins.args[0].s().to_lowercase();
                    let var = ins.args[1].s().to_lowercase();
                    let Some(prop) = var.strip_prefix("::").and_then(|v| v.strip_suffix("_var")) else { continue };
                    let Some(v) = props.get(&script.to_lowercase()).and_then(|p| p.get(prop)) else { continue };
                    let form = v.h.form;
                    match method.as_str() {
                        "start" | "forcestart" if form != 0 && !want.iter().any(|w| w.0 == form) => want.push((form, at)),
                        "stop" => {
                            if want.iter().any(|w| w.0 == form && w.1 < at) {
                                stopped.push((form, at));
                            }
                            want.retain(|w| w.0 != form)
                        }
                        _ => {}
                    }
                }
            }
            // (mq-run round 298) the scenes the re-read fragments started through their quest's own functions (MQ301 120's Fragment_12
            // -> StartDragonAttackScene -> AdvanceDragonAttackScene(1) -> MQ301DragonAttackScene.Start), which the static read above
            // (a fragment's own Start calls) cannot see; one a later re-read stopped is not wanted. Same rules below as the others.
            for &(form, _, at, start) in reread.iter().filter(|r| r.1 == quest) {
                if start {
                    if !want.iter().any(|w| w.0 == form) {
                        want.push((form, at));
                    }
                } else {
                    want.retain(|w| w.0 != form);
                }
            }
            want.sort_by_key(|w| w.1);
            // (round 167) a scene stopped by a done stage after an earlier done stage started it: its end fragment is owed when every
            // stage the scene sets that is not done is past the quest's current stage (the stop's own stages, not a branch skipped)
            for (form, at) in stopped {
                let sets = self.scenes.as_ref().unwrap().stages_set(form, &mut self.vm);
                let left: Vec<i32> = sets.iter().copied().filter(|s| !done.contains(s)).collect();
                if !left.is_empty() && left.iter().all(|&s| s > stage) && !owed.iter().any(|o: &(u32, u32, i32)| o.0 == form) {
                    owed.push((form, quest, at));
                }
            }
            // (mq-run round 243) the scenes of later done stages that played (a stage they set is done): an earlier scene that casts
            // one of their aliases had let that actor go before they began (the engine's start test, docs/re/AI.md 16: an actor in a
            // playing scene keeps another from beginning), so it ended in the games' history and is not played again. MQ101's
            // KeepIntroSceneA 00020167 (250's, Hadvar alias 1; 270 never set on his path) and KeepScene2A 00026358 (300's, set 320):
            // played again, it held Hadvar and KeepScene5A (500's) never began. SK_RESTORE_SCENE_SUPERSEDED=0: off, as before.
            let played: Vec<(u32, i32, Vec<i32>)> = if restore_scene_superseded_on() {
                let mut v = Vec::new();
                for &(form, at) in &want {
                    let sets = self.scenes.as_ref().unwrap().stages_set(form, &mut self.vm);
                    if !sets.is_empty() && sets.iter().any(|s| done.contains(s)) {
                        v.push((form, at, self.scenes.as_ref().unwrap().cast_aliases(form)));
                    }
                }
                v
            } else {
                Vec::new()
            };
            for (form, at) in want {
                // (an actor, not the player: the player's alias is in many scenes and never keeps one from beginning)
                let cast: Vec<i32> = self.scenes.as_ref().unwrap().cast_aliases(form).into_iter().filter(|&a| {
                    let fill = self.alias_fill(quest, a).unwrap_or_else(|| self.start_fill(quest, a));
                    fill != 0 && fill != crate::papyrus::model::PLAYER_REF
                }).collect();
                if let Some(l) = played.iter().find(|l| l.1 > at && l.0 != form && l.2.iter().any(|a| cast.contains(a))) {
                    println!("story: restore: scene {form:08X} ({} {at}'s) not again: {:08X} ({}'s, a stage it sets done) began after it with a shared actor", self.name(quest), l.0, l.1);
                    continue;
                }
                let sets = self.scenes.as_ref().unwrap().stages_set(form, &mut self.vm);
                // (what it leads on to: a scene of the current stage plays unless every stage it sets is done; one an earlier stage
                // started plays only if it still sets a stage not done, so a scene that finished, or that only talks, is left alone)
                let left = sets.iter().any(|s| !done.contains(s));
                if (at == stage && !sets.is_empty() && !left) || (at != stage && !left) {
                    println!("story: restore: scene {form:08X} ({} {at}'s) not again: the stages it sets {sets:?} are done", self.name(quest));
                    continue;
                }
                let sc = self.scenes.as_mut().unwrap();
                if !sc.is_playing(form) && sc.start(form) {
                    println!("story: restore: scene {form:08X} plays again ({} {at}'s fragment starts it, the quest at {stage}; the seed's or the last session's games had it)", self.name(quest));
                    started.push(form);
                    self.restored_scene_at.push((form, quest, at)); // (bench restore-replays)
                    // (r779) SK_RESTORE_SCENE_PLAYED: the fragments it had run before the save are not run again (scenes.rs `played_point`)
                    if restore_scene_played_on() {
                        let own = self.scenes.as_ref().unwrap().quest_of(form).filter(|&q| q != 0 && q != quest);
                        let done_own: std::collections::BTreeSet<i32> = match own {
                            Some(q) => self.model.quests.get(&q).map(|x| x.done.iter().copied().collect()).unwrap_or_default(),
                            None => done.clone(),
                        };
                        if let Some((to, read)) = self.scenes.as_ref().unwrap().played_point(form, &done_own, &mut self.vm) {
                            self.scenes.as_mut().unwrap().skip_played(form, to);
                            let upto = match to {
                                (-1, _) => "its begin fragment".to_string(),
                                (p, e) if p < i32::MAX => format!("phase {p}'s {} fragment", if e == 1 { "end" } else { "start" }),
                                _ => "its end fragment".to_string(),
                            };
                            println!("story: restore: scene {form:08X}: its fragments up to {upto} are not run again (the stages they set {read:?} are done: played before the save; SK_RESTORE_SCENE_PLAYED, r779)");
                        }
                    }
                }
            }
            // (mq-run round 288) a Begin on Quest Start scene flagged Stop Quest on End (scenes.rs BEGIN_ON_QUEST_START /
            // STOP_QUEST_ON_END): the quest's start began it and its end stops the quest, so a quest that still runs is one whose
            // scene has not ended. The games' saves keep it playing; the server's restore had dropped it (quests_started is cleared:
            // no quest-start event). Leg 12 (batch-1203-1207/3f9f8263): the checkpoint's ledger had MQHighHrothgarTraining1 at 10
            // (#1's report, before round 222), Bjorn's engine played its saved MQHighHrothgarTraining1Scene 0010C04A (flags 0x13) to
            // its end, and its Shut Down stage 300 came by his report. It plays again from its start (the ledger keeps no phase).
            if restore_start_scenes_on() && !done.contains(&self.model.shutdown_stage.get(&quest).copied().unwrap_or(i32::MIN)) {
                let qname = self.name(quest);
                let sc = self.scenes.as_mut().unwrap();
                for form in sc.begin_on_start(quest) {
                    if sc.flags_of(form) & crate::papyrus::scenes::STOP_QUEST_ON_END != 0 && !sc.is_playing(form) && sc.start(form) {
                        println!("story: restore: scene {form:08X} plays again (Begin on Quest Start, its end stops {qname}: the quest still runs at {stage})");
                        started.push(form);
                    }
                }
            }
        }
        if let Some(sc) = self.scenes.as_mut() {
            sc.take_trace();
        }
        (started, owed)
    }

    /// A story NPC placed by the server the way a script would (the gym's `enable` / `moveto` fixture lines, gymfixture.rs): its record
    /// enabled, and `ObjectReference.Enable` / `ObjectReference.MoveTo <to>` as the story's own commands, routed to every game (world state
    /// and placement), which hold them until they have the reference. MQ204 95 (Fragment_59) enables Paarthurnax; his perch is his linked
    /// reference: a gym scene that starts at 135 skipped both.
    pub fn place(&mut self, form: u32, enable: bool, to: Option<u32>, now: f64) -> Outcome {
        self.vm.clock().set(now);
        let unbound = self.vm.stats.unbound;
        if enable {
            let s = self.model.refs.entry(form).or_default();
            (s.enabled, s.switched) = (true, true);
            self.model.events.push(format!("enable {form:08X}"));
            self.model.commands.push(Command { native: "ObjectReference.Enable".into(), target: form, alias: -1, args: vec![Value::boolean(false)], root: Default::default() });
            self.model.follow_enable_parent(form, true, true);
        }
        if let Some(to) = to {
            // (r659) and where the server has it, as a script's MoveTo does (natives.rs, mq-run round 93, `moveto_places`): the gym's
            // `moveto 0001A67F 0001B1F1` (region-ext-mq104-irileth-walk, batch-1212-0117) put Irileth at Whiterun's gate in every game
            // while the server's model kept her in Dragonsreach, and its walk to the fort ran from there
            if self.model.moveto_places && form != PLAYER_REF && to != form {
                if let Some((space, pos)) = self.model.ref_place(to) {
                    if self.model.place_in(form, space, pos) {
                        self.model.events.push(format!("place {form:08X} at {to:08X} ({:.0}, {:.0}, {:.0}) in {space:08X}: the server's MoveTo", pos[0], pos[1], pos[2]));
                    }
                }
            }
            self.model.events.push(format!("cmd MoveTo {form:08X} {to:08X}"));
            let at = Value::obj(crate::papyrus::vm::Handle::form(to), "ObjectReference");
            let args = vec![at, Value::float(0.0), Value::float(0.0), Value::float(0.0), Value::boolean(true)];
            self.model.commands.push(Command { native: "ObjectReference.MoveTo".into(), target: form, alias: -1, args, root: Default::default() });
        }
        self.collect(unbound, None)
    }

    /// (r875, norun.rs `SK_KEPT_DISABLED_PUSH`) The server's disable of `form` said again to the games (a game reported it enabled while
    /// the server's story has it disabled): the command only; the record already has it off.
    pub fn push_disable(&mut self, form: u32, now: f64) -> Outcome {
        self.vm.clock().set(now);
        let unbound = self.vm.stats.unbound;
        self.model.events.push(format!("disable {form:08X} (the server's state said again to a game that reported it enabled)"));
        self.model.commands.push(Command { native: "ObjectReference.Disable".into(), target: form, alias: -1, args: vec![Value::boolean(false)], root: Default::default() });
        self.collect(unbound, None)
    }

    /// An item added to the player by the server the way a script's `Game.GetPlayer().AddItem(item, n, true)` would (the gym's `give`
    /// fixture line, gymfixture.rs): the record counts it on the player (GetItemCount in the server's scripts), and the command goes
    /// to the games (Route::Everyone: each game's own player; the caller narrows it to the host for a one-copy quest item). mq-run
    /// round 76, leg 11: the seed qMQ204ayy's stage walk set MQ205 10 and 100 together (MQ204's Fragment_64), so nobody took the
    /// Elder Scroll 0002D513 from Blackreach; no save holds it and MQ206 20 is its read at the Time-Wound (ElderScrollScript.OnEquipped).
    pub fn give(&mut self, item: u32, count: i32, now: f64) -> Outcome {
        self.vm.clock().set(now);
        let unbound = self.vm.stats.unbound;
        let have = self.model.refs.entry(PLAYER_REF).or_default().items.entry(item).or_insert(0);
        *have = have.saturating_add(count);
        self.model.events.push(format!("additem {PLAYER_REF:08X} {item:08X} x{count}"));
        let it = Value::obj(crate::papyrus::vm::Handle::form(item), "Form");
        self.model.commands.push(Command { native: "ObjectReference.AddItem".into(), target: PLAYER_REF, alias: -1, args: vec![it, Value::int(count), Value::boolean(true)], root: Default::default() });
        self.collect(unbound, None)
    }

    /// The party's quest item record (questitems.rs: every member holds a copy) as the count on the story's player: 1 held (at least
    /// one, never one per copy), 0 spent. So a GetItemCount condition or a script's check is true for the party once (mq-run round 107).
    pub fn set_party_item(&mut self, item: u32, n: i32) {
        let items = &mut self.model.refs.entry(PLAYER_REF).or_default().items;
        if n <= 0 {
            items.remove(&item);
        } else {
            let have = items.entry(item).or_insert(0);
            *have = (*have).max(1);
        }
    }

    /// An item taken from the player by the server the way a script's `Game.GetPlayer().RemoveItem(item, n)` would (the gym's `take`
    /// fixture line: a hand-in): the record's count, and the command to every game (Route::Everyone).
    pub fn take(&mut self, item: u32, count: i32, now: f64) -> Outcome {
        self.vm.clock().set(now);
        let unbound = self.vm.stats.unbound;
        let items = &mut self.model.refs.entry(PLAYER_REF).or_default().items;
        let left = items.get(&item).copied().unwrap_or(0).saturating_sub(count);
        if left > 0 {
            items.insert(item, left);
        } else {
            items.remove(&item);
        }
        self.model.events.push(format!("removeitem {PLAYER_REF:08X} {item:08X} x{count}"));
        let it = Value::obj(crate::papyrus::vm::Handle::form(item), "Form");
        self.model.commands.push(Command { native: "ObjectReference.RemoveItem".into(), target: PLAYER_REF, alias: -1, args: vec![it, Value::int(count), Value::boolean(true), Value::none()], root: Default::default() });
        self.collect(unbound, None)
    }

    /// How many of `item` the server's record has on the player (its scripts' GetItemCount).
    pub fn player_items(&self, item: u32) -> i32 {
        self.model.refs.get(&PLAYER_REF).and_then(|r| r.items.get(&item).copied()).unwrap_or(0)
    }

    /// A reference disabled by the server the way a script would (the gym's `disable` fixture line, gymfixture.rs): its record
    /// disabled, and `ObjectReference.Disable` as the story's own command to every game. crime-safe: clutter on the stairs' head the
    /// bots climbed onto and pushed at 150 s; a console Disable in each game held in none (as stall-mq204-135-talk's console enable).
    pub fn unplace(&mut self, form: u32, now: f64) -> Outcome {
        self.vm.clock().set(now);
        let unbound = self.vm.stats.unbound;
        let s = self.model.refs.entry(form).or_default();
        (s.enabled, s.switched) = (false, true);
        self.model.events.push(format!("disable {form:08X}"));
        self.model.commands.push(Command { native: "ObjectReference.Disable".into(), target: form, alias: -1, args: vec![Value::boolean(false)], root: Default::default() });
        self.model.follow_enable_parent(form, false, true);
        self.collect(unbound, None)
    }

    /// Runs an accepted stage change. A stage that has already run here does nothing (the authority's
    /// game also reports the stages its scripts set, until clients stop running their own copy).
    pub fn set_stage(&mut self, quest: u32, stage: u16, now: f64) -> Outcome {
        if !self.model.bindings.contains_key(&quest) {
            return Outcome::default();
        }
        self.vm.clock().set(now);
        let unbound = self.vm.stats.unbound;
        let ran = self.model.set_stage(&mut self.vm, quest, stage as i32);
        let mut out = self.collect(unbound, Some((quest, stage)));
        if ran {
            self.seeded_running.remove(&quest); // (round 150: a stage the server ran makes a seeded quest the server's)
            self.stages_run += 1;
        } else {
            out.events.clear();
            out.calls.clear();
        }
        out
    }

    /// The quest's current stage here (the server's scripts' GetStage).
    pub fn stage_of(&self, quest: u32) -> Option<u16> {
        self.model.quests.get(&quest).filter(|q| q.running).map(|q| q.stage as u16)
    }

    /// (r949) Did the scripts set this stage with its outcome still to come (its `stage` line waits in the model for the next `collect`)?
    pub fn stage_owed(&self, quest: u32, stage: u16) -> bool {
        self.model.events.iter().filter_map(|e| e.strip_prefix("stage ")).any(|rest| {
            let mut it = rest.split(' ');
            let (Some(q), Some(s)) = (it.next(), it.next().and_then(|s| s.parse::<u16>().ok())) else { return false };
            s == stage && self.forms.get(q).copied().or_else(|| u32::from_str_radix(q, 16).ok()) == Some(quest)
        })
    }

    /// The quests an outcome's timeline touched (a stage set, a quest started or made active, an objective changed),
    /// with the one the stage was asked for: their objective display is what every game must show.
    pub fn quests_touched(&self, asked: Option<(u32, u16)>, events: &[String]) -> Vec<u32> {
        let mut out: Vec<u32> = asked.map(|(q, _)| q).into_iter().collect();
        for e in events {
            let rest = ["stage ", "start ", "active ", "objective ", "objectives "].iter().find_map(|p| e.strip_prefix(p));
            let Some(name) = rest.and_then(|r| r.split(' ').next()) else { continue };
            let quest = self.forms.get(name).copied().or_else(|| u32::from_str_radix(name, 16).ok());
            if let Some(q) = quest.filter(|q| self.model.bindings.contains_key(q) && !out.contains(q)) {
                out.push(q);
            }
        }
        out
    }

    /// The quest's objectives as the server has them, as the command every game applies (idempotent: it only
    /// displays and completes what isn't yet): "ShieldKin.SyncObjectives" on the quest with three lists of
    /// objective indices, comma-separated: displayed, completed, failed. None if the server has recorded none.
    pub fn objective_call(&self, quest: u32) -> Option<Call> {
        let o = &self.model.quests.get(&quest)?.objectives;
        if o.is_empty() {
            return None;
        }
        let list = |state: &str| o.iter().filter(|(_, s)| s.as_str() == state).map(|(i, _)| i.to_string()).collect::<Vec<_>>().join(",");
        Some(Call {
            native: "ShieldKin.SyncObjectives".into(),
            target: quest,
            alias: -1,
            args: vec![CmdArg::Str(list("displayed")), CmdArg::Str(list("completed")), CmdArg::Str(list("failed"))],
            route: Route::Everyone,
            root: Default::default(),
        })
    }

    /// The ledger line (without its newline) that keeps a quest's objective display across a server restart, a
    /// line kind of its own beside the stage lines: `objectives <quest> d=<displayed> c=<completed> f=<failed>`
    /// (comma-separated indices; the last line per quest is the record).
    pub fn objective_record(&self, quest: u32) -> Option<String> {
        let o = &self.model.quests.get(&quest)?.objectives;
        if o.is_empty() {
            return None;
        }
        let list = |state: &str| o.iter().filter(|(_, s)| s.as_str() == state).map(|(i, _)| i.to_string()).collect::<Vec<_>>().join(",");
        Some(format!("objectives {quest:08X} d={} c={} f={}", list("displayed"), list("completed"), list("failed")))
    }

    /// The story authority's game reports the objective states it actually shows (its quest scripts ran there, where
    /// the server's VM did not): merged into the server's record, which every game is then told. Only ever forward
    /// (dormant -> displayed -> completed or failed): a report never takes a state back, and a stale one changes
    /// nothing. Returns whether the record changed.
    pub fn report_objectives(&mut self, quest: u32, reported: &[(i32, &str)]) -> bool {
        let rank = |s: &str| match s {
            "displayed" => 1,
            "completed" | "failed" => 2,
            _ => 0,
        };
        let o = &mut self.model.quests.entry(quest).or_default().objectives;
        let mut changed = false;
        for &(i, state) in reported {
            if rank(state) > o.get(&i).map_or(0, |s| rank(s)) {
                o.insert(i, state.to_string());
                changed = true;
            }
        }
        changed
    }

    /// Resuming a campaign: the objective display the ledger recorded (see `parse_objective_record`).
    pub fn restore_objectives(&mut self, records: &[(u32, Vec<(i32, &'static str)>)]) {
        for (quest, objectives) in records {
            // (a quest the authority's game reported needs no script binding here)
            let o = &mut self.model.quests.entry(*quest).or_default().objectives;
            *o = objectives.iter().map(|&(i, s)| (i, s.to_string())).collect();
        }
    }

    /// (r787, 12-17; main.rs behind savefile.rs `seed_objectives_on`) A seeded start: the start saves' objective display
    /// (savefile.rs `objectives_from_dir`: each running quest's journal, the compass every game showed after loading its save), merged
    /// forward into the record as a report is (`report_objectives`: never a state taken back); main.rs restores the ledger's own records
    /// after it, which replace a quest's whole record (the ledger wins where it has the quest). The quests whose record it changed.
    pub fn seed_objectives(&mut self, saved: &BTreeMap<u32, Vec<(i32, &'static str)>>) -> Vec<u32> {
        saved.iter().filter(|(&q, states)| self.report_objectives(q, states)).map(|(&q, _)| q).collect()
    }

    /// Every quest's objective display (a late joiner's snapshot), less the quests the server holds stopped (`holds_stopped`, mq-run
    /// round 108: the games' saves have their journal; a game that runs one shows what the server's record says, a stale display).
    pub fn objective_calls(&self) -> Vec<Call> {
        self.objective_calls_with(true)
    }

    /// `objective_calls`; `skip_stopped` false: every quest's, as before round 108 (main.rs SK_STORY_JOIN_STOPPED=1).
    pub fn objective_calls_with(&self, skip_stopped: bool) -> Vec<Call> {
        self.model.quests.keys().filter(|&&q| !(skip_stopped && self.holds_stopped(q))).filter_map(|&q| self.objective_call(q)).collect()
    }

    /// (r1125, main.rs `tell_story`) The people the story's scripts put in the aliases of the quests that show an objective, as calls that
    /// fill an EMPTY alias only (`ReferenceAlias.ForceRefIfEmpty`: nothing where the game's alias holds somebody). A `ForceRefTo` is
    /// told to the games that are here when it runs; a game that joins, or loads a save, without it draws no marker on that person and
    /// has no name for the objective's `<Alias=...>` text. Whole leg 01 (batch-1229-0947/4ba9c825): MQ102's objective 10 "Talk to
    /// <Alias=RiverwoodFriend> in Riverwood", alias 3 = Alvor 00013482 here and in the host's game, empty in Freya's and Bjorn's.
    /// Left out: what a game's own engine fills when the quest starts (the plugin's forced or unique-actor fill), the player, things and
    /// places (a quest item's alias is each player's own copy, Coop.cpp), and the created (no game has the server's form of them:
    /// `ShieldKin.ServerHolds`), and the disabled and the dead.
    pub fn alias_fill_calls(&self, skip_stopped: bool) -> Vec<Call> {
        let mut out = Vec::new();
        for (&quest, q) in &self.model.quests {
            if !q.running || (skip_stopped && self.holds_stopped(quest)) || !q.objectives.values().any(|s| s == "displayed") {
                continue;
            }
            let own = self.model.bindings.get(&quest);
            for (&alias, &r) in &q.fills {
                if alias < 0 || r == 0 || r == PLAYER_REF || r >= 0xFD00_0000 || !self.is_actor(r) || !self.ref_enabled(r) || self.is_dead(r) {
                    continue;
                }
                if own.is_some_and(|b| b.forced_refs.get(&alias) == Some(&r) || b.unique_actors.get(&alias) == Some(&self.model.base_of(r))) {
                    continue;
                }
                out.push(Call {
                    native: "ReferenceAlias.ForceRefIfEmpty".into(),
                    target: quest,
                    alias,
                    args: vec![CmdArg::Form(r, "ObjectReference".into())],
                    route: Route::Everyone,
                    root: Default::default(),
                });
            }
        }
        out
    }

    /// Advances script timers and waiting threads (Utility.Wait, RegisterForSingleUpdate) to `now`.
    pub fn tick(&mut self, now: f64) -> Outcome {
        self.tick_with(now, None)
    }

    /// `tick`, with the host's package runner for the scenes' package actions (simhost's brain).
    pub fn tick_with<'p>(&mut self, now: f64, mut packages: Option<&mut (dyn crate::papyrus::scenes::ScenePackages + 'p)>) -> Outcome {
        let unbound = self.vm.stats.unbound;
        self.vm.tick(&mut self.model, now);
        self.model.tick(&mut self.vm, now);
        crate::papyrus::host::los_tick(&mut self.model, &mut self.vm); // (the player's line of sight to a watched target: host.rs)
        crate::papyrus::host::anim_tick(&mut self.model, &mut self.vm); // (an idle the scripts played ended: its registered ...End events)
        crate::papyrus::host::npc_location_tick(&mut self.model, &mut self.vm); // (a quest alias's actor in another location: host.rs)
        // (mq-run round 163) the story's actor-on-actor fights: each blow due is OnHit on the struck actor, the other its aggressor (duels.rs)
        if crate::duels::on() && !self.duels.live.is_empty() {
            let gone: BTreeSet<u32> = self.duels.live.iter().flat_map(|d| [d.attacker, d.target]).filter(|&r| !self.ref_enabled(r) || self.is_dead(r)).collect();
            for (struck, by) in self.duels.due(now, |r| !gone.contains(&r)) {
                if self.duels.said.insert((struck, by)) {
                    println!("story: {by:08X} strikes {struck:08X} (the story's fight between them: OnHit; each {} s)", crate::duels::EVERY);
                }
                crate::papyrus::host::hit(&mut self.model, &mut self.vm, struck, by, 0);
            }
        }
        let last = self.scene_clock.replace(now).unwrap_or(now);
        if let Some(sc) = self.scenes.as_mut() {
            // the scene player runs at the sim's rate (54 frames a second), however often the story is ticked
            for _ in 0..(((now - last).max(0.0) * 54.0) as usize).min(108) {
                sc.update_with(&mut self.model, &mut self.vm, 1.0 / 54.0, packages.as_deref_mut());
            }
        }
        self.collect(unbound, None)
    }

    /// The players' base skills their game reported (18, DNAM order): GetBaseActorValue and the bribe read them as the player's. The
    /// start-game quests that read a skill (the trainers') join the running list once they are known.
    pub fn set_player_skills(&mut self, skills: [u8; 18]) {
        if self.model.player_skills == Some(skills) {
            return;
        }
        self.model.player_skills = Some(skills);
        if let Some(d) = self.dialogue.as_ref() {
            crate::papyrus::runtime::start_game_enabled(&mut self.model, d);
        }
    }

    /// Whether the server plays scenes (the scene export is loaded).
    pub fn plays_scenes(&self) -> bool {
        self.scenes.is_some()
    }

    /// Every (quest, stage) a scene's own fragments set with a literal (scenes.txt `S` lines, `Scenes::stages_set`): the stages a game
    /// never reports under `[Experimental] SceneFragsServer` (its SF_ fragments run on the server only). The leg replay's flag mode.
    pub fn scene_fragment_stages(&mut self) -> BTreeSet<(u32, u16)> {
        let Some(sc) = self.scenes.as_ref() else { return BTreeSet::new() };
        let text = sc.text();
        let mut out = BTreeSet::new();
        for l in text.lines().filter(|l| l.starts_with("S ")) {
            let mut w = l.split_whitespace().skip(1);
            let Some(form) = w.next().and_then(|f| u32::from_str_radix(f, 16).ok()) else { continue };
            let Some(quest) = l.split_whitespace().find_map(|x| x.strip_prefix("quest=")).and_then(|q| u32::from_str_radix(q, 16).ok()) else { continue };
            for s in sc.stages_set(form, &mut self.vm) {
                if let Ok(s) = u16::try_from(s) {
                    out.insert((quest, s));
                }
            }
        }
        out
    }

    /// (mq-run round 307) Every scene the server plays now: (scene, quest, phase), the games' `shieldkin.scene playing` (scenestream.rs).
    pub fn scenes_playing(&self) -> Vec<(u32, u32, i32)> {
        self.scenes.as_ref().map(|s| s.playing_phases()).unwrap_or_default()
    }

    /// (r941, the networked dialogue lab) The playing scenes as the runtime record keeps them (sk-papyrus `Scenes::record`).
    pub fn scenes_record(&self) -> Vec<String> {
        self.scenes.as_ref().map(|s| s.record()).unwrap_or_default()
    }

    /// (r941, the networked dialogue lab) Only the scenes of `record` play again, where it has them (`Scenes::restore_record`): how many.
    pub fn scenes_put_back(&mut self, record: &[String]) -> Result<usize, String> {
        match self.scenes.as_mut() {
            Some(s) => s.restore_record(record, &mut self.model),
            None => Ok(0),
        }
    }

    /// (bench restore-replays, 12-25, `SK_RESTORE_RECORD_SCENES`) A runtime record that is NOT taken whole because it is out of step
    /// with the ledger (`restore_runtime_checked`'s two "written ..." refusals) still says which scenes the server was playing when it
    /// was written, and each one's phase: they replace the scenes the restore's re-read began (`restore_scenes`), which knows no phase
    /// and plays every scene it chooses from its start, a finished one included when it still sets a stage that is not done.
    ///   - a scene the record has playing goes on at its recorded phase (its run, lines, walks and bound actors as recorded), put
    ///     back exactly as a taken record puts it back (`Scenes::restore_record`); one whose quest does not run now is stopped by the
    ///     scene update at its first frame, as it is after a taken record (the engine's rule, docs/re/AI.md 16);
    ///   - a scene the re-read began that the record does not have had ended when the record was written: it is not started. The one
    ///     exception is a scene started by a stage the ledger set AFTER the record (the ledger's lines past the record's `ledger`
    ///     count): that one begins from its start, as the re-read had it (it began after the record; no phase is known).
    /// A record ahead of its ledger (more stage lines than the ledger has) is refused here too: its scenes may belong to stages the
    /// ledger lacks. A record with no `ledger` line (an older writer's) is read as written at the ledger's own moment.
    /// A STAND-IN, the server's own rule and not the engine's: docs/re has no decompiled `BGSScene` save/load (the engine's save keeps
    /// a playing scene's phase; the games' saves' SCEN change forms are not read by savefile.rs). Nothing else of the record is taken
    /// (variables, registrations and bodies stay the re-read's and the saves'). Origin: sections 00-mq101-560-30 (checkpoint 0ca408aa:
    /// the record beside 293 ledger lines, the ledger 295) and 06-mq106-200-300 (612d8ad3: no `ledger` line, 482 stages against 483):
    /// the re-read began MQ101KeepIntroSceneB 0004E1E2 again with MQ101 at 730, and KeepScene5A 000BF48C and the Greybeards'
    /// MQ105EinarthTeachScene 0002F5BE at phase 0 where the records have them at 17. Ok: the line to log. Err: nothing changed.
    pub fn restore_record_scenes(&mut self, text: &str) -> Result<String, String> {
        const TAGS: [&str; 11] = ["sceneclock", "scene", "sphase", "saction", "saying", "greeting", "away", "bound", "current", "said", "used"];
        let lines: Vec<&str> = text.lines().collect();
        if lines.first() != Some(&RUNTIME_HEADER) {
            return Err(format!("not a runtime record (header {:?})", lines.first()));
        }
        let end = lines.last().and_then(|l| l.strip_prefix("end ")).and_then(|n| n.parse::<usize>().ok());
        if lines.len() < 3 || end != Some(lines.len() - 3) {
            return Err(format!("torn: {} body lines, the end line says {:?}", lines.len().saturating_sub(3), end));
        }
        let body = &lines[2..lines.len() - 1];
        let have = self.restored_ledger.len();
        let after: Vec<(u32, u16)> = match body.iter().find_map(|l| l.strip_prefix("ledger ")).and_then(|n| n.parse::<usize>().ok()) {
            Some(n) if n > have => return Err(format!("written beside a ledger of {n} stage lines, more than this ledger's {have}: its scenes may be of stages the ledger lacks")),
            Some(n) => self.restored_ledger[n..].to_vec(),
            None => Vec::new(),
        };
        let Some(sc) = self.scenes.as_ref() else { return Err("the story plays no scenes".into()) };
        let reread: Vec<u32> = sc.playing_phases().iter().map(|s| s.0).collect();
        let scene_lines: Vec<&str> = body.iter().copied().filter(|l| TAGS.contains(&l.split(' ').next().unwrap_or(""))).collect();
        let mut recorded: Vec<(u32, i32)> = Vec::new();
        for l in &scene_lines {
            let t: Vec<&str> = l.split(' ').collect();
            if t[0] == "scene" {
                let (Some(f), Some(p)) = (t.get(1).and_then(|f| u32::from_str_radix(f, 16).ok()), t.get(2).and_then(|p| p.parse::<i32>().ok())) else { return Err(format!("bad scene line `{l}`")) };
                recorded.push((f, p));
            }
        }
        // (a recorded scene of a quest that does not run now is put back like the others, as a taken record puts it back: the scene
        // update stops it at its first frame, the engine's rule, sk-sim ai/scene.rs `update`)
        let stopped: Vec<u32> = recorded.iter().map(|r| r.0).filter(|&f| sc.quest_of(f).filter(|&q| q != 0).is_some_and(|q| !self.model.quests.get(&q).is_some_and(|x| x.running))).collect();
        let kept: Vec<String> = scene_lines.iter().map(|l| l.to_string()).collect();
        // (the re-read's scenes the record lacks: only one a stage set after the record started begins, from its start)
        let (mut later, mut ended) = (Vec::new(), Vec::new());
        for &f in reread.iter().filter(|f| !recorded.iter().any(|r| r.0 == **f)) {
            match self.restored_scene_at.iter().find(|s| s.0 == f && after.contains(&(s.1, s.2 as u16))) {
                Some(&(_, q, at)) => later.push((f, q, at)),
                None => ended.push(f),
            }
        }
        self.scenes.as_mut().unwrap().restore_record(&kept, &mut self.model)?;
        for &(f, _, _) in &later {
            self.scenes.as_mut().unwrap().start(f);
        }
        let hex = |v: &[u32]| v.iter().map(|f| format!("{f:08X}")).collect::<Vec<_>>().join(" ");
        let on: Vec<String> = recorded.iter().map(|&(f, p)| format!("{f:08X} at phase {p}{}", if reread.contains(&f) { "" } else { " (the re-read had not begun it)" })).collect();
        Ok(format!(
            "{} scenes go on where the record has them [{}]; {} the re-read began from their start are not started, the record has them ended [{}]; {} begin from their start, started by a stage the ledger set after the record [{}]; {} of the record's are of a quest that does not run now, stopped at their first frame as a taken record's are [{}]",
            on.len(),
            on.join(", "),
            ended.len(),
            hex(&ended),
            later.len(),
            later.iter().map(|&(f, q, at)| format!("{f:08X} ({} {at})", self.name(q))).collect::<Vec<_>>().join(", "),
            stopped.len(),
            hex(&stopped)
        ))
    }

    /// The phase scene `form` is in while it plays (-1 before its first phase), None when it is not playing.
    pub fn scene_phase(&self, form: u32) -> Option<i32> {
        self.scenes.as_ref().and_then(|s| s.phase_of(form))
    }

    /// Where a playing scene stands, its phase and each action of it (sk-papyrus `Scenes::describe`): what keeps a phase from ending.
    pub fn scene_describe(&self, form: u32) -> Option<String> {
        self.scenes.as_ref().and_then(|s| s.describe(form))
    }

    /// The actors on a scene's walk away from the sim (sk-papyrus scenes `walkers`): not re-placed with the party meanwhile.
    pub fn scene_walkers(&self) -> BTreeSet<u32> {
        self.scenes.as_ref().map(|s| s.walkers()).unwrap_or_default()
    }

    /// (mq-run round 160) A party trip's clock jump of `secs` (real seconds at the timescale) moves every playing scene's walk away
    /// from the sim on by it (sk-papyrus `Scenes::jump`). `SK_SCENE_TRIP_WALKS` (default on; 0 off: a scene's walk keeps its own
    /// clock through the party's trips, as before). Returns the log lines.
    pub fn scene_walks_jump(&mut self, secs: f64) -> Vec<String> {
        if std::env::var("SK_SCENE_TRIP_WALKS").is_ok_and(|v| v == "0") {
            return Vec::new();
        }
        self.model.walk_trip |= secs > 0.0;
        if secs > 0.0 {
            self.model.walk_bodies.clear(); // (r1190) where the bodies stood before the trip is not where they are now: not known until their next pass
        }
        let moved = self.scenes.as_mut().map(|s| s.jump(secs as f32)).unwrap_or_default();
        moved.iter().map(|(sc, a)| format!("story: scene {sc:08X}: {a:08X}'s walk moves on {secs:.0} s with the party's trip (a low-process actor's elapsed time)")).collect()
    }

    /// Each scene Travel walked away from the sim now (sk-papyrus scenes `walks`): (actor, where it began, destination, 0..1).
    pub fn scene_walks(&self) -> Vec<(u32, (u32, [f32; 3]), u32, f32)> {
        self.scenes.as_ref().map(|s| s.walks()).unwrap_or_default()
    }

    /// The actors a running quest's aliases hold now: filled, forced (ALFR) or a unique actor's one placed actor (ALUA), as
    /// (alias, reference). Only actors (an NPC_ base), never the player, never a runtime stand-in.
    /// (r1017, storyfacts.rs SK_CREATED_ENABLE_FACTS) Every character the story made at run time that a running quest's alias holds, with
    /// that alias, whether it is enabled, and whether a script has said so (`RefState::switched`). Ascending reference; fills nothing.
    pub fn created_cast(&self) -> Vec<CreatedOne> {
        self.model
            .runtime_alias_actors(is_story_made)
            .into_iter()
            .map(|(r, quest, alias)| CreatedOne { r, quest, alias, enabled: self.ref_enabled(r), switched: self.model.refs.get(&r).is_some_and(|s| s.switched) })
            .collect()
    }

    /// (r1024, the gym's `encounter`) `quest` started by the Story Manager on an event a script really sent; None: it did not start.
    pub fn start_encounter(&mut self, quest: u32, now: f64) -> Option<Outcome> {
        self.vm.clock().set(now);
        let unbound = self.vm.stats.unbound;
        if !self.model.start_from_story(&mut self.vm, quest) {
            return None;
        }
        self.model.sm_started.push(quest);
        Some(self.collect(unbound, None))
    }

    /// (r1024, the gym's `encounter .. stop`) A running `quest` stopped as its own script's `Stop` does.
    pub fn stop_encounter(&mut self, quest: u32, now: f64) -> Option<Outcome> {
        self.model.quests.get(&quest).filter(|q| q.running)?;
        self.vm.clock().set(now);
        let unbound = self.vm.stats.unbound;
        self.model.stop_quest(&mut self.vm, quest);
        Some(self.collect(unbound, None))
    }

    /// (r1024, radiant.rs) The characters the running story-event quests created, each with where the story has it (main.rs asks its drivers
    /// first). Ascending reference; fills nothing.
    pub fn radiant_cast(&self) -> Vec<crate::radiant::Cast> {
        let mut scoped: BTreeMap<u32, bool> = BTreeMap::new();
        self.created_cast()
            .into_iter()
            .filter(|c| *scoped.entry(c.quest).or_insert_with(|| crate::radiant::event_scoped(&self.model, c.quest)))
            .map(|c| crate::radiant::Cast { r: c.r, quest: c.quest, alias: c.alias, base: self.model.base_of(c.r), enabled: c.enabled, dead: self.is_dead(c.r), at: self.model.created_place(c.r) })
            .collect()
    }

    /// (r1033, radiant.rs SK_EVENT_QUESTS_RETOLD) The story-event quests running here, ascending: what a game that joins now has not been told.
    pub fn event_quests_running(&self) -> Vec<u32> {
        self.running_quests().into_iter().filter(|&q| crate::radiant::event_scoped(&self.model, q)).collect()
    }

    /// (r1017) A compiled script by name, as the VM has it (the census of tests/r1017_created_calls.rs).
    pub fn vm_script(&mut self, name: &str) -> Option<std::rc::Rc<crate::papyrus::pex::Script>> {
        self.vm.get_script(name)
    }

    pub fn alias_holders(&self, quest: u32) -> Vec<(i32, u32)> {
        let Some(q) = self.model.quests.get(&quest).filter(|q| q.running) else { return Vec::new() };
        let mut aliases: BTreeSet<i32> = q.fills.keys().copied().collect();
        if let Some(b) = self.model.bindings.get(&quest) {
            aliases.extend(b.forced_refs.keys().copied());
            aliases.extend(b.unique_actors.keys().copied());
        }
        aliases
            .into_iter()
            .map(|a| (a, self.model.start_fill(quest, a)))
            .filter(|&(_, r)| r != 0 && r != PLAYER_REF && (r < 0xFD00_0000 || self.runtime_alias_actor(r).is_some()) && self.is_actor(r))
            .collect()
    }

    /// (round 132) A runtime actor a running quest's alias holds, named by (quest, alias) for the games (each has its own copy under its
    /// own FF id: main.rs `puppets_tokens`' `FORM@QUEST.ALIAS`); None for a placed reference or a stand-in. `SK_STORY_CREATED_ACTORS=0`:
    /// none (the story-actor puppets then skip runtime actors, as before).
    pub fn runtime_alias_actor(&self, r: u32) -> Option<(u32, i32)> {
        if r < 0xFD00_0000 || std::env::var("SK_STORY_CREATED_ACTORS").is_ok_and(|v| v == "0") {
            return None;
        }
        self.model.runtime_alias_actor(r)
    }

    /// Whether a reference is an actor (its base an NPC_ record).
    pub fn is_actor(&self, r: u32) -> bool {
        self.model.world.types.get(&self.model.base_of(r)).is_some_and(|t| t == "NPC_")
    }

    /// (r565) Whether a reference carries a two-state activator's script (default2StateActivator and kin, on it or its base): its open
    /// state is the `act2` fact's, kept by its own isOpen (`two_state_open`).
    pub fn is_two_state(&self, r: u32) -> bool {
        self.model.two_state_start(r).is_some()
    }

    /// (mq-run round 402) The record type of a reference's base ("STAT", "ACTI", "NPC_", "MISC" ...; world.txt T lines), if known.
    pub fn base_type(&self, r: u32) -> Option<&str> {
        self.model.world.types.get(&self.model.base_of(r)).map(|t| t.as_str())
    }

    /// (r664) Whether a reference's base is a light no player can carry (its LIGH record known, flags without 0x2): storytrig.rs
    /// `switched_kind`. A light with no record line is not known fixed.
    pub fn light_fixed(&self, r: u32) -> bool {
        self.model.world.light_flags.get(&self.model.base_of(r)).is_some_and(|f| f & 0x2 == 0)
    }

    /// ACHR flag 0x200 is an initial condition. No OnDeath, credit, or loot event.
    /// Apply before restore so a later saved resurrection wins, even in a legacy world.
    pub fn starts_dead(&mut self, text: &str, saved: Option<&crate::savefile::ServerWorld>) -> Vec<u32> {
        let mut forms = Vec::new();
        for id in text.lines().filter_map(|l| l.strip_prefix("SD ")) {
            let Ok(f) = u32::from_str_radix(id, 16) else { continue };
            if f == 0 || f == PLAYER_REF || f >= 0xFD00_0000 || !self.model.world.refs.contains_key(&f)
                || !self.is_actor(f) || self.model.world.types.get(&f).map(String::as_str) != Some("ACHR") || self.is_dead(f) {
                continue;
            }
            // Don't expose a transient death to the fragments restored before apply_server_world_flags.
            if saved.and_then(|w| w.actors.get(&f)).is_some_and(|a| !a.dead) {
                continue;
            }
            let enabled = self.ref_enabled(f);
            let state = self.model.refs.entry(f).or_default();
            state.enabled = enabled;
            state.dead = true;
            forms.push(f);
        }
        forms
    }

    /// Whether the story has the actor dead (a ledgered death, a script's Kill).
    pub fn is_dead(&self, r: u32) -> bool {
        self.model.refs.get(&r).is_some_and(|x| x.dead)
    }

    /// (r1181, `SK_DEAD_STAY`) Whether `r` is dead by the story and so does no work: the one question of every giver of work here.
    pub fn dead_stays(&self, r: u32) -> bool {
        self.model.dead_stays(r)
    }

    /// (round 251) Whether the reference is enabled on the story's model (a disabled actor's graph sends no clip events).
    pub fn is_enabled(&self, r: u32) -> bool {
        self.model.is_enabled(r)
    }

    /// Whether any scene is playing: the story needs ticking while one is.
    pub fn scene_playing(&self) -> bool {
        self.scenes.as_ref().is_some_and(|s| s.any_playing())
    }

    /// A sim event (an activation, a trigger volume entered or left) for the scripts it concerns: the reference's own and the
    /// quest aliases that fill it (`defaultSetStageAliasScript.OnActivate`). The outcome is what they did.
    pub fn deliver(&mut self, state: &sk_sim::state::State, ev: &sk_sim::input::EventKind, now: f64) -> Outcome {
        self.vm.clock().set(now);
        let unbound = self.vm.stats.unbound;
        if !crate::papyrus::host::deliver(&mut self.model, &mut self.vm, state, ev) {
            return Outcome::default();
        }
        self.collect(unbound, None)
    }

    /// The server sim's NPC `actor` began, completed or left AI package `pkg` (simhost.rs `take_package_events`): the package's
    /// fragment for it runs in the VM (PF_ scripts: MQ106 25 is set only by Delphine's MQ106DelphineToRoom end fragment). The
    /// outcome is what it did; no fragment: an empty outcome.
    pub fn package_event(&mut self, actor: u32, pkg: u32, when: crate::papyrus::model::PackageWhen, now: f64) -> Outcome {
        self.vm.clock().set(now);
        let unbound = self.vm.stats.unbound;
        if !self.model.run_package_fragment(&mut self.vm, pkg, when, actor) {
            return Outcome::default();
        }
        println!("story: package {pkg:08X} {} for {actor:08X}: its fragment ran", when.name());
        self.collect(unbound, None)
    }

    /// For the sim's package conditions (GetVMQuestVariable / GetVMScriptVariable): each wanted (form, variable) as the VM has it now
    /// (vm.rs `conditional_var`, the engine's 0x1402E7700: the form's Conditional scripts; no script has it: the engine's 0).
    /// MQ106DelphineToRoom needs MQ106's `::playerInRoom_var` (MQ106InnRoomTriggerScript sets it with stage 20).
    pub fn vm_vars(&self, wants: &[(u32, String)]) -> BTreeMap<(u32, String), f32> {
        // (round 522) OPEN_STATE_VAR: GetOpenState of the reference (sk-papyrus `Model::open_state_known`), left out when the server has
        // no state for it (the package condition is then refused, a named miss)
        wants
            .iter()
            .filter_map(|(f, n)| {
                // (r851) FN_VAR: a condition function's value over the story (sk-papyrus `Model::story_condition`: the engine's function),
                // left out when it reads what the server does not know (the condition is then refused, a named miss)
                if let Some(q) = n.strip_prefix(sk_sim::worlddata::FN_VAR) {
                    let mut t = q.split(':');
                    let func: u16 = t.next()?.parse().ok()?;
                    let mut hex = || t.next().and_then(|h| u64::from_str_radix(h, 16).ok());
                    let (p1, p2, pkg) = (hex()?, hex()?, hex()?);
                    if func == 47 {
                        // (r855) GetItemCount on an NPC: its base's container plus what the story's scripts gave or took (the model's record);
                        // the player's is the party's quest items (ITEM_COUNT_VAR below), never this
                        if *f == PLAYER_REF {
                            return None;
                        }
                        let base = crate::simhost::loadout_catalog()?.base_item_count(self.model.rolled_base(*f), p1 as u32)?;
                        let held = self.model.story_condition(47, *f, p1, p2, pkg as u32)?;
                        return Some(((*f, n.clone()), base as f32 + held as f32));
                    }
                    return self.model.story_condition(func, *f, p1, p2, pkg as u32).map(|v| ((*f, n.clone()), v as f32));
                }
                if n == sk_sim::worlddata::OPEN_STATE_VAR {
                    return self.model.open_state_known(*f).ok().map(|v| ((*f, n.clone()), v as f32));
                }
                // (round 526) FACTION_RANK_VAR: the actor's rank in the faction (sk-papyrus `Model::faction_rank_known`), left out when
                // the server has no faction record for the actor (GetInFaction / GetFactionRank then refused, a named miss)
                if let Some(fac) = n.strip_prefix(sk_sim::worlddata::FACTION_RANK_VAR).and_then(|h| u32::from_str_radix(h, 16).ok()) {
                    return self.model.faction_rank_known(*f, fac).ok().map(|v| ((*f, n.clone()), v as f32));
                }
                // (r588) ACTOR_VALUE_VAR: the actor's value (sk-papyrus `Model::actor_value_known`: Variable01..10 from its VM over the
                // record's 0), left out for any value the server does not hold honestly (GetActorValue then refused, a named miss)
                if let Some(av) = n.strip_prefix(sk_sim::worlddata::ACTOR_VALUE_VAR).and_then(|d| d.parse::<u32>().ok()) {
                    return story_actor_values().then(|| self.model.actor_value_known(*f, av).ok()).flatten().map(|v| ((*f, n.clone()), v));
                }
                // (r611) GLOBAL_VAR: the global's value (sk-papyrus `Model::global_known`), left out for a calendar global the server's
                // clock does not keep (GetGlobalValue then refused, a named miss)
                if n == sk_sim::worlddata::GLOBAL_VAR {
                    return story_globals().then(|| self.model.global_known(*f).ok()).flatten().map(|v| ((*f, n.clone()), v));
                }
                // (r716) ITEM_COUNT_VAR: how many of a quest item the player carries, the server's record (`player_items`: every party
                // member carries each quest item, the server decides each give and take). Only a quest alias's Create Reference base (the
                // story alone makes those: MQ103's Dragonstone 000DF202); any other item, or another reference, left out (refused).
                if let Some(item) = n.strip_prefix(sk_sim::worlddata::ITEM_COUNT_VAR).and_then(|h| u32::from_str_radix(h, 16).ok()) {
                    let quest_item = self.model.bindings.values().any(|b| b.creates.values().any(|&x| x == item));
                    return (*f == PLAYER_REF && quest_item).then(|| ((*f, n.clone()), self.player_items(item) as f32));
                }
                Some(((*f, n.clone()), self.vm.conditional_var(*f, n).unwrap_or(0.0)))
            })
            .collect()
    }

    /// (mq-run round 264) The cells of those of `refs` the story has (the server's own record of where each is: the model's cell rule,
    /// sk-papyrus `CondEnv::cell` -- where its scripts moved it, else where the export placed it; never a game's report), for the package
    /// conditions that read a reference's cell (storyactors `Procedures`).
    pub fn ref_cells_for(&self, refs: &[u32]) -> BTreeMap<u32, u32> {
        let m = &self.model;
        refs.iter().filter_map(|&r| Some((r, m.ref_cell.get(&r).copied().unwrap_or_else(|| m.world.refs.get(&r).map_or(0, |x| x.cell)))).filter(|x| x.1 != 0)).collect()
    }

    /// (mq-run round 264) The party's cells as the story's conditions read them (sk-papyrus `Model::player_cells`: every member's cell
    /// from the server's record of the player, round 176); empty with no party.
    pub fn party_cells(&self) -> Vec<u32> {
        if self.model.party.is_empty() {
            return Vec::new();
        }
        self.model.player_cells()
    }

    /// (r621) The actors a player has talked to (GetTalkedToPC), for the schedule's and the sim's package conditions.
    pub fn talked(&self) -> std::collections::BTreeSet<u32> {
        self.model.talked.clone()
    }

    /// (r851) What the package conditions read of the players and the sky, from the server's own state each tick: the players' reported
    /// state, the NPCs in a conversation, the party's sky (weather.rs).
    pub fn set_condition_facts(&mut self, players: BTreeMap<u16, crate::papyrus::model::PlayerFacts>, talking: std::collections::BTreeSet<u32>, sky: Option<sk_sim::ai::conditions::SkyState>) {
        self.model.cond_players = players;
        self.model.talking_now = talking;
        self.set_sky(sky);
    }
    /// (r851) The server's rolls of the placed leveled actors (reference -> the base it picked).
    pub fn set_picked(&mut self, picked: impl Iterator<Item = (u32, u32)>) {
        self.model.picked.extend(picked);
    }
    /// (r851) The party's sky, with whether rain and snow fall from it.
    pub fn set_sky(&mut self, sky: Option<sk_sim::ai::conditions::SkyState>) {
        let d = crate::weather::data();
        self.model.sky = sky.map(|s| (s, d.raining(&s), d.snowing(&s)));
    }

    /// (r621) The campaign's talked-to set from its dialogue state (talk.rs `TalkServer::state().talked`, the server's grants).
    pub fn set_talked(&mut self, t: &std::collections::BTreeSet<u32>) {
        if &self.model.talked != t {
            self.model.talked = t.clone();
        }
    }

    /// (r621) The leg replays' conversation line (legreplay `line`, standing for the server's conversation): its speaker has talked to
    /// the player. Not the player, not a line with no speaker.
    pub fn mark_talked(&mut self, speaker: u32) {
        if speaker != 0 && speaker != 0x14 {
            self.model.talked.insert(speaker);
        }
    }

    /// Every quest's done stages (GetStageDone), for the sim's package conditions.
    /// (r875, worlddata.rs `SK_FACTS_QUEST_COMPLETED`) The quests the scripts completed (GetQuestCompleted), for the conditions' facts.
    pub fn completed_quests(&self) -> std::collections::BTreeSet<u32> {
        self.model.quests.iter().filter(|(_, q)| q.completed).map(|(&f, _)| f).collect()
    }

    pub fn stages_done(&self) -> BTreeMap<u32, std::collections::BTreeSet<u16>> {
        self.model.quests.iter().filter(|(_, q)| !q.done.is_empty()).map(|(&f, q)| (f, q.done.iter().filter_map(|&s| u16::try_from(s).ok()).collect())).collect()
    }

    /// Whether package `pkg` has a fragment for `when` (scenes.txt `PF`).
    pub fn package_has(&self, pkg: u32, when: crate::papyrus::model::PackageWhen) -> bool {
        self.model.world.package_fragments.get(&pkg).is_some_and(|(_, f)| f[when.index()].is_some())
    }

    /// The reference a package's Location names (PLDT type 0: a reference; 8: an alias of the package's owner quest, as filled), or None.
    pub fn package_loc_ref(&self, pkg: u32, loc_type: i32, value: u32) -> Option<u32> {
        match loc_type {
            0 => Some(value).filter(|&v| v != 0),
            8 => Some(self.model.start_fill(self.model.package_quest(pkg), value as i32)).filter(|&r| r != 0),
            _ => None,
        }
    }

    /// (r467) THE resolver of a package's Location (PLDT type `t`, value `v`) for actor `form`: every Story-level path that needs where
    /// a package sends its actor, or whether the actor is inside it, asks here -- the server's own walk (simhost `walk_dest`) and the
    /// owner-reported judge (simhost `away_packages`). The engine's `PackageLocation` (docs/re/AI.md 1.8; sk-sim `ai::location`):
    /// 0 near a reference; 8 near a reference alias of the package's quest (its fill); 3 near the actor's editor location (its placed
    /// spot, `Actor::GetEditorLocation`); 6 near the actor's linked reference by keyword `v`; 2 near the package's start and 12 near
    /// self are where the actor stands when the package starts (Travel's first update is inside: `Here`); 1 in a cell (an interior).
    /// Err names what is not resolved, with the type (9 an alias's location, 4/5 an object id/type search, 1 an exterior cell, ...).
    /// `SK_ONE_PACKAGE_LOCATION=0`: 0 and 8 only (`package_loc_ref`, as before r467); `walk_dest` keeps its own 3 then.
    pub fn package_place(&self, form: u32, pkg: u32, t: i32, v: u32) -> Result<PackagePlace, String> {
        let at = |r: u32| -> Result<PackagePlace, String> {
            let (space, pos) = self.ref_place(r).ok_or_else(|| format!("PLDT {t}: {r:08X} has no place on the server"))?;
            Ok(PackagePlace::At { r, space, pos })
        };
        if !one_package_location() {
            return match self.package_loc_ref(pkg, t, v) {
                Some(r) => at(r),
                None => Err(format!("PLDT {t} is not resolved (SK_ONE_PACKAGE_LOCATION=0)")),
            };
        }
        match t {
            0 => match v {
                0 => Err("PLDT 0 with no reference".into()),
                r => at(r),
            },
            8 => match self.package_loc_ref(pkg, t, v) {
                Some(r) => at(r),
                None => Err(format!("PLDT 8: alias {v} of {:08X} is empty", self.model.package_quest(pkg))),
            },
            3 => self.editor_place(form).map(|(space, pos)| PackagePlace::At { r: 0, space, pos }).ok_or_else(|| format!("PLDT 3: {form:08X} has no editor location (a runtime reference)")),
            6 => match self.model.world.refs.get(&form).and_then(|x| x.links.iter().find(|&&(kw, _)| kw == v)).map(|&(_, r)| r) {
                Some(r) if r != 0 => at(r),
                _ => Err(format!("PLDT 6: {form:08X} has no linked reference by keyword {v:08X}")),
            },
            2 | 12 => Ok(PackagePlace::Here),
            1 => match self.model.world.cells.get(&v) {
                Some(c) if c.interior => Ok(PackagePlace::Cell(v)),
                Some(_) => Err(format!("PLDT 1: {v:08X} is an exterior cell (an in-cell test by grid is not resolved)")),
                None => Err(format!("PLDT 1: cell {v:08X} is not in the export")),
            },
            9 => Err(format!("PLDT 9: alias {v}'s location (a location, not a reference) is not resolved")),
            k => Err(format!("PLDT {k} is not resolved")),
        }
    }

    /// (r966) The natives the scripts have called that the runtime has no binding for, with their counts (`Outcome.unbound`, by name).
    pub fn unbound_natives(&self) -> Vec<(String, u64)> {
        self.vm.stats.unbound_by_name.iter().map(|(n, &c)| (n.clone(), c)).collect()
    }

    /// A reference's base object.
    pub fn base_of(&self, r: u32) -> u32 {
        self.model.base_of(r)
    }

    /// (r551) The quest alias an item reference fills (questitems.rs meta `q:<quest>/<alias>`): a created alias's object, else a
    /// running quest's alias filled with the placed reference (the Elder Scroll 0002D4F1). None for a base form or an unaliased one.
    pub fn item_alias(&self, r: u32) -> Option<(u32, i32)> {
        if let Some((q, a, _)) = self.model.created_ref(r) {
            return Some((q, a));
        }
        if r == 0 || r == PLAYER_REF {
            return None;
        }
        self.model.quests.iter().filter(|(_, q)| q.running).find_map(|(&q, qs)| qs.fills.iter().find(|(_, &f)| f == r).map(|(&a, _)| (q, a)))
    }

    /// (r987) Whether `r` fills a Quest Object alias of a running quest (FNAM 0x4, bindings.txt `AL`): the engine's own flag for an item
    /// that cannot be dropped, the one a game reads for its census (client QuestCarry.cpp `Held`).
    pub fn quest_object_alias(&self, r: u32) -> bool {
        const QUEST_OBJECT: u32 = 0x4;
        self.item_alias(r).is_some_and(|(q, a)| self.model.bindings.get(&q).and_then(|b| b.alias_info.get(&a)).is_some_and(|(f, _)| f & QUEST_OBJECT != 0))
    }

    /// How many packages have fragments the server can run (scenes.txt `PF`).
    pub fn package_fragments(&self) -> usize {
        self.model.world.package_fragments.len()
    }

    /// (r936, SK_STORY_FIGHT_FLIGHT: default on, 0 off) The dragons the server's fights have, and each one's flight state (fights.rs
    /// `dragon_flights`), each pass: what the story's GetFlyingState and GetIsFlying answer (Model::fight_flights). Off: never told, a
    /// fought dragon reads 0 in the air, as before.
    pub fn set_fight_flights(&mut self, flights: &[(u32, i32, Option<[f32; 3]>)]) {
        if std::env::var("SK_STORY_FIGHT_FLIGHT").is_ok_and(|v| v == "0") {
            return;
        }
        self.model.fight_flights = flights.iter().map(|f| (f.0, f.1)).collect();
    }

    /// (mq-run round 92) The server's fight has `form` at `frac` of its whole health (fights.rs `health_fraction`, main.rs
    /// `tick_fights`): the story's GetActorValuePercentage("health") reads it (MQ304TsunScript.OnUpdate: 150 below half). 1.0 or more
    /// forgets it (whole again, as before the fight). SK_STORY_NO_FIGHT_HEALTH=1: never told, every actor whole, as before.
    pub fn set_health_fraction(&mut self, form: u32, frac: f32) {
        if std::env::var("SK_STORY_NO_FIGHT_HEALTH").is_ok() {
            return;
        }
        if frac >= 1.0 {
            self.model.health_fraction.remove(&form);
        } else {
            self.model.health_fraction.insert(form, frac.max(0.0));
        }
    }

    /// A server shout's (voice.rs) cone struck the placed reference `target`: OnHit on its scripts (the player as the
    /// aggressor, the word's aimed spell as the source). The outcome is what they did.
    /// (mq-run round 336) A gale trigger of the Throat of the World's path (voice.rs GALE_TRIGGER, MQTotWHazardSCRIPT) also hears the
    /// word's projectile (akProjectile: the script tells Clear Skies by it). The other walls' call is as it was (no projectile).
    pub fn struck(&mut self, target: u32, source: u32, now: f64) -> Outcome {
        self.vm.clock().set(now);
        let unbound = self.vm.stats.unbound;
        let gale = self.model.world.refs.get(&target).is_some_and(|r| crate::voice::GALE_TRIGGERS.contains(&r.base));
        let projectile = if gale { crate::voice::projectile_of(source) } else { 0 };
        crate::papyrus::host::hit_by(&mut self.model, &mut self.vm, target, PLAYER_REF, source, projectile);
        self.collect(unbound, None)
    }

    /// The placed references of `base` that carry a box primitive (XPRM): form, space, position, rotation, the box's half-extents
    /// (scaled). (mq-run round 336: the gale triggers a shout strikes, voice.rs `gale_walls`.)
    pub fn boxes_of(&self, base: u32) -> Vec<(u32, u32, [f32; 3], [f32; 3], [f32; 3])> {
        let w = &self.model.world;
        let mut out = Vec::new();
        for (&f, &(half, sphere)) in &w.primitives {
            let Some(r) = w.refs.get(&f) else { continue };
            if sphere || r.base != base {
                continue;
            }
            let space = w.cells.get(&r.cell).map_or(r.cell, |c| if c.interior || c.world == 0 { r.cell } else { c.world });
            out.push((f, space, r.pos, r.rot, half));
        }
        out
    }

    /// Where the players are (space, position), for the story's conditions on the player (model.rs `party`).
    pub fn set_party(&mut self, members: Vec<(u32, [f32; 3])>) {
        self.model.party = members;
    }

    /// (r669) The party-place rule for this story (model.rs `party_place`, `party_wait_s`; the server reads SK_COND_PARTY_PLACE and
    /// SK_SCENE_PARTY_WAIT_S at construction): `on` false is the old reading (the last mover's place, no wait).
    pub fn set_party_place(&mut self, on: bool, wait_s: f64) {
        self.model.party_place = on;
        self.model.party_wait_s = wait_s;
    }

    /// (r1121) `scene` stands still in `phase` while `held` (model.rs `scenes_held`): its phase does not end, the rest of the story goes on.
    pub fn hold_scene(&mut self, scene: u32, phase: i32, held: bool) {
        if held {
            self.model.scenes_held.insert((scene, phase));
        } else {
            self.model.scenes_held.remove(&(scene, phase));
        }
    }

    /// (r669) The party members' ids in `set_party`'s order (the scenes' party wait names who is awaited by them).
    pub fn set_party_ids(&mut self, ids: Vec<u32>) {
        self.model.party_ids = ids;
    }

    /// (r669, scenes.rs `party_wait`) The scene phases held for the party now: (scene, phase, the wait).
    pub fn party_waits(&self) -> Vec<(u32, i32, crate::papyrus::model::PartyWait)> {
        self.model.party_waits.iter().filter(|(_, w)| !w.expired).map(|(&(f, ph), w)| (f, ph, w.clone())).collect()
    }

    /// (r669) The party waits' notices due at `now` (each a stream line in the party gate's form, partygate.rs `Notice`: the scene in
    /// the box's place, the place of the first member there, `left` seconds of patience): `begin` when a wait begins, `change` when the
    /// awaited change, `still` every `resend` seconds, `end` once when it ends (the awaited left at the bound in `moved`: nobody is moved).
    pub fn take_party_wait_notices(&mut self, now: f64, resend: f64) -> Vec<crate::partygate::Notice> {
        self.take_party_wait_notices_with(now, resend, false, false)
    }

    /// (r761, SK_SCENE_WAIT_YIELD: `party_wait_notices`'s `hide` and `honest`) `take_party_wait_notices` under the one-hold-shown rule.
    pub fn take_party_wait_notices_with(&mut self, now: f64, resend: f64, hide: bool, honest: bool) -> Vec<crate::partygate::Notice> {
        let clock = self.scenes.as_ref().map_or(0.0, |s| s.clock());
        let ended = std::mem::take(&mut self.model.party_waits_ended);
        party_wait_notices(&mut self.model.party_waits, ended, self.model.party_wait_s, clock, now, resend, hide, honest)
    }

    /// (r761, SK_SCENE_WAIT_REACH) Whether a member at `member` (space, position) is past a one-way drop from a scene wait's `place`
    /// (papyrus model.rs `past_drop`, on this story's navmesh): Some(why).
    pub fn past_drop(&self, member: (u32, [f32; 3]), place: (u32, [f32; 3])) -> Option<String> {
        self.model.past_drop(member, place)
    }
}

/// (r761, SK_SCENE_WAIT_REACH) The scenes' walking reach (papyrus model.rs `NavReach`) on the story's navmesh: Some(false) when it has no
/// triangle within a route's reach (200, `route`'s own) under `from` while it has one under `to` (the member stands where no walk starts:
/// a roof, a floor the navmesh leaves out, such as Helgen's inn's upper floor and roof, batch-1216-0129), or `from`'s island never reaches
/// `to`'s (`walkable_to`, 20000 triangles at most); Some(true): a walking way; None: no navmesh under `to`, or an island larger than that.
pub fn nav_reach_of(n: &Navmeshes, w: u32, c: u32, from: [f32; 3], to: [f32; 3]) -> Option<bool> {
    n.locate(w, c, to, 200.0)?;
    if n.locate(w, c, from, 200.0).is_none() {
        return Some(false);
    }
    n.walkable_to(w, c, from, to, 200.0, 20_000)
}

/// (r761, SK_SCENE_WAIT_YIELD, on by default since batch 450 (=0 off); main.rs reads it) One hold shown: the party gate's hold outranks a scene's party wait.
/// nav-helgen-party-gate, batch-1216-0129/0ca408aa: the tower scene's wait (000D0594 phase 20, server.log 5659) awaited Bjorn back up the
/// tower while the inn's wall box 000CD6AC (5665) awaited Freya and the host down in the inn; each screen showed whichever slot its own
/// urgency picked (GateGuide.h Board), Bjorn was sent back up ("The party is waiting for you: go 8 m behind you", ShieldKin-Bjorn.log
/// 01:33:00.8) and the host's goal flipped between the two holds 5 times in 2 s (bot-clara.log 01:32:56-01:32:58). Why the gate's: its box
/// guards something the party cannot undo (a no-return wall, a main-quest stage) and its bound brings every straggler in; a scene's wait
/// holds a phase of the scene's own lines, moves nobody and ends at its bound without them. So while a box is held (one hold per party
/// at a time) no scene wait is told; one told before is withdrawn by its `end` (sent ahead of the gate's own lines, main.rs
/// `party_gate_notices`) and told again from `begin` once the box's hold is over. The waits themselves run on as before. With it, a
/// scene wait's end never calls anyone moved (it moves nobody: the bound's end named the awaited `moved` and their games would say "You
/// were brought to your party"), and a wait the games were never told (or were told was withdrawn) is never ended on the wire.
pub fn scene_wait_yield_on() -> bool {
    // ON BY DEFAULT since batch 450 (=0 off): dev/r811 (batch-1217-1603/33ebf29f) nav-helgen-party-gate PASS (15 holds, all ok) with
    // SK_SCENE_WAIT_STOP_END, SK_PARTY_GATE_IN_BOX, SK_PARTY_GATE_STEADY, SK_PARTY_GATE_END_NAMES and SK_SCENE_WAIT_YIELD on; at 449's
    // defaults (STOP_END alone) the drill failed: the thin box 000CD6AC let go and held 6 times, unnamed ends, a host flipping holds (r828)
    std::env::var("SK_SCENE_WAIT_YIELD").map_or(true, |v| v != "0")
}

/// (r669; r761) The party waits' notices due at `now`, each a stream line in the party gate's form (partygate.rs `Notice`: the scene in
/// the box's place, the place of the first member there, `patience` less the wait's age as its seconds left): `begin` when a wait begins
/// (or is told again), `change` when the awaited change, `still` every `resend` seconds, `end` once when it ends. Before r761 (`honest`
/// false) the end named every last-awaited member `moved` (and listed them moved at the bound), though a wait moves nobody. `honest`
/// (SK_SCENE_WAIT_YIELD): an end names those who came `in` and the rest `awaited`, moves nobody, and only a wait the games were told is
/// ended. `hide` (a box is held: the one-hold-shown rule): nothing is told but the end of each told wait (withdrawn: told again from
/// `begin` later). (r811, 12-17, SK_SCENE_WAIT_STOP_END: model.rs `scene_wait_stop_end_on`) A wait whose scene stopped (why "stopped")
/// is ended where it was told and nowhere else, as it stood: those there `in`, the awaited `awaited`, nobody moved, whatever `honest`
/// says (only that switch queues such an end, so with it off nothing here changes).
#[allow(clippy::too_many_arguments)]
pub fn party_wait_notices(
    waits: &mut BTreeMap<(u32, i32), crate::papyrus::model::PartyWait>,
    ended: Vec<(u32, i32, crate::papyrus::model::PartyWait, &'static str)>,
    patience: f64,
    clock: f64,
    now: f64,
    resend: f64,
    hide: bool,
    honest: bool,
) -> Vec<crate::partygate::Notice> {
    let reach = crate::papyrus::model::SCENE_WAIT_PLACE_REACH; // (512: the reach `SK_SCENE_WAIT_AT_PLACE` reads a member there by)
    // (r761) `came`: at an end, those the wait awaited last who came (it ended with every member there); (r811) `plain`: an end that
    // names nobody moved (`honest`, or a stopped scene's)
    let notice = |phase: &'static str, form: u32, w: &crate::papyrus::model::PartyWait, left: f64, moved: Vec<u32>, came: bool, plain: bool| {
        let mut roles: Vec<(u32, &'static str)> = w.there.iter().map(|&i| (i, "in")).collect();
        let at_end = if !plain { "moved" } else if came { "in" } else { "awaited" };
        roles.extend(w.awaited.iter().map(|&i| (i, if phase == "end" { at_end } else { "awaited" })));
        crate::partygate::Notice {
            phase,
            volume: form,
            place: crate::partygate::Place { space: w.place.0, centre: w.place.1, reach, shape: None },
            left_s: left.max(0.0),
            entered: w.there.clone(),
            awaited: if phase == "end" { Vec::new() } else { w.awaited.clone() },
            moved,
            roles,
        }
    };
    let mut out = Vec::new();
    for (form, _ph, w, why) in ended {
        // (r811) a stopped scene's wait, ended by SK_SCENE_WAIT_STOP_END alone: only where told, nobody moved
        let plain = honest || why == "stopped";
        if plain && w.told == f64::MIN {
            continue; // (r761: never told, or withdrawn: nothing on a screen to end)
        }
        let moved = if why == "bound" && !honest { w.awaited.clone() } else { Vec::new() };
        out.push(notice("end", form, &w, 0.0, moved, why == "there", plain));
    }
    for (&(form, _), w) in waits.iter_mut().filter(|(_, w)| !w.expired) {
        if hide {
            // (r761) a box is held: a told wait is withdrawn (its `end`, nobody moved), told again from `begin` after the hold
            if w.told != f64::MIN {
                out.push(notice("end", form, w, 0.0, Vec::new(), false, honest));
                (w.told, w.changed) = (f64::MIN, true);
            }
            continue;
        }
        let phase = if w.told == f64::MIN { "begin" } else if w.changed { "change" } else if now - w.told >= resend { "still" } else { continue };
        w.told = now;
        w.changed = false;
        out.push(notice(phase, form, w, patience - (clock - w.since), Vec::new(), false, honest));
    }
    out
}

/// (bench tick-cost, 12-23, `SK_ALIAS_ORDER_KEYS`) default on; 0: the running quests are put in their alias-package order with every
/// comparison working out both quests' keys again, as before. The order (`Story::alias_quest_order`: a playing scene's quests first, then
/// by priority, then by form) was sorted with its key, two map lookups a quest, asked twice a comparison: with some hundreds of quests
/// running, about sixteen times a quest for each read, and the order is read for every actor the story's passes look at (the forced
/// greetings, the flyers, the hellos, the census, the regions' hand-over). Origin: the test bench's profile of leg 03 (.agent/out/tick-cost.md):
/// that sort was 13.7 % of the whole leg's CPU. Now each quest's key is worked out once a read. The same order: no two keys are equal.
pub fn alias_order_keys_on() -> bool {
    static ENV: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    ALIAS_ORDER_KEYS_SET.get().unwrap_or_else(|| *ENV.get_or_init(|| std::env::var("SK_ALIAS_ORDER_KEYS").map_or(true, |v| v != "0")))
}
thread_local! {
    static ALIAS_ORDER_KEYS_SET: std::cell::Cell<Option<bool>> = const { std::cell::Cell::new(None) };
    /// the keys `alias_quest_order` worked out on this thread: counted work, for the tests
    static ALIAS_ORDER_KEYS: std::cell::Cell<u64> = const { std::cell::Cell::new(0) };
}
/// (bench tick-cost) Tests: `SK_ALIAS_ORDER_KEYS` for this thread alone (None: the environment's).
pub fn set_alias_order_keys(v: Option<bool>) {
    ALIAS_ORDER_KEYS_SET.set(v);
}
/// (bench tick-cost) The quest keys `Story::alias_quest_order` has worked out on this thread: counted work, for the tests.
pub fn alias_order_keys_here() -> u64 {
    ALIAS_ORDER_KEYS.get()
}

impl Story {
    /// A party member sat in a furniture (its own game's word: the fact `shieldkin.seat sit "<pid> <form>"`, facts.rs, which only
    /// the player's own game may tell), for the story's IsCurrentFurnitureRef on the player (model.rs `player_seats`; mq-run round
    /// 95, MQ302 60's council chair). The server decides: one player per furniture. `lease` is the arbitration's holder of the
    /// furniture's `furn` lease (the activation race's one winner, arbitration.rs); a seat another player holds by lease, or that
    /// another member already sits in, is refused (the loser's game was refused the activation; a modified game's word is not
    /// the story's). Err: why it was refused.
    pub fn player_sits(&mut self, who: u32, furn: u32, lease: Option<u32>) -> Result<(), &'static str> {
        if furn == 0 {
            self.model.player_seats.remove(&who);
            return Ok(());
        }
        if lease.is_some_and(|h| h != who) {
            return Err("another player holds the furniture's lease");
        }
        if self.model.player_seats.iter().any(|(&p, &f)| p != who && f == furn) {
            return Err("another party member sits in it");
        }
        self.model.player_seats.insert(who, furn);
        Ok(())
    }

    /// The party member got up (`shieldkin.seat stand`) or left: no furniture for it.
    pub fn player_stands(&mut self, who: u32) {
        self.model.player_seats.remove(&who);
    }

    /// The furniture each party member sits in (player id -> reference), the server's record.
    pub fn player_seats(&self) -> &std::collections::BTreeMap<u32, u32> {
        &self.model.player_seats
    }

    /// A party member's accepted shout word started its magic effects (voice.rs `word_effects`: the word's spell's effects that
    /// carry a script): OnEffectStart(akTarget, akCaster) on each effect's scripts, the player both (a self effect). The engine runs
    /// an effect's script from the cast; no game runs a story effect's script for the server. mq-run round 95: Call Dragon's third
    /// word (VoiceCallDragon03 00046B85 -> VoiceCallDragonEffect 00049454, CallDragonEffectScript: SendStoryEvent
    /// MQCallDragonKeyword 00046B88), which starts MQCallDragon and MQ301 150.
    pub fn effects_start(&mut self, effects: &[u32], now: f64) -> Outcome {
        self.vm.clock().set(now);
        let unbound = self.vm.stats.unbound;
        for &e in effects {
            crate::papyrus::host::effect_start(&mut self.model, &mut self.vm, e, PLAYER_REF, PLAYER_REF);
        }
        self.collect(unbound, None)
    }

    /// Where the live NPCs are (form, space, position: main.rs `npc_owners`, each from its owner's last report), for the story's
    /// conditions on them (GetDistance, GetInCell's position checks ...). Without it a scene read an actor at its record's placement:
    /// MQ104FortAttackScene's phase 6 ends on GetDistance(dragon, FortCenterMarker) < 8000, and Mirmulnir's placement is the sky
    /// 24 km south (7795, -37461, 5697), so the phase never ended with the dragon at the tower (mq-run round 9, leg 4). Only an actor
    /// still in the space the story has it in is moved: a space change is the story's own (a MoveTo, a scene's travel).
    /// Returns how many moved.
    /// `--no-scene-actors` off (Model::scene_actors; mq-run round 113): no game's ownership holds a server-played scene's action.
    pub fn set_scene_actors(&mut self, on: bool) {
        self.model.scene_actors = on;
    }

    pub fn scene_actors_on(&self) -> bool {
        self.model.scene_actors
    }

    /// (mq-run round 113) The playing scenes' cast the server moves (sk-papyrus scenes `scene_cast`): (quest, alias, actor), actors only
    /// (an NPC_ base), never the player or a runtime stand-in.
    pub fn scene_cast(&self) -> Vec<(u32, i32, u32)> {
        let cast = self.scenes.as_ref().map(|s| s.scene_cast(&self.model)).unwrap_or_default();
        cast.into_iter().filter(|&(_, _, r)| (r < 0xFD00_0000 || self.runtime_alias_actor(r).is_some()) && self.is_actor(r)).collect()
    }

    /// (mq-run round 245) The playing scenes' escort walks (sk-papyrus `escort_walks`): (scene, quest, actor, space, where the walk has it
    /// now, the distance within which it waits for a player).
    pub fn scene_escort_walks(&self) -> Vec<(u32, u32, u32, u32, [f32; 3], f32)> {
        self.scenes.as_ref().map(|s| s.escort_walks(&self.model)).unwrap_or_default()
    }

    /// (mq-run round 177) The cast a playing scene holds now (sk-papyrus `scene_hold_cast`: a not-done package action of its current
    /// phase), filtered as `scene_cast`.
    pub fn scene_hold_cast(&self) -> Vec<(u32, i32, u32)> {
        let cast = self.scenes.as_ref().map(|s| s.scene_hold_cast(&self.model)).unwrap_or_default();
        cast.into_iter().filter(|&(_, _, r)| (r < 0xFD00_0000 || self.runtime_alias_actor(r).is_some()) && self.is_actor(r)).collect()
    }

    /// (r628b) The server's own region took `actor` through a load door (interiors.rs `Interiors::cross`): the story's place for it is
    /// where it came out (the server's knowledge, as a scene's away walk's end is; nothing is sent). False: no cell there.
    pub fn server_moved(&mut self, actor: u32, space: u32, pos: [f32; 3]) -> bool {
        self.model.place_in(actor, space, pos)
    }

    /// Bodies the server itself moves outside its drivers (the carts' horses and riders): the story reads each where the server has it.
    pub fn set_server_bodies(&mut self, bodies: &[(u32, u32, [f32; 3])]) -> usize {
        self.model.set_server_bodies(bodies)
    }

    /// A door's state as the server's ledger has it now (`Some(true)` open, `Some(false)` shut, None: the ledger has none), for the
    /// story's GetOpenState conditions (main.rs from the state pipeline's `door` changes; the leg replay from the recording's).
    pub fn set_door_open(&mut self, door: u32, open: Option<bool>) {
        // (round 159) a SetOpen of the server's still moving the door keeps it moving (sk-papyrus `Model::ledger_door`)
        self.model.ledger_door(door, open);
    }

    /// A party member's blow on `target` that the server accepted (main.rs `on_hit`): a foe goes into combat with the player first
    /// (`OnCombatStateChanged(player, 1)`, once, host.rs `combat_state_changed`), then `OnHit(player, weapon)` on its scripts and
    /// aliases (the weapon is not in the blow's report: None). MQ202 70 is the Thalmor guards' OnCombatStateChanged, MQ201 222
    /// the alias's OnHit (defaultSetStageAliasScript). The outcome is what they did.
    pub fn party_blow(&mut self, target: u32, foe: bool, now: f64) -> Outcome {
        self.vm.clock().set(now);
        let unbound = self.vm.stats.unbound;
        if foe {
            crate::papyrus::host::combat_state_changed(&mut self.model, &mut self.vm, target, PLAYER_REF, 1);
        }
        crate::papyrus::host::hit(&mut self.model, &mut self.vm, target, PLAYER_REF, 0);
        self.collect(unbound, None)
    }

    /// The server's fight put `actor` in combat with the party (`fighting`) or took it out (fights.rs `Out::Combat`):
    /// `OnCombatStateChanged(player, 1 / 0)` on its scripts and aliases, once per change (host.rs `combat_state_changed`; a party
    /// blow's own start does nothing again). Any player is the story's player. The outcome is what they did.
    pub fn combat_changed(&mut self, actor: u32, fighting: bool, now: f64) -> Outcome {
        self.vm.clock().set(now);
        let unbound = self.vm.stats.unbound;
        let target = if fighting { PLAYER_REF } else { 0 };
        if !crate::papyrus::host::combat_state_changed(&mut self.model, &mut self.vm, actor, target, fighting as i32) {
            return Outcome::default();
        }
        self.collect(unbound, None)
    }

    /// (r1021) The server's fight between two actors began: OnCombatStateChanged(`with`, 1) on `actor`'s scripts and aliases (`with` the
    /// other actor, never the player: MQ101EnemyScript's 370 is the party's fight alone).
    pub fn combat_with(&mut self, actor: u32, with: u32, now: f64) -> Outcome {
        self.vm.clock().set(now);
        let unbound = self.vm.stats.unbound;
        if !crate::papyrus::host::combat_state_changed(&mut self.model, &mut self.vm, actor, with, 1) {
            return Outcome::default();
        }
        self.collect(unbound, None)
    }

    /// (r1021) ... and an actor in such a fight takes the party on too (host.rs `combat_turned`).
    pub fn combat_turned(&mut self, actor: u32, now: f64) -> Outcome {
        self.vm.clock().set(now);
        let unbound = self.vm.stats.unbound;
        if !crate::papyrus::host::combat_turned(&mut self.model, &mut self.vm, actor) {
            return Outcome::default();
        }
        self.collect(unbound, None)
    }

    /// (r1021) A blow of the server's fight by one actor on another: OnHit(by) on the struck one's scripts and aliases.
    pub fn struck_by(&mut self, struck: u32, by: u32, now: f64) -> Outcome {
        self.vm.clock().set(now);
        let unbound = self.vm.stats.unbound;
        crate::papyrus::host::hit(&mut self.model, &mut self.vm, struck, by, 0);
        self.collect(unbound, None)
    }

    /// A server shout's word reached the actor `target`: OnMagicEffectApply for each of the word's effects (the player as
    /// the caster), in the spell's order.
    pub fn effects_applied(&mut self, target: u32, effects: &[u32], now: f64) -> Outcome {
        self.vm.clock().set(now);
        let unbound = self.vm.stats.unbound;
        // (Dragonrend's Prevent Flying: the actor is grounded by the server, as a script's SetAllowFlying(false); voice.rs `grounds`, round 99)
        let ignore = self.model.globals.get(&crate::voice::IGNORE_DRAGONREND).copied().unwrap_or(0.0);
        if crate::voice::grounds(effects, ignore) && (!self.model.landing.contains_key(&target) || self.rend.contains_key(&target)) {
            self.rend.insert(target, now); // (round 163: each word renews the effect's time)
        }
        if crate::voice::grounds(effects, ignore) && !self.model.landing.contains_key(&target) {
            self.model.landing.insert(target, now);
            // (every game is told the server's landing as a story command, the one a script's grounding sends: each game's engine lands its
            // copy, the shouter's and the others' alike, so the dragon comes down on every screen, not only where the shout was heard)
            self.model.events.push(format!("cmd Actor.SetAllowFlying {target:08X} False"));
            self.model.commands.push(Command { native: "Actor.SetAllowFlying".into(), target, alias: -1, args: vec![Value::boolean(false)], root: Default::default() });
        }
        for &e in effects.iter().filter(|e| **e != 0) {
            crate::papyrus::host::magic_effect_apply(&mut self.model, &mut self.vm, target, PLAYER_REF, e);
        }
        self.collect(unbound, None)
    }

    /// (mq-run round 163) An outcome's SetNoBleedoutRecovery(false) on an actor in its bleedout: the bleedout ends (`collect`).
    fn bleedout_recoveries(&mut self, calls: &[Call]) {
        if !rend_lapse_on() {
            return;
        }
        for c in calls.iter().filter(|c| c.native.eq_ignore_ascii_case("Actor.SetNoBleedoutRecovery")) {
            if matches!(c.args.first(), Some(CmdArg::Bool(false))) && self.model.bleeding.remove(&c.target).is_some() {
                println!("story: {:08X} recovers from its bleedout (SetNoBleedoutRecovery false)", c.target);
            }
        }
    }

    /// (mq-run round 163) Dragonrend's grounding lapses: an actor Dragonrend grounded `REND_SECS` after its last word, not in its
    /// bleedout and not `held` (the server's ground fight has it: its fights have no flight) may fly again (the landing ends; GetIsFlying
    /// and flyers.rs read it). A script's SetAllowFlying(false) never lapses. MQ206 230: Alduin, out of his bleedout and his fight
    /// (StopCombatAlarm), takes off on MQ206AlduinEscape 00044C55, whose End sets 240. -> the actors that may fly again.
    pub fn rend_lapses(&mut self, now: f64, held: impl Fn(u32) -> bool) -> Vec<u32> {
        if !rend_lapse_on() {
            return Vec::new();
        }
        let free: Vec<u32> = self.rend.iter().filter(|&(a, &t)| now - t >= REND_SECS && !self.model.bleeding.contains_key(a) && !held(*a)).map(|(&a, _)| a).collect();
        for a in &free {
            self.rend.remove(a);
            self.model.landing.remove(a);
        }
        free
    }

    /// The server's fight struck the story actor `actor` down and kept it (fights.rs `keep_down`: an essential or protected story NPC at
    /// no health): its bleedout, which IsBleedingOut reads (model.rs `bleeding`; mq-run round 99, MQ206PresentDayScene phase 11 on
    /// Alduin). Once: a later fall keeps the first time. -> whether it is new.
    pub fn bled_out(&mut self, actor: u32, now: f64) -> bool {
        if self.model.bleeding.contains_key(&actor) {
            return false;
        }
        self.model.bleeding.insert(actor, now);
        self.model.events.push(format!("bleedout {actor:08X}"));
        true
    }

    /// The running quests' alias actors that are enabled and alive, where the story has them: (form, space, position) (voice.rs `targets`:
    /// the ones no game reports).
    pub fn alias_places(&self) -> Vec<(u32, u32, [f32; 3])> {
        let mut out = Vec::new();
        for q in self.model.quests.values().filter(|q| q.running) {
            for &f in q.fills.values() {
                if f == 0 || f == PLAYER_REF || !self.is_actor(f) || out.iter().any(|x: &(u32, u32, [f32; 3])| x.0 == f) || self.is_dead(f) || !self.ref_enabled(f) {
                    continue;
                }
                if let Some((space, pos)) = self.model.ref_place(f) {
                    out.push((f, space, pos));
                }
            }
        }
        out
    }

    /// Whether the story's actor is in its bleedout (`bled_out`, IsBleedingOut 580).
    pub fn bleeding_out(&self, actor: u32) -> bool {
        self.model.bleeding_out(actor)
    }

    /// Whether the story grounded the flying actor (a script's SetAllowFlying(false), or Dragonrend's Prevent Flying: `effects_applied`),
    /// whenever that was: a flyer the server flies stops (flyers.rs `wanted`).
    pub fn grounded_since(&self, actor: u32) -> Option<f64> {
        self.model.landing.get(&actor).copied()
    }

    /// The server summons an actor a scene's package would have its caster summon in each game (phantoms.rs: MQ105's push trial):
    /// a runtime reference of `base` at the placed reference `at` for `quest`, its base's scripts bound. -> it and where it stands.
    pub fn summon(&mut self, base: u32, at: u32, quest: u32) -> Option<(u32, u32, [f32; 3])> {
        let r = self.model.create_at(base, at, quest);
        let (space, pos) = self.model.runtime_place(r)?;
        Some((r, space, pos))
    }

    /// The server's voice reached the summoned `target` (phantoms.rs; a hit the trial claimed: once per phantom): OnMagicEffectApply
    /// for the word's effects, the player as the caster, as `effects_applied`; when its script killed it (MQ105PhantomFormScript's
    /// Kill on a good hit), its OnDying and OnDeath run as the engine's Kill would (MQ105QuestScript.PushTrialWaiting false). The
    /// outcome carries its count (IncrementPushTargetCount: MQ105 90 at the last). -> the outcome and whether it is dead now.
    pub fn summoned_hit(&mut self, target: u32, effects: &[u32], now: f64) -> (Outcome, bool) {
        self.vm.clock().set(now);
        let unbound = self.vm.stats.unbound;
        if self.model.refs.get(&target).is_some_and(|x| x.dead) {
            return (Outcome::default(), true);
        }
        for &e in effects.iter().filter(|e| **e != 0) {
            crate::papyrus::host::magic_effect_apply(&mut self.model, &mut self.vm, target, PLAYER_REF, e);
            if self.model.refs.get(&target).is_some_and(|x| x.dead) {
                // (the script's Kill: the model marked it; the engine's Kill also runs the death events)
                self.model.refs.entry(target).or_default().dead = false;
                crate::papyrus::host::death(&mut self.model, &mut self.vm, target, PLAYER_REF);
                break;
            }
        }
        let dead = self.model.refs.get(&target).is_some_and(|x| x.dead);
        (self.collect(unbound, None), dead)
    }

    /// The server decided `target` is dead (fights.rs: its health ran out, or a request's kill): OnDying and OnDeath on its scripts and
    /// the quest aliases holding it (host.rs `death`), the killer the player (any player is the story's player) or nobody. Once: an
    /// actor the story already has dead hears nothing again. The outcome is what they did.
    pub fn died(&mut self, target: u32, by_player: bool, now: f64) -> Outcome {
        self.vm.clock().set(now);
        let unbound = self.vm.stats.unbound;
        if !crate::papyrus::host::death(&mut self.model, &mut self.vm, target, if by_player { PLAYER_REF } else { 0 }) {
            return Outcome::default();
        }
        self.collect(unbound, None)
    }

    /// (r1124, 12-29, `SK_DEAD_LIES_WHERE_IT_FELL`, default on; 0: as before) `died`, by the server's fight, at `at` (space, position): the
    /// story has the dead one there first, before its OnDeath runs. The fights move a body and the story kept the place its fight BEGAN: in leg 04
    /// (8e25e859) Mirmulnir died at (4069, -13621), the story had him at (3133, -23418), in the air, and MQ104 85 walked Irileth and the
    /// tower's soldiers to that empty field (their Travels to the alias that holds him, 0005C9F5 / 00025FA7 / 000BCF61).
    pub fn died_at(&mut self, target: u32, by_player: bool, now: f64, at: Option<(u32, [f32; 3])>) -> Outcome {
        if let Some((space, pos)) = at.filter(|_| std::env::var("SK_DEAD_LIES_WHERE_IT_FELL").map_or(true, |v| v.trim() != "0")) { // (r1124, 12-29)
            if !self.is_dead(target) {
                self.model.fly_to(target, space, pos);
                self.model.fell_at(target, space, pos); // (r1181)
            }
        }
        self.died(target, by_player, now)
    }

    /// The placed references of `bases` (world.txt), each with the space it is in (its worldspace, or its cell for an
    /// interior), its position and rotation (radians), and whether the scripts left it enabled.
    pub fn placed_of(&self, bases: &[u32]) -> Vec<(u32, u32, u32, [f32; 3], [f32; 3], bool)> {
        let w = &self.model.world;
        w.refs
            .iter()
            .filter(|(_, r)| bases.contains(&r.base))
            .map(|(&f, r)| {
                let space = w.cells.get(&r.cell).map_or(r.cell, |c| if c.interior || c.world == 0 { r.cell } else { c.world });
                (f, r.base, space, r.pos, r.rot, self.model.refs.get(&f).is_none_or(|s| s.enabled))
            })
            .collect()
    }

    /// The packages the running quests' aliases holding `actor` put on it, alias by alias, each alias's stack in order (the
    /// engine's ExtraAliasInstanceArray walk: sk-sim packages.rs `select_engine_alias`). The engine's array is in the order the
    /// aliases were added; here the running quests in form order, each quest's aliases by id.
    /// Does a running quest's alias hold this actor (its scenes, packages and scripts are the story's)?
    pub fn in_alias(&self, actor: u32) -> bool {
        self.model.quests.values().any(|q| q.running && q.fills.values().any(|&f| f == actor))
    }

    pub fn alias_packages(&self, actor: u32) -> Vec<u32> {
        let mut out = Vec::new();
        for qf in self.alias_quest_order(actor) {
            let Some(b) = self.model.bindings.get(&qf) else { continue };
            for (a, pkgs) in &b.alias_packages {
                // (an alias the engine filled at the quest's start counts though no script asked it yet: MQ206's unique Paarthurnax)
                if self.model.start_fill(qf, *a) == actor {
                    out.extend(pkgs.iter().copied());
                }
            }
        }
        out
    }

    /// (r807, 12-17) `alias_packages` of every actor of `actors` at once: the running quests and the playing scenes' cast read once,
    /// not once an actor (`alias_quest_order`'s), each actor's order and packages as `alias_packages` makes them. interiors.rs
    /// `hand_story` asked `alias_packages` four times an actor each second (`SK_HAND_STORY_ONCE`).
    pub fn alias_packages_of(&self, actors: &BTreeSet<u32>) -> BTreeMap<u32, Vec<u32>> {
        self.alias_order_reads.set(self.alias_order_reads.get() + 1);
        let running: Vec<u32> = self.model.quests.iter().filter(|(_, q)| q.running).map(|(&f, _)| f).collect();
        let cast = if self.model.alias_quest_rank && actors.iter().any(|&a| a != 0) { self.scene_cast() } else { Vec::new() };
        // (r933) each alias's fill asked once, not once an actor: main.rs asks this every pass for every NPC the server drives, and the
        // running quests' aliases times those actors were a tenth of the main loop's time
        let mut filled: BTreeMap<u32, Vec<(u32, &Vec<u32>)>> = BTreeMap::new(); // actor -> (quest, its alias's packages), a quest's in alias order
        for &qf in &running {
            for (a, pkgs) in self.model.bindings.get(&qf).into_iter().flat_map(|b| &b.alias_packages) {
                let fill = self.model.start_fill(qf, *a);
                if actors.contains(&fill) {
                    filled.entry(fill).or_default().push((qf, pkgs));
                }
            }
        }
        let mut out = BTreeMap::new();
        for &actor in actors {
            let held: BTreeSet<u32> = if actor == 0 || !self.model.alias_quest_rank { BTreeSet::new() } else { cast.iter().filter(|c| c.2 == actor).map(|c| c.0).collect() };
            let mut qs = filled.remove(&actor).unwrap_or_default();
            qs.sort_by_key(|&(q, _)| (!held.contains(&q), std::cmp::Reverse(self.quest_priority(q)), q)); // (stable: a quest's aliases stay in order)
            let v: Vec<u32> = qs.into_iter().flat_map(|(_, pkgs)| pkgs.iter().copied()).collect();
            out.insert(actor, v);
        }
        out
    }

    /// (r807) How many times the running quests' order for alias packages was read (`alias_quest_order`, `alias_packages_of`): the
    /// tests' work count.
    pub fn alias_order_reads(&self) -> u64 {
        self.alias_order_reads.get()
    }

    /// (mq-run round 203, `Model::alias_quest_rank`) The running quests in the order their alias packages rank for `actor` (0: no
    /// scene's hold counted): the quests whose playing scene casts it first (`alias_quest_rank`), then by quest priority, TESQuest +0xDE,
    /// highest first, form order on a tie: the engine's order (the alias-instance array kept sorted by priority at insertion, r674's
    /// decompile, AI.md 4.1; r716 made it the only one: SK_ALIAS_QUEST_PRIORITY and form order are gone).
    fn alias_quest_order(&self, actor: u32) -> Vec<u32> {
        self.alias_order_reads.set(self.alias_order_reads.get() + 1);
        let mut qs: Vec<u32> = self.model.quests.iter().filter(|(_, q)| q.running).map(|(&f, _)| f).collect();
        let held: BTreeSet<u32> = if actor == 0 || !self.model.alias_quest_rank { BTreeSet::new() } else { self.scene_cast().into_iter().filter(|c| c.2 == actor).map(|c| c.0).collect() };
        let key = |q: u32| {
            ALIAS_ORDER_KEYS.set(ALIAS_ORDER_KEYS.get() + 1);
            (!held.contains(&q), std::cmp::Reverse(self.quest_priority(q)), q)
        };
        if alias_order_keys_on() {
            // (bench tick-cost) each quest's key worked out once (no two keys are equal: the quest's form is in each, so the order is the same)
            qs.sort_by_cached_key(|&q| key(q));
        } else {
            qs.sort_by_key(|&q| key(q));
        }
        qs
    }

    /// A quest's priority (the dialogue catalogue's `priority=`, TESQuest +0xDE); 0 when not catalogued.
    pub fn quest_priority(&self, q: u32) -> u8 {
        self.dialogue.as_ref().and_then(|d| d.quests.get(&q)).map_or(0, |x| x.priority)
    }

    /// Every actor a running quest's alias holds that the alias gives packages, with its stack (as `alias_packages`): the NPCs whose
    /// story packages the server decides (forcegreet.rs).
    pub fn alias_actors(&self) -> Vec<(u32, Vec<u32>)> {
        // (mq-run round 165: one walk of the running quests' aliases, each actor's stack gathered in the walk's order -- exactly
        // `alias_packages(actor)` per actor, as before, whose walk per actor was ~93% of a leg replay's time; an alias with no
        // packages adds nothing to a stack and does not make its actor one of these)
        // (mq-run round 203) the quests by priority (`alias_quest_order`); an actor a playing scene casts gets its scene's quests first
        let mut stacks: BTreeMap<u32, Vec<(u32, u32)>> = BTreeMap::new();
        for qf in self.alias_quest_order(0) {
            let Some(b) = self.model.bindings.get(&qf) else { continue };
            for (a, pkgs) in &b.alias_packages {
                if pkgs.is_empty() {
                    continue;
                }
                let f = self.model.start_fill(qf, *a);
                if f != 0 {
                    stacks.entry(f).or_default().extend(pkgs.iter().map(|&p| (qf, p)));
                }
            }
        }
        let mut held: BTreeMap<u32, BTreeSet<u32>> = BTreeMap::new();
        if self.model.alias_quest_rank {
            for (q, _, r) in self.scene_cast() {
                held.entry(r).or_default().insert(q);
            }
        }
        stacks
            .into_iter()
            .filter(|&(f, _)| !self.dead_stays(f)) // (r1181, SK_DEAD_STAY) a dead one's packages, Hellos and greets are over
            .map(|(f, mut v)| {
                if let Some(h) = held.get(&f) {
                    // (stable: each quest's packages keep their order, the scene's quests move to the top)
                    v.sort_by_key(|(q, _)| !h.contains(q));
                }
                (f, v.into_iter().map(|(_, p)| p).collect())
            })
            .collect()
    }

    /// The running scenes' started package actions, a row per package (scenes.rs `scene_package_rows`): (quest, actor, package).
    pub fn scene_package_rows(&self) -> Vec<(u32, u32, u32)> {
        self.scenes.as_ref().map(|s| s.scene_package_rows(&self.model)).unwrap_or_default()
    }

    /// (mq-run round 225) The running scenes' package actions in their phase span, done or not (scenes.rs `scene_package_span_rows`):
    /// the attacks blows.rs lands. SK_SCENE_BLOW_SPAN=0: the started, not done rows, as before.
    pub fn scene_attack_rows(&self) -> Vec<(u32, u32, u32)> {
        if std::env::var("SK_SCENE_BLOW_SPAN").is_ok_and(|v| v == "0") {
            return self.scene_package_rows();
        }
        self.scenes.as_ref().map(|s| s.scene_package_span_rows(&self.model)).unwrap_or_default()
    }

    /// (r651) The actors a playing scene has on a package now: a package action whose phases hold the scene's phase, done or not (the
    /// engine runs the package action until its last phase ends; scenes.rs `scene_package_span_rows`). storyactors.rs
    /// `scene_package_seat`: that package, not the seat the actor's ordinary package left in the ledger, decides where it is.
    pub fn scene_package_actors(&self) -> BTreeSet<u32> {
        self.scenes.as_ref().map(|s| s.scene_package_span_rows(&self.model).into_iter().map(|r| r.1).collect()).unwrap_or_default()
    }

    /// (mq-run round 225) Does a repeat-firing attack that always hits and does damage kill this actor (blows.rs)? Alive and mortal as
    /// the scripts left it (not essential, protected or invulnerable), at any health: the shots go on until it dies.
    pub fn repeat_kills(&self, r: u32) -> bool {
        use crate::papyrus::model::Flag;
        !self.is_dead(r) && !self.keeps_alive(r) && !self.model.actor_flag_now(r, 0x8000_0000, Flag::Invulnerable)
    }

    /// Does one landed blow kill this actor (blows.rs)? It is alive, mortal (not essential, protected or invulnerable as the scripts
    /// left it, else as the plugin flags it) and a script left its health at `blows::LETHAL_HEALTH` or less (MQ206 82's Fragment_66:
    /// Gormlaith's SetEssential(false) and SetActorValue("health", 1)). The server models no attack's damage, only this blow.
    /// Is the reference's death refused as the scripts left it: essential (ACBS 0x2) or protected (0x800)? The engine's essential goes into
    /// its bleedout at no health instead (fights.rs `kept`: mq-run round 99, MQ206's Alduin, essential, fought at the Throat of the World).
    pub fn keeps_alive(&self, r: u32) -> bool {
        use crate::papyrus::model::Flag;
        let m = &self.model;
        m.actor_flag_now(r, 0x2, Flag::Essential) || m.actor_flag_now(r, 0x800, Flag::Protected)
    }

    pub fn one_blow_kills(&self, r: u32) -> bool {
        use crate::papyrus::model::Flag;
        let m = &self.model;
        !self.is_dead(r)
            && !m.actor_flag_now(r, 0x2, Flag::Essential)
            && !m.actor_flag_now(r, 0x800, Flag::Protected)
            && !m.actor_flag_now(r, 0x8000_0000, Flag::Invulnerable)
            && m.scripted_av(r, "health").is_some_and(|h| h <= crate::blows::LETHAL_HEALTH)
    }

    /// (mq-run round 203) The server's conversation with `npc` ended (talk.rs `end`; the replay's conversation end): a ForceGreet scene
    /// action on it is done (Model::talk_ends), whatever speaker the games' line reports named.
    /// SK_CONV_END_GREET=0: off (only a line report naming the actor ends it, as before).
    pub fn conversation_ended(&mut self, npc: u32) {
        if std::env::var("SK_CONV_END_GREET").is_ok_and(|v| v == "0") {
            return;
        }
        self.model.conversation_ended(npc);
    }

    /// (mq-run round 196) package -> the quest that runs it: a running scene's started package action (its scene's quest) over a
    /// running quest's alias package. forcegreet.rs decides each package's conditions in that quest (`ForceGreets::quests`).
    /// (r494) The quest a command's root fragment belongs to (`Call::root`): a scene fragment's scene's, a package fragment's
    /// package's; 0 for anything else or when the data does not say.
    pub fn root_quest(&self, root: &crate::papyrus::model::Root) -> u32 {
        use crate::papyrus::model::RootKind;
        match root.kind() {
            RootKind::Scene => self.model.world.scene_quests.get(&root.form).copied().unwrap_or(0),
            RootKind::Package => self.model.package_quest(root.form),
            _ => 0,
        }
    }

    pub fn package_quests(&self) -> BTreeMap<u32, u32> {
        let mut out = BTreeMap::new();
        for (&qf, _) in self.model.quests.iter().filter(|(_, q)| q.running) {
            if let Some(b) = self.model.bindings.get(&qf) {
                for pkgs in b.alias_packages.values() {
                    for &p in pkgs {
                        out.insert(p, qf);
                    }
                }
            }
        }
        for (q, _, p) in self.scene_package_rows() {
            out.insert(p, q);
        }
        out
    }

    /// The running scenes' started package actions (scenes.rs `scene_packages`): (actor, packages).
    pub fn scene_packages(&self) -> Vec<(u32, Vec<u32>)> {
        self.scenes.as_ref().map(|s| s.scene_packages(&self.model)).unwrap_or_default()
    }

    /// The story NPCs whose packages forcegreet.rs decides, each with its package stack as the engine orders it: a running scene's
    /// package action first (it is the actor's package while it runs), then its alias packages (`alias_actors`). Irileth's
    /// MQ102IrilethForcegreetPlayer 000D39C4 is MQ102DragonsreachScene's action (phases 1-5), not an alias package: without the scene's
    /// stack the server never greeted from it and MQ102 90 (her greeting's choice, topic 000D398B) waited on a game (mq-run round 44).
    pub fn package_actors(&self) -> Vec<(u32, Vec<u32>)> {
        let mut out = self.alias_actors();
        for (actor, pkgs) in self.scene_packages().into_iter().filter(|a| !self.dead_stays(a.0)) {
            match out.iter_mut().find(|o| o.0 == actor) {
                Some(o) => {
                    let rest: Vec<u32> = o.1.iter().copied().filter(|p| !pkgs.contains(p)).collect();
                    o.1 = pkgs.into_iter().chain(rest).collect();
                }
                None => out.push((actor, pkgs)),
            }
        }
        out.sort_by_key(|o| o.0);
        out
    }

    /// --seed-saves (savefile.rs): the story's actors where the checkpoint's saves have them, before any game reports (the saves voted, so a
    /// first owner's report no longer stands in for them: Model::set_live_positions' one exception needs no `ref_cell`). Returns how many.
    pub fn seed_places(&mut self, seeds: &crate::savefile::Seeds) -> usize {
        let mut n = 0;
        for (&form, p) in &seeds.places {
            if self.model.world.refs.contains_key(&form) && !self.model.ref_cell.contains_key(&form) && self.model.place_in(form, p.space, p.pos) {
                n += 1;
            }
        }
        n
    }

    /// (mq-run round 204) The story's part of the checkpoint's server world (savefile.rs `ServerWorld`, `server_world.txt`): every placed
    /// actor the story has touched -- one a script or a scene moved (`ref_cell` / `ref_pos`), one a running quest's alias holds, one whose
    /// state a script or a ledgered event changed (enabled, dead, ...) -- at `ref_place` (no heading: the story keeps none), with its
    /// enabled and dead flags; and every running quest's alias fills (runtime references included, as numbers). Not here: the runtime
    /// actors' places (each game has its own FF copy; round 198's restore remakes the server's), scenes and timers (the ledger and
    /// timers.txt), and actors the story never touched (they stay where their placement or the saves' vote has them).
    pub fn server_world(&self) -> crate::savefile::ServerWorld {
        use crate::savefile::{Place, ServerActor, ServerWorld, SERVER_WORLD_VERSION};
        let m = &self.model;
        let mut forms: std::collections::BTreeSet<u32> = m.ref_cell.keys().chain(m.ref_pos.keys()).chain(m.refs.keys()).copied().collect();
        let mut fills = Vec::new();
        for (&q, qs) in m.quests.iter().filter(|(_, qs)| qs.running) {
            for (&a, &r) in &qs.fills {
                fills.push((q, a, r));
                forms.insert(r);
            }
        }
        let mut actors = std::collections::BTreeMap::new();
        for f in forms {
            if f == PLAYER_REF || !m.world.refs.contains_key(&f) || !self.is_actor(f) {
                continue;
            }
            let Some((space, pos)) = m.ref_place(f) else { continue };
            actors.insert(f, ServerActor { place: Place { space, pos, yaw: 0.0 }, yaw_known: false, enabled: self.ref_enabled(f), dead: self.is_dead(f) });
        }
        // Only a take decided by the server survives a restart. An inventory report
        // can describe an item of the same base without proving which alias supplied it.
        let mut taken = Vec::new();
        if crate::savefile::restore_alias_takes_on() {
            for &(q, a, r) in &fills {
                if self.items_taken.contains(&r) && m.created_actor(r).is_none() {
                    if let Some((cq, ca, base)) = m.created_ref(r) {
                        if (q, a) == (cq, ca) {
                            taken.push((q, a, base));
                        }
                    }
                }
            }
        }
        // (r1025, SK_CREATED_AT_START) the quests' created actors, by their alias: the loading server remakes them under other numbers
        let mut created = Vec::new();
        for r in m.created_at_start.then(|| m.created_alias_actors()).into_iter().flatten() {
            let (Some((quest, alias, base)), Some((space, pos))) = (m.created_actor(r), m.created_place(r)) else { continue };
            created.push(crate::savefile::ServerCreated { quest, alias, base, place: Place { space, pos, yaw: 0.0 }, enabled: self.ref_enabled(r), dead: self.is_dead(r) });
        }
        ServerWorld { version: SERVER_WORLD_VERSION, actors, fills, taken, created, dead_known: crate::savefile::saved_dead_on() }
    }

    /// Restore only the one-take guard. Inventory counts have their own ledger.
    /// Running the take event here could give an item back after a hand-in or advance a quest twice.
    pub fn restore_alias_takes(&mut self, w: &crate::savefile::ServerWorld) -> usize {
        if w.taken.is_empty() || !crate::savefile::restore_alias_takes_on() {
            return 0;
        }
        self.model.fill_created_items();
        let filled: BTreeSet<_> = w.fills.iter().filter(|x| x.2 != 0).map(|&(q, a, _)| (q, a)).collect();
        let saved: BTreeSet<_> = w.taken.iter().copied().filter(|&(q, a, _)| filled.contains(&(q, a))).collect();
        let before = self.items_taken.len();
        for (q, a, r, base) in self.created_items(0) {
            if saved.contains(&(q, a, base)) {
                self.items_taken.insert(r);
            }
        }
        self.items_taken.len() - before
    }

    /// (round 204) After a seed load from a checkpoint with the server's world: where the restored story differs from it (an actor's
    /// enabled or dead flag, a running quest's alias fill), a line each. The places themselves were taken (`seed_places`); these are
    /// not applied (the restore rebuilt them from the ledger: round 198), only said, so a restore that rebuilds them otherwise is seen.
    pub fn server_world_differences(&self, w: &crate::savefile::ServerWorld) -> Vec<String> {
        let mut out = Vec::new();
        for (&f, a) in &w.actors {
            if !self.model.world.refs.contains_key(&f) {
                continue;
            }
            let (en, dead) = (self.ref_enabled(f), self.is_dead(f));
            if en != a.enabled || dead != a.dead {
                out.push(format!("{f:08X}: the server's world had it enabled {} dead {}; the restored story has enabled {en} dead {dead}", a.enabled, a.dead));
            }
        }
        for &(q, alias, r) in &w.fills {
            let now = self.alias_fill(q, alias);
            // (a runtime reference is renumbered by the restore's own PlaceAtMe: only whether the alias holds one is compared)
            let same = match now {
                Some(n) => n == r || (n >= 0xFD00_0000 && r >= 0xFD00_0000),
                None => false,
            };
            if !same {
                out.push(format!("{q:08X} alias {alias}: the server's world had {r:08X}; the restored story has {}", now.map_or("none".into(), |n| format!("{n:08X}"))));
            }
        }
        out
    }

    /// (mq-run round 209) After a seed load from a checkpoint with the server's world: its actors' enabled and dead flags are taken
    /// over the restore's (the server's own record at the checkpoint, which no ledger of stages implies when a script's event or the
    /// sim, not a stage, made it). Alias fills are not taken (only compared). `SK_SEED_SERVER_WORLD_FLAGS=0`: compared only, as round
    /// 204. Returns a line per flag changed.
    pub fn apply_server_world_flags(&mut self, w: &crate::savefile::ServerWorld) -> Vec<String> {
        let mut out = Vec::new();
        for (&f, a) in &w.actors {
            if !self.model.world.refs.contains_key(&f) {
                continue;
            }
            let (en, dead) = (self.ref_enabled(f), self.is_dead(f));
            if en == a.enabled && dead == a.dead {
                continue;
            }
            let r = self.model.refs.entry(f).or_default();
            r.enabled = a.enabled;
            r.dead = a.dead;
            if en != a.enabled {
                self.model.follow_enable_parent(f, a.enabled, false); // (state only: the games' saves have theirs)
            }
            out.push(format!("{f:08X}: enabled {en} -> {}, dead {dead} -> {} (the server's world)", a.enabled, a.dead));
        }
        out
    }

    /// (r653) After a seed load from a checkpoint with the server's world: its running quests' alias fills are taken where the restore
    /// left the alias empty or filled it otherwise. The restore fills no alias itself (an alias fills on first ask, `Model::fill`), so
    /// without this every fill the exporting server held was re-made by the fill rule on its first ask after the load, and a fill the
    /// rule makes otherwise (the checkpoint's other actor, a stand-in) named another actor than the one the games and the export had.
    /// Not taken, each counted in the summary: a runtime reference (FD/FF: the restore's own PlaceAtMe renumbers them, so the number
    /// names nothing here; the fill rule re-makes it), a quest the restored story does not run, a form the server knows neither as a placed reference nor as a location.
    /// `SK_SEED_SERVER_WORLD_FILLS=0` (main.rs): none taken (compared only, as round 204). Returns (a line per fill taken, a summary).
    pub fn apply_server_world_fills(&mut self, w: &crate::savefile::ServerWorld) -> (Vec<String>, String) {
        let mut out = Vec::new();
        let (mut same, mut runtime, mut not_running, mut unknown) = (0usize, 0usize, 0usize, 0usize);
        for &(q, alias, r) in &w.fills {
            let now = self.alias_fill(q, alias);
            if now == Some(r) {
                same += 1;
                continue;
            }
            if r >= 0xFD00_0000 && !self.model.world.refs.contains_key(&r) {
                runtime += 1;
                continue;
            }
            if !self.model.quests.get(&q).is_some_and(|x| x.running) {
                not_running += 1;
                continue;
            }
            // (a placed reference, or a location: a location alias's fill, `forced location` / `alias location` in Model::fill)
            let w_ = &self.model.world;
            let known = r == PLAYER_REF || w_.refs.contains_key(&r) || w_.parent_location.contains_key(&r) || w_.types.get(&r).is_some_and(|t| t == "LCTN");
            if !known {
                unknown += 1;
                continue;
            }
            let qs = self.model.quests.entry(q).or_default();
            qs.fills.insert(alias, r);
            qs.unfillable.remove(&alias);
            out.push(format!("{q:08X} alias {alias}: {} -> {r:08X} (the server's world)", now.map_or("none".into(), |n| format!("{n:08X}"))));
        }
        let taken = out.len();
        out.extend(self.apply_server_world_created(w));
        let summary = format!(
            "{} alias fills taken; not taken: {same} the same already, {runtime} runtime references (the restore remakes them), {not_running} of quests the restored story does not run, {unknown} forms the server does not hold",
            taken
        );
        (out, summary)
    }

    /// (r1025, SK_CREATED_AT_START) After a restore and the saved world's fills: the created actors a running quest still lacks are made (their
    /// markers are filled now), and each takes what the checkpoint had of it by (quest, alias): enabled, dead, where. Not one the campaign's
    /// runtime record has placed already (`apply_bodies`: written every second, this every ten). A checkpoint with no `C` line leaves
    /// each as the restore made it. Returns a line per actor changed, and one for those made.
    pub fn apply_server_world_created(&mut self, w: &crate::savefile::ServerWorld) -> Vec<String> {
        let mut out = Vec::new();
        if !self.model.created_at_start {
            return out;
        }
        let made = self.model.create_missing_actors();
        if made > 0 {
            out.push(format!("{made} created actors made, their markers filled from the server's world (SK_CREATED_AT_START)"));
        }
        for c in &w.created {
            let Some(r) = self.model.quests.get(&c.quest).filter(|q| q.running).and_then(|q| q.fills.get(&c.alias)).copied() else { continue };
            if self.model.created_actor(r) != Some((c.quest, c.alias, c.base)) || self.record_made.contains(&r) {
                continue;
            }
            let was = (self.ref_enabled(r), self.is_dead(r));
            let moved = self.model.created_place(r).is_none_or(|(s, p)| s != c.place.space || p != c.place.pos) && self.model.place_in(r, c.place.space, c.place.pos);
            if was == (c.enabled, c.dead) && !moved {
                continue;
            }
            let switched = c.enabled == self.model.initially_off(c.quest, c.alias); // (not as its record starts it: a script's word)
            let s = self.model.refs.entry(r).or_default();
            (s.enabled, s.dead, s.switched) = (c.enabled, c.dead, s.switched || switched);
            out.push(format!("{r:08X} ({:08X} alias {}): enabled {} -> {}, dead {} -> {}{} (the server's world)", c.quest, c.alias, was.0, c.enabled, was.1, c.dead, if moved { ", moved to its place" } else { "" }));
        }
        out
    }

    /// (r544) At a server restart: the campaign's ledgered deaths (state.txt's `death` facts with a value, statepipe `facts_of`) taken
    /// onto the rebuilt story's model as state only (`dead`; their OnDeath ran before the restart). `restore` rebuilds the model from
    /// the done stages' fragments, so a death in the server's fight or a game's accepted kill was lost there, and GetDead / GetDeadCount
    /// (stage entries, alias fills, dialogue) read it as alive. A runtime reference only when the restart kept its number (r1037).
    /// Never revives. Returns the references taken.
    pub fn adopt_ledger_deaths(&mut self, deaths: &[u32]) -> Vec<u32> {
        let mut out = Vec::new();
        for &f in deaths {
            // (r1037) a created one too when the restart kept its number
            let theirs = self.model.world.refs.contains_key(&f) || self.numbers_kept() && is_story_made(f) && self.runtime_alias_actor(f).is_some();
            if !theirs || self.is_dead(f) {
                continue;
            }
            self.model.refs.entry(f).or_default().dead = true;
            out.push(f);
        }
        out
    }

    /// Where the server knows a reference is: (its space, position) -- where its scripts moved it, else where it was placed.
    pub fn ref_place(&self, r: u32) -> Option<(u32, [f32; 3])> {
        // (round 132: a runtime alias actor where it was made, as runtime_place has it: MQ301's soldiers at aliases 5-7's markers)
        self.model.ref_place(r).or_else(|| self.runtime_alias_actor(r).and_then(|_| self.model.created_place(r)))
    }

    /// A reference's editor location as a place: where the plugin placed it (space, position), whatever its scripts did since (the
    /// engine's `Actor::GetEditorLocation`, PLDT type 3 "near editor location"). None for a runtime reference or one not exported.
    pub fn editor_place(&self, r: u32) -> Option<(u32, [f32; 3])> {
        let placed = self.model.world.refs.get(&r)?;
        let space = self.model.world.cells.get(&placed.cell).map_or(placed.cell, |c| if c.interior || c.world == 0 { placed.cell } else { c.world });
        Some((space, placed.pos))
    }

    /// (r1122) Has the story moved this character: is its record of it anywhere but where the data places it (another space, or 1 unit or more
    /// off)? True too when either is unknown. A bool by design, never the place: the record does not follow a character a region walks, so
    /// nothing outside may take it for where he is (tests/r1075_owner_reads.rs); ask main.rs `npc_server_place` for that.
    pub fn story_has_moved(&self, r: u32) -> bool {
        match (self.ref_place(r), self.editor_place(r)) {
            (Some((s, p)), Some((home, at))) => s != home || (0..3).any(|i| (p[i] - at[i]).abs() >= 1.0),
            _ => true,
        }
    }

    /// A reference's place and its linked reference without a keyword (0: none): a patrol's next marker (flyers.rs `route`).
    pub fn ref_link(&self, r: u32) -> Option<(u32, [f32; 3], u32)> {
        let (space, at) = self.model.ref_place(r)?;
        let link = self.model.world.refs.get(&r).and_then(|x| x.links.iter().find(|&&(kw, _)| kw == 0)).map_or(0, |&(_, t)| t);
        Some((space, at, link))
    }

    /// (r581) A reference's linked references with their keywords (world.txt R: (keyword, reference); keyword 0: none).
    pub fn ref_links(&self, r: u32) -> Vec<(u32, u32)> {
        self.model.world.refs.get(&r).map(|x| x.links.iter().map(|&(k, t)| (k, t)).collect()).unwrap_or_default()
    }

    /// The reference a quest's alias has, filled or forced (the plugin's ALFR), whether the quest runs yet or not (0: none).
    pub fn start_fill(&self, quest: u32, alias: i32) -> u32 {
        self.model.start_fill(quest, alias)
    }

    /// (r703, objtargets.rs) Every filled alias of a quest and whether its reference is an actor: (alias, reference, actor).
    pub fn alias_fills(&self, quest: u32) -> Vec<(i32, u32, bool)> {
        self.model.quests.get(&quest).map_or_else(Vec::new, |q| q.fills.iter().filter(|(_, &r)| r != 0).map(|(&a, &r)| (a, r, self.is_actor(r))).collect())
    }

    /// The reference the running quest's alias holds (None: not filled).
    pub fn alias_fill(&self, quest: u32, alias: i32) -> Option<u32> {
        self.model.quests.get(&quest).and_then(|q| q.fills.get(&alias).copied())
    }

    /// (mq-run round 149) The person a game's Talk names by (quest, alias) (talk.rs `talk_aliases`): the reference the running quest's
    /// alias holds on the server, else its forced fill, when it is an actor (a placed one, or a runtime one round 132 names); None for
    /// an alias that holds nothing here, the player, or a thing.
    pub fn alias_actor(&self, quest: u32, alias: i32) -> Option<u32> {
        let r = self.alias_fill(quest, alias).filter(|&r| r != 0).unwrap_or_else(|| self.start_fill(quest, alias));
        (r != 0 && r != PLAYER_REF && (self.is_actor(r) || self.runtime_alias_actor(r).is_some())).then_some(r)
    }

    /// Whether the scripts left the reference `form` enabled (true for one they never touched).
    /// Is a reference enabled: as a script left it, else as the plugin places it (initially disabled: off). mq-run round 16, leg 6
    /// (batch-1122-0349): the Sleeping Giant's room trigger 0003FB03 starts disabled and MQ106 10's Fragment_0 enables it; the server
    /// had it on at MQ106 5, the host walked into the room, and its scripts set 20 (MQ106InnRoomTriggerScript) and 25
    /// (defaultSetStageOnEnter: the player and Delphine inside) with no room rented.
    pub fn ref_enabled(&self, form: u32) -> bool {
        self.model.refs.get(&form).map_or(!self.model.world.initially_disabled.contains(&form), |s| s.enabled)
    }

    /// How many placed references start disabled (world.txt D lines, or the --activate-parents file's): 0 is an old catalogue.
    pub fn initially_disabled(&self) -> usize {
        self.model.world.initially_disabled.len()
    }

    /// (r591) The reference a quest's alias is forced to (plugin ALFR), if any.
    pub fn forced_alias_ref(&self, quest: u32, alias: i32) -> Option<u32> {
        self.model.bindings.get(&quest).and_then(|b| b.forced_refs.get(&alias).copied()).filter(|&r| r != 0)
    }

    /// The placed trigger volumes the story listens to (storytrig.rs): every reference with a box or sphere primitive (world.txt XP)
    /// and a script on it or its base, with the space it is in (its worldspace, or its cell for an interior), its position (the
    /// volume's centre) and rotation (radians), and its primitive.
    pub fn trigger_volumes(&self) -> Vec<(u32, u32, [f32; 3], [f32; 3], ([f32; 3], bool))> {
        let w = &self.model.world;
        // (r591, SK_STORY_STRICT) ... and a volume a quest's scripted alias is forced to (ALFR): its OnTriggerEnter is the alias
        // script's (sk-papyrus host.rs `send_all` reaches the alias of a running quest). SolitudeOpening's OpenningSceneStartTrigger
        // 1-4 (defaultSetStageAliasScript, stage 10): before this only a game's engine heard them and its report started the scene.
        let alias_held: std::collections::BTreeSet<u32> = self
            .model
            .bindings
            .values()
            .flat_map(|b| b.forced_refs.iter().filter(|(a, _)| b.alias_scripts.get(*a).is_some_and(|s| !s.is_empty())).map(|(_, &r)| r))
            .collect();
        let mut out = Vec::new();
        for (&f, &prim) in &w.primitives {
            let Some(r) = w.refs.get(&f) else { continue };
            if !w.scripts.contains_key(&f) && !w.scripts.contains_key(&r.base) && !alias_held.contains(&f) {
                continue;
            }
            let space = w.cells.get(&r.cell).map_or(r.cell, |c| if c.interior || c.world == 0 { r.cell } else { c.world });
            out.push((f, space, r.pos, r.rot, prim));
        }
        // (r955, racks.rs, SK_RACK_TRIGGERS) the weapon racks' boxes: the mesh's phantom, no primitive of the reference's
        if crate::racks::on() {
            for (&f, r) in w.refs.iter() {
                let Some((local, half)) = crate::racks::box_of(r.base) else { continue };
                if w.primitives.contains_key(&f) || !w.scripts.get(&r.base).is_some_and(|s| s.iter().any(|n| n.eq_ignore_ascii_case(crate::racks::TRIGGER_SCRIPT))) {
                    continue;
                }
                let space = w.cells.get(&r.cell).map_or(r.cell, |c| if c.interior || c.world == 0 { r.cell } else { c.world });
                out.push((f, space, crate::racks::centre(r.pos, r.rot, local), r.rot, (half, false)));
            }
        }
        out
    }

    /// (r955, racks.rs) Is this reference a weapon rack's trigger the server runs?
    pub fn is_rack(&self, form: u32) -> bool {
        crate::racks::on() && self.model.world.refs.get(&form).is_some_and(|r| crate::racks::box_of(r.base).is_some())
    }

    /// (r955, racks.rs) The weapons the racks' own scripts have laid on them (the activator's PlayersDroppedWeapon, a restored record's
    /// variables): (item, the rack's trigger). An item the server has disabled hangs on none.
    pub fn racks_laid(&self) -> Vec<(u32, u32)> {
        if !crate::racks::on() {
            return Vec::new();
        }
        let w = &self.model.world;
        let mut out: Vec<(u32, u32)> = Vec::new();
        for (&f, r) in w.refs.iter().filter(|(_, r)| crate::racks::box_of(r.base).is_some()) {
            for &(_, act) in &r.links {
                if let Some(item) = self.vm.script_ref(act, crate::racks::ACTIVATOR_SCRIPT, crate::racks::LAID_VAR).filter(|&i| i != 0 && self.ref_enabled(i)) {
                    out.push((item, f));
                }
            }
        }
        out.sort_unstable();
        out
    }

    /// A player crossed a story trigger volume (storytrig.rs): OnTriggerEnter / OnTriggerLeave on its scripts and its aliases' with the
    /// player as the action reference (host.rs `trigger`), `count` the players inside after it. The outcome is what they did.
    pub fn trigger(&mut self, volume: u32, enter: bool, count: u32, now: f64) -> Outcome {
        self.trigger_by(volume, PLAYER_REF, enter, count, now)
    }

    /// The same for any body: `who` the action reference (a player: PLAYER_REF; an NPC the server moves: its reference, storytrig.rs
    /// `npc_pose`), `count` the bodies inside after it.
    pub fn trigger_by(&mut self, volume: u32, who: u32, enter: bool, count: u32, now: f64) -> Outcome {
        self.vm.clock().set(now);
        let unbound = self.vm.stats.unbound;
        if !enter && !self.ref_enabled(volume) && disabled_trigger_silent_on() {
            println!("story: trigger {volume:08X} is disabled: {who:08X}'s leave runs no script (SK_DISABLED_TRIGGER_SILENT)");
            if disabled_box_empty_on() {
                self.model.trigger_counts.insert(volume, 0);
                let n = self.vm.empty_trigger(&mut self.model, volume);
                if n > 0 {
                    println!("story: trigger {volume:08X} is disabled: nobody is in it now, {n} script(s)' count emptied, none run (SK_DISABLED_BOX_EMPTY)");
                }
            }
            return Outcome::default();
        }
        crate::papyrus::host::trigger(&mut self.model, &mut self.vm, volume, who, enter, count);
        self.collect(unbound, None)
    }

    /// The server granted a player's activation of `target` (arbitration `act`): OnActivate on its scripts and aliases' (host.rs
    /// `activated`). The outcome is what they did.
    pub fn activated(&mut self, target: u32, now: f64) -> Outcome {
        self.vm.clock().set(now);
        let unbound = self.vm.stats.unbound;
        // (round 508b) a lever and its gate: the children first, their flips the server's act2 facts (main.rs `act2_flips`)
        crate::papyrus::host::player_activates(&mut self.model, &mut self.vm, target, PLAYER_REF);
        self.collect(unbound, None)
    }

    /// (r850) The actor `by` activated `target` by its package's Activate procedure, `n` times (a region's runner, AI.md 17.6: the engine's
    /// `ActivateRef(target, actor, 1, object, n)`): its activate children, then its OnActivate(by).
    pub fn activated_by(&mut self, target: u32, by: u32, n: i32, now: f64) -> Outcome {
        self.vm.clock().set(now);
        let unbound = self.vm.stats.unbound;
        for _ in 0..n.clamp(0, 16) {
            crate::papyrus::host::activate_ref(&mut self.model, &mut self.vm, target, by);
        }
        self.collect(unbound, None)
    }

    /// (r586) A rotor's face on the server's VM: its script's state `positionNN` -> NN; `Some(0)` while it turns (`busy`); None when no
    /// script of `form` is in a `position` or `busy` state (not a rotor, or its cell not loaded on the server).
    pub fn rotor_face(&self, form: u32) -> Option<i32> {
        self.vm
            .states_of(form)
            .into_iter()
            .find_map(|(_, st)| if st == "busy" { Some(0) } else { st.strip_prefix("position").and_then(|n| n.parse().ok()) })
            .or_else(|| self.oculory_face(form))
    }

    /// (r610) The Tower of Mzark's oculory (DA04, leg 10d): the armillary 000A0332 (DA04ArmillaryScript, property currentPos 1..6) and
    /// the hub 000A0334 (DA04HubScript, variable currentPos 1..4) keep their position in a variable, not a `positionNN` state. Their
    /// position on the server's VM is their face (set by OnLoad to 1; -1 before the cell loaded: None), so the one presser reads the
    /// server's count after each press (gym/skill_sequence.py), never its own. `SK_OCULORY_FACES=0`: off.
    pub fn oculory_face(&self, form: u32) -> Option<i32> {
        if std::env::var("SK_OCULORY_FACES").is_ok_and(|v| v == "0") {
            return None;
        }
        let v = self.vm.script_int(form, "da04armillaryscript", "::currentpos_var").or_else(|| self.vm.script_int(form, "da04hubscript", "currentpos"))?;
        (v > 0).then_some(v)
    }

    /// (r612, tests) The state of each script instance on reference `form` (script name, state; lower-case, sorted by script).
    pub fn script_states(&self, form: u32) -> Vec<(String, String)> {
        self.vm.states_of(form)
    }

    /// (r610) The references `form` activates as their activate parent (a button's armillary): the server's faces to tell after a press.
    pub fn activate_children_of(&self, form: u32) -> Vec<u32> {
        self.model.world.activate_parents.iter().filter(|(_, ps)| ps.contains(&form)).map(|(&k, _)| k).collect()
    }

    /// A player opened the door `target` (the state pipeline took it closed -> open): its OnOpen on the server (host.rs `opened`).
    /// (mq-run round 247) Where a placed reference is: its space (its worldspace, or its cell for an interior) and position; None when the
    /// catalogue does not place it (statepipe.rs `dest_check`).
    pub fn placed_ref(&self, form: u32) -> Option<(u32, [f32; 3])> {
        let w = &self.model.world;
        let r = w.refs.get(&form)?;
        let space = w.cells.get(&r.cell).map_or(r.cell, |c| if c.interior || c.world == 0 { r.cell } else { c.world });
        Some((space, r.pos))
    }

    /// (mq-run round 247) The ledger took a destructible's stage from `was` to `now_stage`: OnDestructionStageChanged(old, new) on its
    /// scripts and its aliases', once per stage passed (host.rs `destruction_changed`).
    pub fn destruction_changed(&mut self, target: u32, was: i32, now_stage: i32, now: f64) -> Outcome {
        self.vm.clock().set(now);
        let unbound = self.vm.stats.unbound;
        crate::papyrus::host::destruction_changed(&mut self.model, &mut self.vm, target, was, now_stage);
        self.collect(unbound, None)
    }

    pub fn opened(&mut self, target: u32, now: f64) -> Outcome {
        self.vm.clock().set(now);
        let unbound = self.vm.stats.unbound;
        crate::papyrus::host::opened(&mut self.model, &mut self.vm, target, PLAYER_REF);
        self.collect(unbound, None)
    }

    /// The server granted a player's take of the placed item `item` (arbitration `take` / `quest`): OnContainerChanged on the item's
    /// scripts and aliases', OnItemAdded on the player's (host.rs `taken`). A reference the export does not place is ignored.
    pub fn taken(&mut self, item: u32, now: f64) -> Outcome {
        // (round 128: or a reference a created alias made: MQ303's staff, its alias's OnContainerChanged sets 220)
        let base = self.model.world.refs.get(&item).map(|r| r.base).or_else(|| self.model.created_ref(item).map(|c| c.2));
        let Some(base) = base else { return Outcome::default() };
        self.vm.clock().set(now);
        let unbound = self.vm.stats.unbound;
        // (mq-run round 210) the take puts the item in the player's container, so the record counts it on the player before its
        // events run, as the engine's does: GetItemCount in a line's conditions (MQ103 180, Farengar's 000D50E1: GetItemCount
        // Dragonstone 000DF202 >= 1 on the player) and in the scripts. Before, a granted take ran OnContainerChanged but left the
        // count 0, so the line that hands the stone over stayed false on the server. SK_TAKEN_COUNTS=0 is the off-switch.
        if std::env::var("SK_TAKEN_COUNTS").map_or(true, |v| v != "0") {
            let have = self.model.refs.entry(PLAYER_REF).or_default().items.entry(base).or_insert(0);
            *have = have.saturating_add(1);
        }
        crate::papyrus::host::taken(&mut self.model, &mut self.vm, item, base, PLAYER_REF);
        self.collect(unbound, None)
    }

    /// The running quests' runtime-created items (aliases the plugin fills by Create Reference to Object, bindings.txt `N`: MQ303's
    /// staff, alias 5 from 0004DE5B) whose base is `base` (0: any base), not yet taken: (quest, alias, the server's reference, base).
    /// Each game's engine makes its own copy (an FF id of its own), so no game can name one by id; the server's is the one.
    pub fn created_items(&self, base: u32) -> Vec<(u32, i32, u32, u32)> {
        let mut v = Vec::new();
        for (&q, qs) in self.model.quests.iter().filter(|(_, q)| q.running) {
            for (&a, &r) in &qs.fills {
                if r == 0 || self.items_taken.contains(&r) {
                    continue;
                }
                let Some((cq, ca, b)) = self.model.created_ref(r) else { continue };
                if cq != q || ca != a || (base != 0 && b != base) || self.model.created_actor(r).is_some() {
                    continue;
                }
                v.push((q, a, r, b));
            }
        }
        v
    }

    /// A party member's take of a runtime-created quest item, granted once by the server (mq-run round 131): named by its quest and
    /// alias (`alias` Some: the arbitration's `qa:<quest>:<alias>` key, a world pickup) or by its base out of a container (`alias`
    /// None, `quest` 0: a looted body's `taken` detail, `<base>:-1q`). The server's own reference's take runs its scripts and its
    /// aliases' (`taken`: MQ303 alias 5's defaultSetStageAliasScript sets 220), once: a second take of the same one (another game's
    /// copy, a retry, a report after the grant) is None. Returns (the server's reference, its base, what the scripts did).
    pub fn created_item_taken(&mut self, quest: u32, alias: Option<i32>, base: u32, now: f64) -> Option<(u32, u32, Outcome)> {
        // (round 173) the items the engine made at the quests' starts exist here too, asked for or not
        self.model.fill_created_items();
        let pick = match alias {
            Some(a) => {
                let r = self.alias_fill(quest, a)?;
                if self.items_taken.contains(&r) {
                    return None;
                }
                let (cq, ca, b) = self.model.created_ref(r)?;
                (cq == quest && ca == a && self.model.created_actor(r).is_none()).then_some((r, b))?
            }
            None => self.created_items(base).into_iter().find(|c| quest == 0 || c.0 == quest).map(|c| (c.2, c.3))?,
        };
        self.items_taken.insert(pick.0);
        let out = self.taken(pick.0, now);
        Some((pick.0, pick.1, out))
    }

    /// (mq-run round 173) A party member looted `base` out of `container` (a body's or a chest's inventory: arbitration `cont`'s
    /// `taken` detail): the take of the server's created item of that base, once. An item the quest made In a reference's inventory
    /// (ALCA "In": MQ103's Dragonstone in the barrow's boss) comes only out of that reference; an item made In another one is not
    /// this take (a modified client naming the base from any chest gets nothing). The rest as `created_item_taken`.
    /// (mq-run round 429) The rule, for every created item: the take is granted only out of the inventory the server's item is in
    /// (`Model::container_of`: the reference it was made In, or the one a script's AddItem moved it to). An item in no inventory
    /// (made At a reference: a world pickup, the arbitration's `qa:` key) is no container's to give; before, such a one went to
    /// the first container named with its base (MS13's Golden Claw 00039647, made In Arvel, off any body: the old catalogues carry
    /// no In flag, `Model::load_created_in`). And an actor's inventory is looted off its body: while the holder lives, nothing.
    pub fn created_item_looted(&mut self, container: u32, base: u32, now: f64) -> Option<(u32, u32, Outcome)> {
        self.model.fill_created_items();
        let pick = self.created_items(base).into_iter().find(|c| self.model.container_of(c.2) == Some(container)).map(|c| (c.2, c.3))?;
        if self.model.world.types.get(&self.model.base_of(container)).is_some_and(|t| t == "NPC_") && !self.is_dead(container) {
            return None;
        }
        self.items_taken.insert(pick.0);
        let out = self.taken(pick.0, now);
        Some((pick.0, pick.1, out))
    }

    /// (r723, bodyloot.rs) Whether `r` is an actor (its base an NPC_ record), whose inventory is looted off its body.
    pub fn is_actor_ref(&self, r: u32) -> bool {
        self.model.world.types.get(&self.model.base_of(r)).is_some_and(|t| t == "NPC_")
    }

    /// (r723, bodyloot.rs) The running quests' created items the server's model has In `holder`'s inventory and nobody has taken:
    /// (quest, alias, the server's reference, base). The engine makes them at the quest's start (ALCA "In": `Model::container_of`);
    /// the model makes them too (`fill_created_items`). MS13's Golden Claw 00039647 (alias 11) and Arvel's journal 00039654 (alias 16),
    /// both made In alias 1, Arvel the Swift 00039655.
    pub fn body_items(&mut self, holder: u32) -> Vec<(u32, i32, u32, u32)> {
        self.model.fill_created_items();
        let mut v = Vec::new();
        for (q, a, r, b) in self.created_items(0) {
            if self.model.container_of(r) == Some(holder) {
                v.push((q, a, r, b));
            }
        }
        v
    }

    /// (r723, bodyloot.rs) Every running quest's created item the server's model has In an actor's inventory, not taken: (quest, alias,
    /// the server's reference, base, the actor, whether the story has the actor dead). What `bodyloot::Tracker` tells the log.
    pub fn actor_items(&mut self) -> Vec<(u32, i32, u32, u32, u32, bool)> {
        self.model.fill_created_items();
        let mut v = Vec::new();
        let held = self.model.created_holders(); // (r1039: one walk of the references; nothing in this loop moves an item)
        for (q, a, r, b) in self.created_items(0) {
            let Some(h) = self.model.container_given(r, held.get(&r).copied()) else { continue };
            if h != PLAYER_REF && self.is_actor_ref(h) {
                v.push((q, a, r, b, h, self.is_dead(h)));
            }
        }
        v
    }

    /// (r723, bodyloot.rs) A party member looted the dead actor `holder`'s body and the server's model still has
    /// created items In it: each one's take, once (`items_taken`: a second member, a resent report or a race's loser gets nothing), its
    /// scripts as the engine runs them for a take (`taken`: the item's OnContainerChanged, the player's OnItemAdded; MS13GoldenClawScript
    /// sets MS13 40). Only an actor's body, and only when the story has it dead (alive, its inventory is its own, round 429); a chest's
    /// items stay the looter's own named takes (Elenwen's chest holds two MQ201 items whose takes set stages in their own order,
    /// stall-mq201-205-read). Returns (quest, alias, the server's reference, base, what the scripts did) for each item taken now.
    pub fn body_looted(&mut self, holder: u32, now: f64) -> Vec<(u32, i32, u32, u32, Outcome)> {
        if !self.is_actor_ref(holder) || !self.is_dead(holder) {
            return Vec::new();
        }
        let mut v = Vec::new();
        for (q, a, r, b) in self.body_items(holder) {
            if !self.items_taken.insert(r) {
                continue;
            }
            let out = self.taken(r, now);
            v.push((q, a, r, b, out));
        }
        v
    }

    /// (mq-run round 252) The holder `r`'s starting items (inventories.rs): its base record's, plus the items of every running quest's
    /// alias it fills (MQ101's alias 173: the keep door key), before anything is taken out.
    pub fn starting_items(&self, r: u32) -> Vec<(u32, i32)> {
        let inv = crate::inventories::Inventories::global();
        let base = self.model.world.refs.get(&r).map(|x| x.base).or_else(|| Some(self.model.base_of(r)).filter(|&b| b != r)); // (r1015: a made one no alias holds too)
        let mut v = base.map(|b| inv.of_base(b)).unwrap_or_default();
        for (&q, qs) in self.model.quests.iter().filter(|(_, q)| q.running) {
            for (&a, &f) in &qs.fills {
                if f == r {
                    v.extend_from_slice(inv.alias_items(q, a));
                }
            }
        }
        v
    }

    /// (round 252) The placed references whose base record starts with `item` (inventories.rs), in form order (none with
    /// `SK_INVENTORIES=0`).
    pub fn holders_of(&self, item: u32) -> Vec<u32> {
        if !crate::inventories::on() {
            return Vec::new();
        }
        let bases: BTreeSet<u32> = crate::inventories::Inventories::global().bases_holding(item).into_iter().collect();
        if bases.is_empty() {
            return Vec::new();
        }
        self.model.world.refs.iter().filter(|(_, x)| bases.contains(&x.base)).map(|(&r, _)| r).collect()
    }

    /// (round 252) A party member took `item` out of `holder` (a container, or a body), as the arbitration granted it (a `cont` take).
    /// The server decides whether it was there: the holder's starting items (inventories.rs) less what the party already took out. If
    /// so, once: the item counts on the player, the holder's scripts get `OnItemRemoved(item, 1, None, player)` and the player's and
    /// its aliases' `OnItemAdded(item, 1, None, holder)` (MQ101PlayerScript: the keep door key sets 260). None when the switch is off
    /// (`SK_INVENTORIES=0`), or when it was not there (never, or all of it taken already: a retry, a second member's report); a take of
    /// an item a leveled entry may have given is the game's roll (OPEN), counted and run all the same.
    /// (r896, SK_PICKPOCKET_HOLDS) Whether `holder` still holds `n` of `item` by the server's inventory (its starting items less what
    /// the party took out of it), read only. None with `SK_INVENTORIES=0`.
    pub fn pocket_holds(&self, holder: u32, item: u32, n: i32) -> Option<crate::inventories::Take> {
        if !crate::inventories::on() {
            return None;
        }
        let taken = self.inv_taken.get(&(holder, item)).copied().unwrap_or(0);
        Some(crate::inventories::judge(&self.starting_items(holder), &crate::inventories::Inventories::global().leveled, taken + n.max(1) - 1, item))
    }

    /// (r896) A pickpocket's take of `n` of `item` out of `holder`: counted as taken (so the next take of the same item sees fewer), the
    /// player holds them, and the holder's OnItemRemoved runs once. None when the inventory does not hold them (`pocket_holds`).
    pub fn pocket_taken(&mut self, holder: u32, item: u32, n: i32, now: f64) -> Option<(crate::inventories::Take, Outcome)> {
        let j = self.pocket_holds(holder, item, n)?;
        if j == crate::inventories::Take::Gone {
            return None;
        }
        *self.inv_taken.entry((holder, item)).or_insert(0) += n.max(1);
        self.vm.clock().set(now);
        let unbound = self.vm.stats.unbound;
        let have = self.model.refs.entry(PLAYER_REF).or_default().items.entry(item).or_insert(0);
        *have = have.saturating_add(n.max(1));
        crate::papyrus::host::taken_from(&mut self.model, &mut self.vm, holder, item, PLAYER_REF);
        Some((j, self.collect(unbound, None)))
    }

    pub fn container_taken(&mut self, holder: u32, item: u32, now: f64) -> Option<(crate::inventories::Take, Outcome)> {
        use crate::inventories::{judge, Inventories, Take};
        if !crate::inventories::on() {
            return None;
        }
        let start = self.starting_items(holder);
        let taken = self.inv_taken.get(&(holder, item)).copied().unwrap_or(0);
        let j = judge(&start, &Inventories::global().leveled, taken, item);
        if j == Take::Gone {
            return None;
        }
        *self.inv_taken.entry((holder, item)).or_insert(0) += 1;
        self.vm.clock().set(now);
        let unbound = self.vm.stats.unbound;
        let have = self.model.refs.entry(PLAYER_REF).or_default().items.entry(item).or_insert(0);
        *have = have.saturating_add(1);
        crate::papyrus::host::taken_from(&mut self.model, &mut self.vm, holder, item, PLAYER_REF);
        Some((j, self.collect(unbound, None)))
    }

    /// (mq-run round 365) The placed item references of base `base` in `holder`'s inventory: a script's AddItem of the reference put
    /// each there (TG00 10's fragment: Madesi's ring 000CDF65 into the strongbox 00076F14), or a player's plant did (`item_given`).
    fn placed_items_in(&self, holder: u32, base: u32) -> Vec<u32> {
        let Some(st) = self.model.refs.get(&holder) else { return Vec::new() };
        st.items.iter().filter(|(r, &n)| n > 0 && self.model.world.refs.get(r).is_some_and(|x| x.base == base)).map(|(&r, _)| r).collect()
    }

    /// (mq-run round 365) A party member took `base` out of `container` (a granted `cont` take), and the server's record has a placed
    /// reference of that base in it: the reference is the party's now (out of the container, counted on the player by base and by
    /// reference), and its events run once (host.rs `moved`: TG00RingScript.OnContainerChanged sets TG00 20). None when no such
    /// reference is in that container (never, or taken already: a retry, a second member, a modified client naming another chest),
    /// or with `SK_ITEM_MOVES=0`. Returns the reference.
    pub fn placed_item_looted(&mut self, container: u32, base: u32, now: f64) -> Option<(u32, Outcome)> {
        if !item_moves_on() || container == PLAYER_REF {
            return None;
        }
        let r = *self.placed_items_in(container, base).first()?;
        self.move_item(r, base, PLAYER_REF, container, now).map(|o| (r, o))
    }

    /// (mq-run round 365) A party member put the quest item `base` into the placed actor or container `holder`'s inventory (a plant
    /// in a pocket; the game's report `gave`). The server decides it once: the party must hold a placed reference of that base (one it
    /// took by `placed_item_looted`) and `holder` must be a reference the world places; then the reference leaves the party for the
    /// holder and its events run (TG00RingScript.OnContainerChanged(Brand-Shei, player) sets TG00 30). None for a second report
    /// (another member's copy, a retry, a replay), an item the party does not hold, or with `SK_ITEM_MOVES=0`.
    pub fn item_given(&mut self, holder: u32, base: u32, now: f64) -> Option<(u32, Outcome)> {
        if !item_moves_on() || holder == PLAYER_REF || !self.model.world.refs.contains_key(&holder) {
            return None;
        }
        let r = *self.placed_items_in(PLAYER_REF, base).first()?;
        self.move_item(r, base, holder, PLAYER_REF, now).map(|o| (r, o))
    }

    /// The record's move of the placed item reference `r` from `old`'s inventory to `new`'s, then its events. The player's count is
    /// kept by base too (the conditions' and scripts' GetItemCount, as `taken` does).
    fn move_item(&mut self, r: u32, base: u32, new: u32, old: u32, now: f64) -> Option<Outcome> {
        let from = self.model.refs.get_mut(&old)?;
        from.items.remove(&r)?;
        if old == PLAYER_REF {
            if let Some(n) = from.items.get_mut(&base) {
                *n = n.saturating_sub(1);
            }
        }
        let to = self.model.refs.entry(new).or_default();
        to.items.insert(r, 1);
        if new == PLAYER_REF {
            let have = to.items.entry(base).or_insert(0);
            *have = have.saturating_add(1);
        }
        self.vm.clock().set(now);
        let unbound = self.vm.stats.unbound;
        crate::papyrus::host::moved(&mut self.model, &mut self.vm, r, base, new, old);
        Some(self.collect(unbound, None))
    }

    /// The created item `r`'s container, the reference whose inventory the quest made it In (`Model::container_of`).
    pub fn container_of(&mut self, r: u32) -> Option<u32> {
        self.model.container_of(r)
    }

    /// (round 173) A running quest's created items made In another alias's inventory, not yet taken: (alias, the server's item, its
    /// base, its holder).
    pub fn items_held(&mut self, quest: u32) -> Vec<(i32, u32, u32, u32)> {
        self.model.fill_created_items();
        let mut v = Vec::new();
        for (q, a, r, b) in self.created_items(0) {
            if q != quest {
                continue;
            }
            if let Some(k) = self.model.container_of(r) {
                v.push((a, r, b, k));
            }
        }
        v
    }

    /// (mq-run round 131) A party member went through the load door `door` (its game's `Follow`, world.rs): when the door is the story's
    /// (a running quest's alias holds it: MQ303's Alias_Portal 000E2D48, FXSkuldafnPortal's MyDoor, which 200's and
    /// 240's OpenPortal enable once the staff is in its slot), the crossing is the party's: every member is moved to where the door
    /// puts one, by the server (a player MoveTo routed to Everyone, each party slot its own spot: `personalize`), whatever its range
    /// to the traveller or its own [Party] FollowDoors. The MoveTo is onto the door on the far side with the offset to where it puts one
    /// (its teleport point: load_doors.txt), as MQ303 60's MoveTo(SkuldafnStartMarker). None: not a story crossing (an ordinary load
    /// door: the games' own party follow), or SK_STORY_CROSSINGS=0. (Round 373) The outcome names the destination space (`crossing`):
    /// a member already there is not moved (`crossing_moved`, SK_CROSSING_SPARE).
    pub fn party_crossing(&mut self, door: u32) -> Option<Outcome> {
        if std::env::var("SK_STORY_CROSSINGS").is_ok_and(|v| v == "0") {
            return None;
        }
        let &(dest, at) = self.crossings.get(&door)?;
        // a running quest's alias holds it: filled, or a forced reference (ALFR) the engine fills at the quest's start, which the
        // model fills only when first asked (round 132: MQ303's Alias_Portal is `L 0 000E2D48`, never asked, so `fills` lacked it)
        let held = !crate::papyrus::host::alias_handles(&self.model, door).is_empty();
        // and the door is on as the server has it (round 132: FXSkuldafnPortal's OpenPortal enables MyDoor on the server now that the
        // Seal's "Done" ends its "busy"; a game whose own engine shows the door early is not the story's crossing)
        if !held || !self.model.is_enabled(door) {
            return None;
        }
        let d = self.model.world.refs.get(&dest)?;
        let (cell, pos) = (d.cell, d.pos);
        let off = [at[0] - pos[0], at[1] - pos[1], at[2] - pos[2]];
        let call = Call {
            native: "ObjectReference.MoveTo".into(),
            target: PLAYER_REF,
            alias: -1,
            args: vec![CmdArg::Form(dest, "ObjectReference".into()), CmdArg::Float(off[0]), CmdArg::Float(off[1]), CmdArg::Float(off[2]), CmdArg::Bool(true)],
            route: Route::Everyone,
            root: Default::default(),
        };
        let space = self.model.world.cells.get(&cell).map_or(cell, |c| if c.interior || c.world == 0 { cell } else { c.world });
        self.player_place(space, at);
        Some(Outcome { events: vec![format!("crossing {door:08X} -> {dest:08X}: the party")], calls: vec![call], crossing: Some(space), ..Default::default() })
    }

    /// The location a player at `pos` in `space` (an interior cell, or a worldspace) is in: 0 none known.
    pub fn location_at(&self, space: u32, pos: [f32; 3]) -> u32 {
        crate::papyrus::host::location_at(&self.model, space, pos)
    }

    /// A player's location changed: `OnLocationChange` on the player's scripts and aliases (host.rs `location_change`); the
    /// outcome is what they did (MQ105 15 when the party reaches High Hrothgar).
    pub fn location_change(&mut self, old: u32, new: u32, now: f64) -> Outcome {
        self.vm.clock().set(now);
        let unbound = self.vm.stats.unbound;
        crate::papyrus::host::location_change(&mut self.model, &mut self.vm, old, new);
        self.collect(unbound, None)
    }

    /// A player went into another cell (an interior, or an exterior grid square): the story's player is in it now (the model's
    /// `ref_cell` for the player, which GetInWorldspace, GetInCell and IsInInterior read). The story's player is the party, and as for
    /// its location (`location_change`) it is where the last mover went. Before (mq-run round 96, leg 14 1795915748176): the player's
    /// cell was its plugin placement, so GetInWorldspace on the player was never true; MQ303FarengarOdahviingScene 000E89C0 phase 1
    /// (GetInWorldspace 00046033, Dragonsreach's porch, on the player) never ended with two players on the porch, and MQ303 15 (the
    /// scene's end) never came. In a worldspace whose grid square the export lacks, the player is put in another of its exterior cells
    /// (the worldspace is right; GetInCell there is not). `SK_STORY_PLAYER_CELL=0` is the off-switch.
    pub fn player_place(&mut self, space: u32, pos: [f32; 3]) -> bool {
        if space == 0 || std::env::var("SK_STORY_PLAYER_CELL").is_ok_and(|v| v == "0") {
            return false;
        }
        let m = &mut self.model;
        let cell = m.cell_at(space, pos).or_else(|| {
            m.world.cells.iter().find(|(_, c)| c.world == space && !c.interior).map(|(&id, _)| id)
        });
        let Some(cell) = cell else { return false };
        m.ref_cell.insert(PLAYER_REF, cell);
        true
    }

    /// A player's first known location (a join, a load: no event): the story's player's current location until one changes
    /// (GetCurrentLocation on the player, sk-papyrus natives.rs).
    pub fn first_place(&mut self, loc: u32) {
        if self.model.player_location.is_none() {
            self.model.player_location = Some(loc);
        }
    }

    /// Whether `space` (a pose's space: a worldspace or an interior cell) is an interior cell.
    pub fn is_interior(&self, space: u32) -> bool {
        self.model.world.cells.get(&space).is_some_and(|c| c.interior || c.world == 0)
    }

    /// A cell loaded around the party (cellload.rs: the grid of cells every player's game loads around it): `OnCellLoad` on its
    /// references' scripts and their aliases' (host.rs `cell_load`). `grid` None: `space` is an interior cell. The outcome is what
    /// they did (MQ101 12: the lead horses' cells loaded).
    /// `heard`: the listeners (a reference's scripts, its aliases) that heard this load already (cellload.rs `Loaded::heard`): only the others hear it now.
    pub fn cell_loaded(&mut self, space: u32, grid: Option<(i32, i32)>, heard: &mut std::collections::BTreeSet<crate::papyrus::vm::Handle>, now: f64) -> Outcome {
        self.vm.clock().set(now);
        let unbound = self.vm.stats.unbound;
        crate::papyrus::host::cell_load_except(&mut self.model, &mut self.vm, space, grid, heard);
        let mut out = self.collect(unbound, None);
        // (r985, SK_SETUP_SHUT_SILENT) an object placed shut and never moved is shut in every game as it loads: its shut animation again
        // changes nothing, and six of them held every game's commands for 30 s in Helgen's keep
        out.calls.retain(|c| {
            let anim = c.alias < 0 && ["ObjectReference.PlayAnimationAndWait", "ObjectReference.PlayAnimation"].iter().any(|n| c.native.eq_ignore_ascii_case(n));
            !(anim && matches!(c.args.first(), Some(CmdArg::Str(e)) if self.model.set_up_changes_nothing(c.target, e)))
        });
        out
    }

    /// A cell no game holds any more (cellload.rs `take_unloaded`): its references' aliases hear their cell detach and their 3D unload
    /// (host.rs `cell_unload`; a world encounter's stop). The outcome is what they did.
    pub fn cell_unloaded(&mut self, space: u32, grid: Option<(i32, i32)>, now: f64) -> Outcome {
        self.vm.clock().set(now);
        let unbound = self.vm.stats.unbound;
        crate::papyrus::host::cell_unload(&mut self.model, &mut self.vm, space, grid);
        self.collect(unbound, None)
    }

    /// A player cast `spell` (a SPEL; a shout's word is its word's spell): `OnSpellCast` on the player's scripts and aliases
    /// (host.rs `spell_cast`); the outcome is what they did (MQ104 100 for Unrelenting Force's first word).
    pub fn spell_cast(&mut self, spell: u32, now: f64) -> Outcome {
        self.vm.clock().set(now);
        let unbound = self.vm.stats.unbound;
        crate::papyrus::host::spell_cast(&mut self.model, &mut self.vm, spell);
        self.collect(unbound, None)
    }

    /// A new game (the campaign starts from no save: `--new-game`, the gym's leg 0): the engine starts every Start Game Enabled quest
    /// (QUST DNAM flag 0x1) as the world begins, each running OnInit and its start-up stage, and what they run follows (C00's start
    /// sends the Story Manager's script events that start the Companions' CR quests). The load marked them running quietly
    /// (`start_game_enabled`, for the greetings); here each that never ran is started for real. Once per campaign (a quest that ran
    /// is not started again). The outcome is what they set, the server's own: before, the games' reports set them (mq-run round 35).
    pub fn start_new_game(&mut self, now: f64) -> Outcome {
        let (mut out, mq101) = self.start_new_game_parts(now);
        out.absorb(mq101);
        out
    }

    /// (r1122) `Vm::scripts_asked` of the story's own VM.
    pub fn scripts_asked(&self) -> usize {
        self.vm.scripts_asked()
    }

    /// (r933) What a new game's start will read from the disk, read before the server serves: the scripts of the Start Game Enabled
    /// quests and MQ101 (their own, their fragments', their aliases'). Nothing starts and nothing is set. Returns how many scripts.
    pub fn prepare_new_game(&mut self) -> usize {
        let mut quests: Vec<u32> = self.dialogue.as_ref().map(|d| d.quests.iter().filter(|(_, dq)| dq.flags & 1 != 0).map(|(&q, _)| q).collect()).unwrap_or_default();
        quests.push(crate::carts::MQ101);
        let names: BTreeSet<String> = quests
            .iter()
            .filter_map(|q| self.model.bindings.get(q))
            .flat_map(|b| b.scripts.iter().chain(b.alias_scripts.values().flatten()).chain(b.fragments.iter().map(|f| &f.script)).cloned())
            .collect();
        names.iter().map(|n| self.vm.preload(n)).sum()
    }

    /// (r554) `start_new_game` in its two parts, each its own outcome: (the Start Game Enabled quests' starts, MQ101's start and its
    /// stage 0). Every game's engine starts the first part itself at its own new game, puppets included; the second is the server's
    /// alone once a game drops MQ101's stage fragments (client PuppetRules.h `DropFragment`): main.rs sends its commands
    /// (newgame.rs `Opening`).
    pub fn start_new_game_parts(&mut self, now: f64) -> (Outcome, Outcome) {
        self.vm.clock().set(now);
        let unbound = self.vm.stats.unbound;
        let sge: Vec<u32> = self.dialogue.as_ref().map(|d| d.quests.iter().filter(|(_, dq)| dq.flags & 1 != 0).map(|(&q, _)| q).collect()).unwrap_or_default();
        for q in sge {
            let fresh = self.model.quests.get(&q).is_some_and(|qs| qs.running && !qs.initialized && qs.done.is_empty() && !qs.stopped);
            if fresh {
                self.model.quests.get_mut(&q).expect("present").running = false;
                self.model.start(&mut self.vm, q);
            }
        }
        let starts = self.collect(unbound, None);
        let unbound = self.vm.stats.unbound;
        // (r444, the lock-down) MQ101 is not Start Game Enabled (DNAM 0x100, Run Once): the engine's new game starts it and runs its
        // stage 0 (observed: `MQ101 0 first reached by #2's report` at the first frame, gym batch-1202-1033; the engine's call site is
        // not decompiled). The server starts it itself, once, on a campaign where MQ101 never ran; a game's report of MQ101 0 is then
        // redundant (and refused by SK_STRICT_STORY).
        let mq101 = crate::carts::MQ101;
        let known = self.dialogue.as_ref().is_some_and(|d| d.quests.contains_key(&mq101));
        let fresh = self.model.quests.get(&mq101).is_none_or(|qs| qs.done.is_empty() && !qs.stopped);
        if known && fresh && std::env::var("SK_NEW_GAME_MQ101").map_or(true, |v| v != "0") {
            self.model.start(&mut self.vm, mq101);
            if !self.model.quests.get(&mq101).is_some_and(|qs| qs.done.contains(&0)) {
                self.model.set_stage(&mut self.vm, mq101, 0);
            }
        }
        (starts, self.collect(unbound, None))
    }

    /// A player's skill (an actor value) went up: the Story Manager's SKIL event (host.rs `skill_increase`); the outcome is the
    /// quests it started (WISkillIncrease01 / 02) and what their start ran.
    pub fn skill_increased(&mut self, skill: u32, now: f64) -> Outcome {
        self.vm.clock().set(now);
        let unbound = self.vm.stats.unbound;
        crate::papyrus::host::skill_increase(&mut self.model, &mut self.vm, skill);
        self.collect(unbound, None)
    }

    /// Whether `form` is a spell the story's data knows (a SPEL): a reported cast of anything else is junk (playerin.rs).
    pub fn is_spell(&self, form: u32) -> bool {
        self.model.world.types.get(&form).is_some_and(|t| t.eq_ignore_ascii_case("SPEL"))
    }

    /// Whether `form` is a base object a player equips (a shout, a spell, a scroll, a weapon, an armour, ammunition, a light): a reported
    /// equip of anything else is junk (playerin.rs).
    pub fn is_equippable(&self, form: u32) -> bool {
        self.model.world.types.get(&form).is_some_and(|t| {
            ["SHOU", "SPEL", "SCRL", "WEAP", "ARMO", "AMMO", "LIGH"].iter().any(|k| t.eq_ignore_ascii_case(k)) || (book_read_on() && t.eq_ignore_ascii_case("BOOK"))
        })
    }

    /// A player put on (`on`) or took off the base object `form`: `OnObjectEquipped` / `OnObjectUnequipped(form, None)` on the player's
    /// scripts and aliases (host.rs `object_equipped`); the outcome is what they did (MQ104 92: Unrelenting Force put on after 90).
    /// A server NPC sat in its package's furniture (host.rs `seated`: AnimObjectUnequip to the scripts watching it; MQ203 48).
    pub fn seated(&mut self, actor: u32, now: f64) -> Outcome {
        self.vm.clock().set(now);
        let unbound = self.vm.stats.unbound;
        crate::papyrus::host::seated(&mut self.model, &mut self.vm, actor);
        self.collect(unbound, None)
    }

    /// (mq-run round 242) An actor the server seats on `furniture` (a package's seat the server holds: main.rs / legreplay.rs
    /// `held_seats`). The engine's SitSleep procedure, arriving, calls `TESObjectREFR::ActivateRef(furniture, actor)` (docs/re/AI.md
    /// 7.3.3 / 15.1, 0x14040DB00), so the furniture's scripts hear `OnActivate(actor)`: Helgen's chopping block 000AA7CC
    /// (HeadChopBlockHookupScript) records its executioner, guard and executionee that way and then plays the execution idle.
    /// Switch: SK_SEAT_ACTIVATES=0 (no OnActivate from a held seat, as before).
    pub fn sat_on(&mut self, actor: u32, furniture: u32, now: f64) -> Outcome {
        if !seat_activates_on() || furniture == 0 {
            return Outcome::default();
        }
        self.vm.clock().set(now);
        let unbound = self.vm.stats.unbound;
        crate::papyrus::host::activated(&mut self.model, &mut self.vm, furniture, actor);
        self.collect(unbound, None)
    }

    /// (r1028, `SK_FURN_HEARS_SEATS`) The one funnel of the server's seats: every place that puts `actor` in `furniture` (0: out of it)
    /// comes through here, and the furniture's scripts hear `OnActivate(actor)` (`sat_on`) once for that arrival, whoever the seater.
    /// `ledger`: the seat the server's ledger had for it before this word: the same one is a seat it was in already (a restart, another
    /// seater of the same seat), not an arrival. A scene's walk to that seat still under way: its end is the arrival (scenes.rs). A seat its
    /// cell's load put it in (`SeatBy::Loaded`; the first look at an actor no quest moves) is the engine's `InitActorAnimPose` entry
    /// (docs/re/AI.md, slot 11: 0x1406878D0 / 0x1405DDE30), which activates nothing. None: nothing to hear.
    pub fn seat_word(&mut self, actor: u32, furniture: u32, by: SeatBy, ledger: Option<u32>, now: f64) -> Option<Outcome> {
        let marker = self.seat_marker(actor, furniture); // (r1032: its marker is its own from here on, as the engine reserves it before the walk)
        self.seats.unheard.remove(&actor);
        if !self.model.furn_hears_seats {
            return (by == SeatBy::Held && furniture != 0).then(|| self.sat_on(actor, furniture, now)); // (round 242's one path, as it was)
        }
        if furniture == 0 {
            self.model.seat_heard.remove(&actor);
            return None;
        }
        if self.model.seat_heard.get(&actor) == Some(&furniture) || self.scene_walks().iter().any(|w| w.0 == actor && w.2 == furniture) {
            return None;
        }
        if self.seats.on && marker.is_none() {
            // (r1032) every marker is another's: it stands, which is no arrival. `settle_seats` gives it a marker once one is free, and its
            // caller says this word again then
            self.seats.unheard.insert(actor);
            return None;
        }
        let loaded = by == SeatBy::Loaded || by == SeatBy::FirstLook && !self.model.is_created(actor) && !self.in_alias(actor);
        if ledger == Some(furniture) || loaded || !seat_activates_on() {
            self.model.seat_heard.insert(actor, furniture);
            return None;
        }
        self.vm.clock().set(now);
        let unbound = self.vm.stats.unbound;
        crate::papyrus::host::seat_arrives(&mut self.model, &mut self.vm, actor, furniture);
        Some(self.collect(unbound, None))
    }

    /// (r1032, seatmarkers.rs) The marker of `furniture` `actor` has: the one it holds, else the engine's pick now, held from here on.
    /// None: every marker it may use is another living actor's (it stands), `furniture` is 0 (it leaves the one it had), or the switch is off.
    pub fn seat_marker(&mut self, actor: u32, furniture: u32) -> Option<u8> {
        if !self.seats.on || furniture == 0 {
            self.seats.book.leave(actor);
            return None;
        }
        if let Some((f, m)) = self.seats.book.seat_of(actor) {
            if f == furniture {
                return Some(m);
            }
            self.seats.book.leave(actor);
        }
        self.seats.data.get_or_insert_with(crate::seatmarkers::FurnMarkers::load);
        let data = self.seats.data.as_ref()?;
        let (base, body) = (self.model.base_of(furniture), self.model.base_of(actor));
        // (a corpse holds no marker; the player's `is_dead` is no one player's)
        let user = |m: u8| self.seats.book.user(furniture, m).filter(|&u| u == PLAYER_REF || !self.is_dead(u));
        let has = |k: u32| [actor, body].iter().any(|f| self.model.world.keywords.get(f).is_some_and(|v| v.contains(&k)));
        let open: Vec<u8> = data.enabled(base).into_iter().filter(|&m| crate::seatmarkers::FurnMarkers::enters(base, m, has)).collect();
        let m = crate::seatmarkers::pick(actor, &open, |m| data.keyword(base, m), user, has)?;
        self.seats.book.put(actor, furniture, m);
        Some(m)
    }

    /// (r1032) After a pass of the story actors (storyactors.rs): `off`, held actors a scene has elsewhere than their ledger seat, leave
    /// their marker to others; `wants`, those with a seat and no marker yet, get one if one is free now. Returns each change
    /// (actor, furniture, marker) and the lines to log.
    pub fn settle_seats(&mut self, wants: &BTreeMap<u32, u32>, off: &BTreeSet<u32>) -> (Vec<(u32, u32, Option<u8>)>, Vec<String>) {
        let (mut changed, mut log) = (Vec::new(), Vec::new());
        if !self.seats.on {
            return (changed, log);
        }
        for &a in off {
            if let Some((f, _)) = self.seats.book.seat_of(a) {
                self.seat_marker(a, 0);
                changed.push((a, f, None));
            }
        }
        for (&a, &f) in wants {
            if self.seats.book.seat_of(a).is_some_and(|s| s.0 == f) {
                self.seats.refused.remove(&a);
                continue;
            }
            match self.seat_marker(a, f) {
                Some(m) => {
                    self.seats.refused.remove(&a);
                    changed.push((a, f, Some(m)));
                }
                None if self.seats.refused.insert(a, f) != Some(f) => {
                    log.push(format!("story actors: {a:08X} stands: every marker of the ledger's seat {f:08X} it may use is another's (one marker, one actor)"));
                }
                None => {}
            }
        }
        (changed, log)
    }

    /// (r1032, `SK_SCENE_SEAT_SPAN`) `seats`, this pass's package seats, with the `held` ones a scene still has its actor in: a scene's package
    /// action is the actor's package until its last phase ends, whatever the package's own completion (round 225, scenes.rs
    /// `scene_package_span_rows`). A SitTarget is done as the actor sits, so its seat was let go at the next pass: Helgen's prisoner
    /// (000CD68E's action 16, phases 39-41) and captain (14) stood up again before the execution began. Not one that is dead, on another
    /// action of a scene, or that the story has elsewhere.
    pub fn seats_spanned(&self, held: &BTreeMap<u32, u32>, mut seats: BTreeMap<u32, u32>) -> BTreeMap<u32, u32> {
        if !scene_seat_span_on() || held.keys().all(|n| seats.contains_key(n)) {
            return seats;
        }
        let Some(sc) = self.scenes.as_ref() else { return seats };
        let running: BTreeSet<u32> = sc.scene_package_rows(&self.model).into_iter().map(|r| r.1).collect();
        let spanned: BTreeSet<u32> = sc.scene_package_span_rows(&self.model).into_iter().map(|r| r.1).collect();
        for (&n, &seat) in held {
            if !seats.contains_key(&n) && spanned.contains(&n) && !running.contains(&n) && !self.is_dead(n) && crate::storyactors::seat_agrees(self.ref_place(seat), self.ref_place(n)) {
                seats.insert(n, seat);
            }
        }
        seats
    }

    /// (r1158, SK_WALK_ARRIVES) How far each walker's body is behind its walk (storyactors `walk_lag`), for the walks' clocks at their next
    /// look; returns what those clocks have to say for the log.
    pub fn hear_walks(&mut self, lag: &BTreeMap<u32, f32>) -> Vec<String> {
        self.model.walk_lag.clone_from(lag);
        self.model.walk_trip = false;
        std::mem::take(&mut self.model.walk_log)
    }

    /// (r1190, SK_UNLOADED_BY_BODY) Where the body of each one the server walks is now (`StoryActors::walk_bodies`).
    pub fn hear_walk_bodies(&mut self, bodies: BTreeMap<u32, (u32, [f32; 3])>) {
        self.model.walk_bodies = bodies.into_iter().map(|(f, body)| (f, crate::papyrus::model::WalkBody { body, story: self.model.ref_place(f) })).collect();
    }

    /// (r1028) The scenes' walks that seated their actor since the last call, a line each.
    pub fn take_seat_log(&mut self) -> Vec<String> {
        std::mem::take(&mut self.model.seat_log)
    }

    /// (r1028) Whether a script of `form`'s has run on the server's VM (it is a scripted reference).
    pub fn has_scripts(&self, form: u32) -> bool {
        !self.vm.states_of(form).is_empty()
    }

    /// (r1028) The held seats (`held`) no script has heard of yet whose actor the story has at its seat: a scene's walk there that was cut
    /// short while the hold stands (one a scene walked off it is not there).
    pub fn seats_unheard(&self, held: &BTreeMap<u32, u32>) -> Vec<(u32, u32)> {
        if !self.model.furn_hears_seats {
            return Vec::new();
        }
        held.iter().filter(|(n, s)| self.model.seat_heard.get(n) != Some(s) && crate::storyactors::seat_agrees(self.ref_place(**s), self.ref_place(**n))).map(|(&n, &s)| (n, s)).collect()
    }

    /// A behaviour-graph event the server decided (host.rs `anim_event`: the headsman's block's `Decapitate`, execution.rs).
    pub fn anim_event(&mut self, actor: u32, name: &str, now: f64) -> Outcome {
        self.vm.clock().set(now);
        let unbound = self.vm.stats.unbound;
        crate::papyrus::host::anim_event(&mut self.model, &mut self.vm, actor, name);
        self.collect(unbound, None)
    }

    /// (mq-run round 270) What `form` is in a hand, as `TESForm::GetEquippedItemTypeId` reads it (hands.rs: the record type from
    /// world.txt, a weapon's animation type from loadout.txt).
    pub fn hand_item(&self, form: u32) -> crate::papyrus::model::HandItem {
        let ty = self.model.world.types.get(&form).map(|t| t.to_ascii_uppercase()).unwrap_or_default();
        let anim = crate::hands::loadout_kinds().0.get(&form).copied().unwrap_or(0);
        let (form_type, magic) = match ty.as_str() {
            "WEAP" => (0x29, false),
            "ARMO" => (0x1A, false),
            "LIGH" => (0x1F, false),
            "SPEL" => (0x16, true),
            "SCRL" => (0x17, true),
            _ => (0, false),
        };
        crate::papyrus::model::HandItem { form_type, weapon_anim: if form_type == 0x29 { anim } else { 0 }, magic }
    }

    /// (round 270) The player's hands (left, right forms; 0 empty) while a member's equip runs on the story's VM: the reporting member's
    /// (hands.rs state), so the player's script's GetEquippedItemType reads the hands of the one who equipped. None clears them.
    pub fn set_player_hands(&mut self, hands: Option<(u32, u32)>) {
        match hands {
            Some((l, r)) => {
                let h = [self.hand_item(l), self.hand_item(r)];
                self.model.hand_items.insert(PLAYER_REF, h);
            }
            None => {
                self.model.hand_items.remove(&PLAYER_REF);
            }
        }
    }

    pub fn object_equipped(&mut self, form: u32, on: bool, now: f64) -> Outcome {
        self.vm.clock().set(now);
        let unbound = self.vm.stats.unbound;
        crate::papyrus::host::object_equipped(&mut self.model, &mut self.vm, form, on);
        if on && book_read_on() {
            // (round 221) the item's own scripts hear it too: the Elder Scroll's read (OnEquipped) sets MQ206 20 at the Time-Wound
            crate::papyrus::host::item_equipped(&mut self.model, &mut self.vm, form);
            // (r624) and a read book's references the party holds hear OnRead, on their scripts and their aliases' (`read_refs`)
            for r in self.read_refs(form) {
                if held_equipped_on() {
                    crate::papyrus::host::held_item_equipped(&mut self.model, &mut self.vm, r); // (r1085)
                }
                crate::papyrus::host::read(&mut self.model, &mut self.vm, r);
            }
        }
        self.collect(unbound, None)
    }

    /// (r624) The references of the book `form` the party holds, which a member's read of `form` (an equip of a BOOK, the engine's
    /// BookMenu on an inventory item) reads: the ones the party took (`items_taken`: a loose item's take, a created item looted out of
    /// its container) and the created ones a script AddItem'd to the player (`container_of`). Empty unless `form` is a BOOK and
    /// `SK_BOOK_READ_EVENT` is on. MQ201's dossier 00039F2A, made in Elenwen's chest (alias 55) and filled into alias 76
    /// (defaultSetStageAliasScript TriggerType 10, `onRead` -> 190): before, nothing sent OnRead and 190 came only by a game's report.
    pub fn read_refs(&mut self, form: u32) -> Vec<u32> {
        if !book_read_event_on() || !self.model.world.types.get(&form).is_some_and(|t| t.eq_ignore_ascii_case("BOOK")) {
            return Vec::new();
        }
        self.model.fill_created_items();
        let mut v: Vec<u32> = self.items_taken.iter().copied().filter(|&r| self.model.base_of(r) == form).collect();
        for (_, _, r, _) in self.created_items(form) {
            if !v.contains(&r) && self.model.container_of(r) == Some(PLAYER_REF) {
                v.push(r);
            }
        }
        v
    }

    fn collect(&mut self, unbound_before: u64, asked: Option<(u32, u16)>) -> Outcome {
        self.restraint_activations();
        let mut out = collect_parts(&mut self.model, &mut self.vm, &self.forms, unbound_before, asked);
        self.play_scenes(&mut out);
        if crate::duels::on() {
            self.duels.note_calls(&out.calls);
        }
        // (mq-run round 163) SetNoBleedoutRecovery(false) on an actor in its bleedout lets it recover: the bleedout ends (MQ206 230's
        // Fragment_57 on Alduin, whom 180's Fragment_32 kept down with SetNoBleedoutRecovery(true)). Stand-in: at once (the engine's
        // recovery waits for the health's regeneration, not decompiled).
        self.bleedout_recoveries(&out.calls);
        self.note(&out);
        out
    }

    /// (mq-run round 82) A script's own `Activate` on a reference whose OnActivate (in any state) lifts a restraint (a SetRestrained
    /// call: FXDragonMoundScript, Sahloknir's mound) runs that OnActivate here, by the activator the call names (the mound itself: its OnActivate in "waiting" tests akActionRef == self), as the engine's Activate does, and the
    /// command goes to no game: the raise is the server's word, its effects (the restraint's end, the FX, SetStage 105) go out as its
    /// commands to every game alike, and the server's hold on the restrained actor ends with it (storyactors.rs). Before, the Activate
    /// went to the games, each game's engine ran the mound's script on its own, and the server never heard the SetRestrained(false).
    /// SK_STORY_GAME_ACTIVATE=1: the old way.
    fn restraint_activations(&mut self) {
        use crate::papyrus::pex::Op;
        use crate::papyrus::vm::{Handle, World};
        if std::env::var("SK_STORY_GAME_ACTIVATE").is_ok() {
            return;
        }
        for _ in 0..4 {
            let mut hits = Vec::new();
            let acts: Vec<(usize, u32, u32)> = self.model.commands.iter().enumerate()
                .filter(|(_, c)| c.native.eq_ignore_ascii_case("ObjectReference.Activate") && c.target != 0 && c.alias < 0)
                .map(|(k, c)| (k, c.target, c.args.first().map_or(0, |v| v.h.form)))
                .collect();
            for (k, target, by) in acts {
                let names = self.model.scripts_on(Handle::form(target));
                let lifts = names.iter().any(|n| {
                    self.vm.get_script(n).is_some_and(|sc| {
                        sc.states.values().any(|fns| {
                            fns.get("onactivate").is_some_and(|f| f.code.iter().any(|i| i.op == Op::CallMethod && i.args.first().is_some_and(|a| a.s().eq_ignore_ascii_case("SetRestrained"))))
                        })
                    })
                });
                if lifts {
                    hits.push((k, if by == 0 { target } else { by }));
                }
            }
            if hits.is_empty() {
                return;
            }
            let targets: Vec<(u32, u32)> = hits.iter().rev().map(|&(k, by)| (self.model.commands.remove(k).target, by)).collect();
            for (t, by) in targets {
                println!("story: {t:08X}'s Activate (by {by:08X}) runs its OnActivate on the server (it lifts a restraint: the raise is the story's)");
                crate::papyrus::host::activated(&mut self.model, &mut self.vm, t, by);
            }
        }
    }

    /// The scenes an outcome's scripts started or stopped play here, not in a game (one playback, the same for every player): its
    /// `Scene.Start` / `ForceStart` / `Stop` calls go to the server's scene player and leave the calls the games get. `collect` does it
    /// for every outcome it makes; an outcome made apart (a line's fragment, `topic_info_parts`) gets it here (main.rs `story_outcome`).
    /// mq-run round 20: MQ104 30's line fragment set 40, whose Fragment_17 starts MQ104IrilethCourtyardScene; the call went to the
    /// games, the host's engine played it, and 45 and 46 (its begin and end) were first set by a game's report. Idempotent.
    pub fn play_scenes(&mut self, out: &mut Outcome) {
        if let Some(sc) = self.scenes.as_mut() {
            let (model, vm) = (&mut self.model, &mut self.vm);
            out.calls.retain(|c| !sc.command(&c.native, c.target, model, vm));
            // a quest that started: its Begin on Quest Start scenes play; a scene's Stop Quest on End: its quest stops (the engine's
            // scene flags, scenes.rs; what they set comes out with the next outcome)
            for q in std::mem::take(&mut model.quests_started) {
                for form in sc.begin_on_start(q) {
                    sc.start(form);
                }
            }
            for q in std::mem::take(&mut model.quests_to_stop) {
                model.stop_quest(vm, q);
            }
            for line in sc.take_trace() {
                println!("story: {line}");
            }
        } else {
            self.model.quests_started.clear();
            self.model.quests_to_stop.clear();
        }
    }
}

/// (mq-run round 167) Whether a restore runs the end fragment of a scene the restored stages started and then stopped, when its
/// stages are still owed (SK_RESTORE_STOPPED_SCENE_END=0: off). MQ103 50's Fragment_88 stops MQ103IntroScene (10's Fragment_69
/// started it), whose end fragment sets 60: a seed restored at 50 never had 60 from the server.
pub fn restore_stopped_scene_end() -> bool {
    std::env::var("SK_RESTORE_STOPPED_SCENE_END").map_or(true, |v| v != "0")
}

/// (mq-run round 198) `Story::restore` rebuilds the runtime state its done stages' fragments made (created/forced aliases, script
/// variables: `Model::restore_fragment_state`). `SK_RESTORE_FRAGMENT_STATE=0`: off (stages, enables, scenes and timers only, as before).
/// (mq-run round 209) `Story::restore_enables` follows an alias's reference, locals and temps, and the stage's setter block (see
/// there). `SK_RESTORE_ENABLES_ALIAS=0`: enables on a fragment's property only, as before.
pub fn restore_enables_alias_on() -> bool {
    std::env::var("SK_RESTORE_ENABLES_ALIAS").map_or(true, |v| v != "0")
}

/// (build 420) `SK_RESTORE_ALIAS_HELPERS` (default on; `0`: off, as before): `Story::restore_enables` reads ReferenceAlias's own
/// helpers too (`Alias.TryToEnable()`, `TryToDisable()` and their NoWait forms: the alias's fill enabled or disabled). Leg 04 on
/// build 418 (batch-1211-2105/dfb22ef0; r646's finding): MQ103 180's Fragment_18 does `Alias_Irileth.GetActorRef().Disable()` and
/// MQ104 10's Fragment_9 brings her back with `Alias_Irileth.TryToEnable()`. The restore read the first and not the second
/// (`story: restore: 0001A67F disabled (MQ103 180's Fragment_18)`), so the server held a "disabled" Irileth 0001A67F through the
/// whole leg while every game showed and talked to her: `story: 0001A67F is disabled: no alias package walks it` at MQ104 46, her
/// Travel to the fort was never the server's, a game claimed her outdoors (`npc own: 0001A67F #0 -> #3 (first claim)`) and 48 came
/// on that owner's report. On build 413 the owner changed mid-walk and the leg stalled. 12 main-quest fragment scripts and 55
/// scripts in all call these helpers.
pub fn restore_alias_helpers_on() -> bool {
    std::env::var("SK_RESTORE_ALIAS_HELPERS").map_or(true, |v| v != "0")
}

/// (mq-run round 214) `SK_RESTORE_UNLOAD_DISABLE` (default on; `0` = off): a restore's done stage that calls into a reference's own
/// script whose state chain ends in an OnUnload Disable leaves the reference disabled (`Story::disables_on_unload`).
pub fn restore_unload_disable_on() -> bool {
    std::env::var("SK_RESTORE_UNLOAD_DISABLE").map_or(true, |v| v != "0")
}

/// (r953) `SK_GATE_WALLS_ENTRY` (default on; `0`: off, as before): the party gate's wall prediction (`trigger_walls`) follows a box's own
/// scripts only where a player's entry runs them. Origin: Helgen Keep's box 0005B4A6 (defaultSetStageTrigSCRIPT, MQ101 9 once 7 is done; 7
/// is set only from stage 0's debug message box, so never in a run). Its SetStage, its doOnce and its Disable all sit behind that
/// prerequisite (the pex), so in the game it does nothing. The stage prediction knew (SK_PARTY_GATE_PREREQ, 14 Dec); the wall prediction
/// followed 9 -> 200 -> ... -> 145 to AlduinAttackEnableMarker1's children, and with the enable parents (XE) loaded named two walls out in
/// Helgen (000EB630, 000EB63A) and held the first player into the keep up to 45 s.
fn gate_walls_entry_on() -> bool {
    std::env::var("SK_GATE_WALLS_ENTRY").map_or(true, |v| v.trim() != "0")
}

/// (r888, docs/design/object-scripts.md section 3) `SK_HOLD_SERVER_ACTIVATED` (default on; `0`: off, the r747 rule): a trigger box kept each
/// game's only because its script calls Activate (`Hold::Activates`) is the server's alone when the server carries the whole activation
/// (`Story::server_carries_activation`): Bleak Falls' ambush boxes (defaultActivateSelf over masterAmbushScript draugr) were run by the
/// server and by every game's own engine from its own player's crossing; now every game drops its own copy (client ServerTriggers).
pub fn hold_server_activated_on() -> bool {
    std::env::var("SK_HOLD_SERVER_ACTIVATED").map_or(true, |v| v.trim() != "0")
}

/// (r981, 12-23) `SK_HOLD_SHARED_BOXES` (default on; `0`: off, the r747 rule): a trigger box that sets no stage but makes another shared
/// call the server carries is the server's alone (`Story::server_carries_box`), not each game's as well.
pub fn hold_shared_boxes_on() -> bool {
    std::env::var("SK_HOLD_SHARED_BOXES").map_or(true, |v| v.trim() != "0") // (r981, 12-23)
}

/// (mq-run round 243) `restore_scenes`: a done stage's fragment starts a scene again only when its log entry's conditions pass.
pub fn restore_scene_entries_on() -> bool {
    std::env::var("SK_RESTORE_SCENE_ENTRIES").map_or(true, |v| v != "0")
}

/// (mq-run round 243) `restore_scenes`: an earlier stage's scene is not played again once a later stage's scene that shares an actor
/// with it has played (a stage it sets is done).
pub fn restore_scene_superseded_on() -> bool {
    std::env::var("SK_RESTORE_SCENE_SUPERSEDED").map_or(true, |v| v != "0")
}

/// (r779, 12-16) `SK_RESTORE_SCENE_PLAYED=1` (default off): a scene `restore_scenes` plays again from its start does not run again the
/// fragments it had run before the save: in its run's order, every fragment up to the last whose literal SetStage stages are all done
/// (scenes.rs `played_point`); its lines, packages and waits play again as before. section-00-mq101-268-280 (gym batch-1216-2127/021c0a2f,
/// build 021c0a2f): the record refused, KeepIntroSceneA 00020167 played again from phase 0; its phase 7's start fragment (Fragment_25,
/// Game.DisablePlayerControls of movement, fighting, looking, the menu and activation) ran in every game, and the release, MQ101 240's
/// Fragment_74 (EnablePlayerControls), set by phase 7's end, never ran again (240 done: its SetStage does nothing): no player could
/// activate the Warden's Chest, MQ101 257 never came and the scene waited in its phase 11 for good (180 s stall).
pub fn restore_scene_played_on() -> bool {
    std::env::var("SK_RESTORE_SCENE_PLAYED").is_ok_and(|v| v == "1")
}

/// (r889) The only target stages SK_SEED_FRAGMENT_SETSTAGES marks done, each one the story-report exception row r885 removed:
/// a restore past the done stage lacked it and it came only by a game's report. Nothing else: a helper quest's stage reached by a
/// fragment (MQ101DragonAttack 5/10/200, MQReserved 10, dunDragonMoundQST 10/20/30) applies enables whose later undo never runs.
pub const SEED_FRAGMENT_TARGETS: &[(&str, u16)] = &[
    ("MQ103", 8),  // MQ102 150/160 Fragment_115 (r885 row: MQ103 8)
    ("MQ103", 10), // MQ102 150/160 Fragment_45 (r885 row: MQ103 10)
    ("MQ105", 10), // QF_MQ104B_0002610C Fragment_43 at MQ104 150 (r885 row: MQ105 10)
];

/// (r895, 12-20) `SK_SEED_FRAGMENT_NOT_PAST` (default on; 0: off): a stage the seed rule (`SK_SEED_FRAGMENT_SETSTAGES`) marks done
/// does not put its quest past its lower stages (`Story::is_past` reads the ledger's stage): the game sets MQ105 5 after MQ105 10.
pub fn seed_fragment_not_past_on() -> bool {
    std::env::var("SK_SEED_FRAGMENT_NOT_PAST").map_or(true, |v| v.trim() != "0") // (r895, 12-20)
}

/// (r885, 12-20) `SK_SEED_FRAGMENT_SETSTAGES` (default on; 0: off): a restore marks done the other quests' stages its done stages'
/// fragments set (`Story::done_stage_set_stages`).
pub fn seed_fragment_setstages_on() -> bool {
    std::env::var("SK_SEED_FRAGMENT_SETSTAGES").map_or(true, |v| v.trim() != "0") // (r885, 12-20)
}

/// (r801, 12-17) `SK_RESTORE_SAVES_FIRST=1` (default off): at a seeded load (main.rs: `--seed-saves`, not a resume) the start saves'
/// done stages below each ledger quest's current stage and the quests they have stopped are applied inside the restore, before
/// `restore_scenes` chooses the scenes that play again (`Story::restore_seeded`); off: after it, as before.
pub fn restore_saves_first_on() -> bool {
    std::env::var("SK_RESTORE_SAVES_FIRST").is_ok_and(|v| v == "1")
}

/// (mq-run round 288) `restore_scenes`: a running quest's Begin on Quest Start scene whose end stops the quest plays again (the quest
/// still running says the scene never ended); `scene_setters`: its quest's Shut Down stage is that scene's. SK_RESTORE_START_SCENES=0 off.
pub fn restore_start_scenes_on() -> bool {
    std::env::var("SK_RESTORE_START_SCENES").map_or(true, |v| v != "0")
}

// (r879, 12-20) SK_REPORT_SCENE_STRICT (round 381) and SK_REPORT_KILL_STRICT (round 401) are retired: their rules
// (`Story::strict_report_block`, `Story::kill_report_block`) always hold. Off, a scene's or a kill's stage was taken from a game's report
// (deference rows story::scene_setters::scene-strict-off, pathsetters::kill_report_block::strict-off, main::startup::kill-strict-off).

/// (mq-run round 401) main.rs's `Ctx::story_death`: a game's `chg death` of an actor a running quest's alias holds is refused (the
/// server's own fight, blows or scripts kill a story actor: statepipe `story_death`). SK_STORY_DEATH_STRICT=0 off.
pub fn story_death_strict_on() -> bool {
    std::env::var("SK_STORY_DEATH_STRICT").map_or(true, |v| v != "0")
}

/// (r625) The restraints standing after a restore's re-read (`FragmentReread::restraints` in order): an actor's last SetRestrained
/// wins; (0, false), a done stage's fragment that is not re-read changing a restraint, voids every one before it (never a wrong hold).
pub fn fold_restraints(calls: &[(u32, bool)]) -> Vec<u32> {
    let mut on = BTreeSet::new();
    for &(a, r) in calls {
        match (a, r) {
            (0, _) => on.clear(),
            (a, true) => {
                on.insert(a);
            }
            (a, false) => {
                on.remove(&a);
            }
        }
    }
    on.into_iter().collect()
}

/// (mq-run round 298) `Story::restore` keeps what the re-read fragments' calls did that their kept variables stand for: the scenes
/// they started (to `restore_scenes`) and the update registrations they made. `SK_RESTORE_FRAGMENT_RUNTIME=0`: off (discarded, as before).
pub fn restore_fragment_runtime_on() -> bool {
    std::env::var("SK_RESTORE_FRAGMENT_RUNTIME").map_or(true, |v| v != "0")
}

/// (mq-run round 308) The story's bodies read from a runtime record (`Story::bodies_record`), not yet applied.
struct Bodies {
    cells: BTreeMap<u32, u32>,
    pos: BTreeMap<u32, [f32; 3]>,
    enabled: Vec<(u32, bool)>,
    flying: BTreeMap<u32, crate::papyrus::model::Flight>,
    /// (r1017) (the writer's run-time reference, the quest, the alias, switched by a script)
    made: Vec<(u32, u32, i32, bool)>,
    /// (r1025) the writer's created actors that were dead
    dead: Vec<u32>,
}

/// (r1037, 12-25) `SK_CREATED_KEEPS_NUMBER` (default on; 0: off, as before): a character the quests created has the same number after a
/// server restart (`Story::keep_numbers`). Before, a restart numbered them anew in its own order: MQ101's headsman FD000033 came back as
/// FD000002, his seat and marker in the ledger were a ghost's, and FD000033 went to an item of MQ103's.
pub fn created_keeps_number_on() -> bool {
    std::env::var("SK_CREATED_KEEPS_NUMBER").map_or(true, |v| v.trim() != "0") // (r1037, 12-25) default on; 0: off
}

/// (r1037) Every run-time number `text` names: a word `FDxxxxxx` with no other letter or digit beside it. (The last sixteenth of the range is
/// no number a campaign reaches: a word there is something else's, and must not use the range up.)
fn numbers_named(text: &str) -> impl Iterator<Item = u32> + '_ {
    text.split(|c: char| !c.is_ascii_alphanumeric()).filter(|w| w.len() == 8 && w.starts_with("FD")).filter_map(|w| u32::from_str_radix(w, 16).ok()).filter(|&r| r < 0xFDF0_0000)
}

/// (r1017) A reference the story's model numbered itself at run time (FDxxxxxx): no game has a form of that number.
pub fn is_story_made(r: u32) -> bool {
    (0xFD00_0000..0xFE00_0000).contains(&r)
}

/// (r1017, `Story::created_cast`)
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct CreatedOne {
    pub r: u32,
    pub quest: u32,
    pub alias: i32,
    pub enabled: bool,
    pub switched: bool,
}

fn read_bodies(lines: &[String]) -> Result<Bodies, String> {
    let hx = |t: &str| u32::from_str_radix(t, 16).map_err(|_| format!("not hex: {t}"));
    let fl = |t: &str| hx(t).map(f32::from_bits).and_then(|x| if x.is_finite() { Ok(x) } else { Err(format!("not finite: {t}")) });
    let pt = |t: &str| -> Result<[f32; 3], String> {
        let v: Vec<&str> = t.split(':').collect();
        let [x, y, z] = v[..] else { return Err(format!("not a point: {t}")) };
        Ok([fl(x)?, fl(y)?, fl(z)?])
    };
    let bit = |t: &str| match t {
        "0" => Ok(false),
        "1" => Ok(true),
        _ => Err(format!("not a flag: {t}")),
    };
    let mut b = Bodies { cells: BTreeMap::new(), pos: BTreeMap::new(), enabled: Vec::new(), flying: BTreeMap::new(), made: Vec::new(), dead: Vec::new() };
    for l in lines {
        let t: Vec<&str> = l.split(' ').collect();
        let bad = |e: String| format!("bad body line `{l}`: {e}");
        match (t[0], t.len()) {
            ("bodies", 2) if t[1] == "1" => {}
            ("body", 4) => {
                let r = hx(t[1]).map_err(bad)?;
                if t[2] != "-" {
                    b.cells.insert(r, hx(t[2]).map_err(bad)?);
                }
                if t[3] != "-" {
                    b.pos.insert(r, pt(t[3]).map_err(bad)?);
                }
            }
            ("bmade", 5) => b.made.push((hx(t[1]).map_err(bad)?, hx(t[2]).map_err(bad)?, t[3].parse().map_err(|_| bad("alias".into()))?, bit(t[4]).map_err(bad)?)),
            ("bdead", 2) => b.dead.push(hx(t[1]).map_err(bad)?),
            ("benabled", 3) => b.enabled.push((hx(t[1]).map_err(bad)?, bit(t[2]).map_err(bad)?)),
            ("bflight", 10) => {
                let path = if t[9] == "-" { Vec::new() } else { t[9].split(',').map(pt).collect::<Result<Vec<_>, _>>().map_err(bad)? };
                let state = t[2].parse::<i32>().map_err(|_| bad("state".into()))?;
                let flight = crate::papyrus::model::Flight { state, allow: bit(t[3]).map_err(bad)?, fight: bit(t[4]).map_err(bad)?, scene: bit(t[5]).map_err(bad)?, space: hx(t[6]).map_err(bad)?, path, t0: fl(t[7]).map_err(bad)?, speed: fl(t[8]).map_err(bad)? };
                b.flying.insert(hx(t[1]).map_err(bad)?, flight);
            }
            _ => return Err(bad("unknown".into())),
        }
    }
    Ok(b)
}

/// (mq-run round 306) The first line of a campaign's `runtime.txt` (`Story::runtime_record`); a new layout gets a new number.
pub const RUNTIME_HEADER: &str = "shieldkin-runtime 1";

/// (mq-run round 306) `SK_CHECKPOINT_RUNTIME`: the server writes its runtime story state to the campaign's `runtime.txt` and a
/// resumed campaign restores it exactly (`Story::restore_runtime`), the fragment re-read only the fallback. Default ON since round 308
/// (the story actors' bodies and the flight legs are in the record: a mid-scene restore of MQ301's trap and of the peace council reaches
/// the same stages at the same times, within the 1 s save cadence); `0`: off (round 306 had it off: no bodies).
pub fn checkpoint_runtime_on() -> bool {
    std::env::var("SK_CHECKPOINT_RUNTIME").map_or(true, |v| v != "0")
}

/// (mq-run round 308) Where a campaign's runtime record is written (main.rs `save_runtime`): `<campaign>/runtime.txt`, None when the
/// switch `on` (`checkpoint_runtime_on`) is off or there is no campaign directory (then nothing is ever written).
pub fn runtime_file(campaign_dir: &str, on: bool) -> Option<std::path::PathBuf> {
    (on && !campaign_dir.is_empty()).then(|| Path::new(campaign_dir).join("runtime.txt"))
}

/// (mq-run round 306/308) The record written whole: a temporary file beside it, fsync, rename (a crash leaves the old file or the new
/// one, never a mix; the record's end line refuses a short one).
pub fn write_runtime_file(path: &Path, rec: &str) -> std::io::Result<()> {
    let tmp = path.with_extension("txt.tmp");
    let mut f = std::fs::File::create(&tmp)?;
    std::io::Write::write_all(&mut f, rec.as_bytes())?;
    f.sync_all()?;
    std::fs::rename(&tmp, path)
}

/// (mq-run round 308) A resumed campaign's runtime record made authoritative (main.rs, after `Story::restore` and timers.txt): read only
/// when `on`; absent, torn or of another generation, the restore's re-read stands. `flyers` reads the flight keepers' lines (flyers.rs
/// `check_record`). The line to log, None when off (the file is not even opened).
pub fn resume_runtime(st: &mut Story, campaign_dir: &str, on: bool, flyers: impl FnOnce(&[String]) -> Result<(), String>) -> Option<String> {
    resume_runtime_checked(st, campaign_dir, on, None, false, flyers)
}

/// (r656) `resume_runtime` with the record's like-with-like acceptance test and its item-by-item restore when `wins`
/// (`Story::restore_runtime_checked`; `ledger_lines`: the stage lines of the ledger this server restored).
pub fn resume_runtime_checked(st: &mut Story, campaign_dir: &str, on: bool, ledger_lines: Option<usize>, wins: bool, flyers: impl FnOnce(&[String]) -> Result<(), String>) -> Option<String> {
    let p = runtime_file(campaign_dir, on)?;
    Some(match std::fs::read_to_string(&p) {
        Ok(text) => match st.restore_runtime_checked(&text, ledger_lines, wins, flyers) {
            Ok(s) => format!("story: runtime: restored from {}: {s}", p.display()),
            Err(e) => {
                // (bench restore-replays) out of step with the ledger only: the record's scenes are still where the scenes were
                let scenes = if e.starts_with("written ") && restore_record_scenes_on() {
                    match st.restore_record_scenes(&text) {
                        Ok(s) => format!("; but its playing scenes are kept (SK_RESTORE_RECORD_SCENES): {s}"),
                        Err(why) => format!("; its playing scenes are not kept either ({why})"),
                    }
                } else {
                    String::new()
                };
                format!("story: runtime: {} not used ({e}): the restore's re-read stands{scenes}", p.display())
            }
        },
        Err(_) => format!("story: runtime: no {}: the restore's re-read stands", p.display()),
    })
}

/// (bench restore-replays, 12-25) `SK_RESTORE_RECORD_SCENES`, default on; 0: off, as before: a runtime record refused for being out of
/// step with its ledger gives nothing, and the restore's re-read plays every scene it chooses again from its start
/// (`Story::restore_record_scenes` has the rule and its origin).
pub fn restore_record_scenes_on() -> bool {
    // (bench restore-replays, 12-25) default on; `0`: the re-read's scenes from their start
    std::env::var("SK_RESTORE_RECORD_SCENES").map_or(true, |v| v != "0")
}

/// (r656) `SK_RUNTIME_RECORD_WINS`: the server's own runtime record (runtime.txt) is the authority's state at a load, also a checkpoint's
/// seed load: it is accepted when it is in step with the ledger it was written beside (its `ledger` line: like with like, not the
/// stages count, which counts the writer's seeded stages too), it is applied at a seed load AFTER the saves' seed (the saves' quests,
/// location data, globals, script variables, factions and registrations), and it wins item by item where it holds a value: its
/// instances' script variables, its registrations (the saves' are not taken), its playing scenes, its story actors' bodies. What it
/// lacks the saves and the re-read fill as before, counted in one line (`story: runtime: the record lacks ...`). `0`: as it was
/// (the record still carries its `ledger` and `vinst` lines; they are passed by).
/// On by default since 12-17 (batch 448): build 447's combined A/B (S2) took the record at 9 of the gym's seed loads with no regression
/// of its own, and Helgen 485-550 passed in the gym with it and SK_TRIG_RECORD_INSIDE (batch-1217-1211/c5c86fd7; with this switch alone
/// on 442 it had failed by r789's double count). Its one fault in game, the lock fact left unknown at a taken record (load-controls-
/// mq103a, batch-1217-0958), is fixed by r804 (main.rs).
pub fn runtime_record_wins_on() -> bool {
    std::env::var("SK_RUNTIME_RECORD_WINS").map_or(true, |v| v != "0")
}

pub fn restore_fragment_state_on() -> bool {
    std::env::var("SK_RESTORE_FRAGMENT_STATE").map_or(true, |v| v != "0")
}

/// `Story::topic_info` over a model and a VM held apart.
pub fn topic_info_parts(model: &mut Model, vm: &mut Vm, forms: &BTreeMap<String, u32>, info: u32, speaker: u32, end: bool, now: f64) -> Outcome {
    vm.clock().set(now);
    let unbound = vm.stats.unbound;
    let ran = model.run_topic_info(vm, info, speaker, end);
    let mut out = collect_parts(model, vm, forms, unbound, None);
    if !ran {
        out.events.clear();
        out.calls.clear();
    }
    out
}

fn route_of(model: &Model, c: &Command) -> Route {
    let (class, method) = c.native.split_once('.').unwrap_or(("", &c.native));
    let (class, method) = (class.to_ascii_lowercase(), method.to_ascii_lowercase());
    let virtual_ref = |f: u32| f >= 0xFD00_0000; // stand-ins the runtime made (unfilled aliases): no game has them
    let mentions_virtual = c.args.iter().any(|a| a.t == T::Object && virtual_ref(a.h.form));
    // (round 132) a script's RemoveItem from the player is the story taking from the party: main.rs `story_quest_items` spends a
    // quest item once (questitems.rs `story_took`, a `want 0` to every game); any other item stays each game's own fragment's, as
    // before the server recorded the call, so no game is told to give it up twice
    let player_take = method == "removeitem" && c.target == PLAYER_REF;
    // (r1028) a furniture's script handing its sitter on to the default use (MineOreFurnitureScript's `Activate(akActionRef, true)`): the
    // server has him in that seat already, so there is nothing for any game to do
    let seated_there = class == "objectreference" && method == "activate" && model.furn_hears_seats
        && c.args.iter().find(|a| a.t == T::Object).is_some_and(|a| a.h.form != PLAYER_REF && model.seat_heard.get(&a.h.form) == Some(&c.target));
    if DROPPED.contains(&c.native.to_ascii_lowercase().as_str()) || virtual_ref(c.target) || mentions_virtual || player_take || seated_there {
        Route::Dropped
    } else if c.target == 0 || c.target == PLAYER_REF || WORLD_STATE.contains(&method.as_str()) || PLACEMENT.contains(&method.as_str())
        || (player_menu_all_on() && PLAYER_RELATION.contains(&method.as_str()))
    {
        Route::Everyone
    } else if class == "scene" {
        Route::Host
    } else if model.class_of(c.target) == "Actor" {
        Route::Owner(c.target)
    } else {
        Route::Everyone
    }
}


/// What running something in the VM produced, in order (see `Story::collect`).
/// (r886, roadmap categories 3 and 4) Is the Story Manager's start relay on (`SK_SM_START_RELAY`, default on; =0 off)? The server's
/// Story Manager (sk-papyrus host.rs CLOC / SKIL, a script's SendStoryEvent, NVPE) starts a quest; until now only the stages it set
/// reached the games, so a quest it started with no start-up stage ran on the server alone, and each game's own Story Manager filled
/// the gap from its own event (TG00MiscHandler, Favor quests, WE encounters in r591's census). With the client's default-deny
/// (OwnQuestStartsStop: a game stops its own engine's starts), the server's word is how a game's copy starts.
pub fn sm_start_relay_on() -> bool {
    !matches!(std::env::var("SK_SM_START_RELAY").ok().as_deref().map(str::trim), Some("0" | "off" | "false" | "no"))
}

/// (r902, roadmap category 3) Is a stopped quest's own stage sent before its stop (`SK_STAGE_BEFORE_STOP`, default on; =0 off)? An outcome's
/// calls went to the games before its stages (main.rs `story_outcome_run`), so a stage whose own fragment stops its quest reached each game
/// after the Stop: TutorialEnchanting 00105A60's 100 (QF Fragment_2: `Stop()`) stopped each game's copy at 10, then the told 100 (the engine's
/// SetStage on a stopped quest starts it again) left it running at 100 in every game while the server held it stopped: ambush-wake-server's
/// `DIVERGED quest 00105A60 'TutorialEnchanting' stage: server=not running Clara(#1)=100` (batch-1221-0601, -0449 on 3ce5b12c); the engine
/// sets a stage, then runs its fragment.
pub fn stage_before_stop_on() -> bool {
    !matches!(std::env::var("SK_STAGE_BEFORE_STOP").ok().as_deref().map(str::trim), Some("0" | "off" | "false" | "no"))
}

/// (r949, roadmap category 3) Is a current stage whose own outcome is still to come left to that outcome (`SK_RESTATE_OWED_ONCE`, default on;
/// =0 off)? A stage a scene's end fragment sets while an outcome is made (`Story::play_scenes`: its Stop ran the end fragment) comes out with
/// the NEXT outcome, but the quest's current stage is it already. main.rs `restate_current` then said it to every game and the ledger as a
/// restatement, ahead of its own commands, and its own outcome said it again: MQ104 130 stops MQ104OutroScene 0005A6BE, whose end fragment
/// sets 170, and each game was told 130, 170, 170 (mqchain, 22 Dec). Any game whose party gets 130 while the outro plays is told the same.
pub fn restate_owed_once_on() -> bool {
    !matches!(std::env::var("SK_RESTATE_OWED_ONCE").ok().as_deref().map(str::trim), Some("0" | "off" | "false" | "no"))
}

/// The outcome's stages of the quests its calls stop, taken out of `stages` to be told before the calls (the rest stay, told after them as
/// before). Nothing when `on` is false.
pub fn stages_before_stop(on: bool, stages: &mut Vec<(u32, u16)>, calls: &[Call]) -> Vec<(u32, u16)> {
    if !on {
        return Vec::new();
    }
    let stops: BTreeSet<u32> = calls.iter().filter(|c| c.native.eq_ignore_ascii_case("Quest.Stop")).map(|c| c.target).collect();
    if stops.is_empty() {
        return Vec::new();
    }
    let (first, rest): (Vec<(u32, u16)>, Vec<(u32, u16)>) = std::mem::take(stages).into_iter().partition(|(q, _)| stops.contains(q));
    *stages = rest;
    first
}

/// The `Quest.Start` every game is told for each quest the server's Story Manager started (once each, and not when a script's own
/// `Quest.Start` of it already goes out in the same outcome).
pub fn sm_start_calls(on: bool, started: &[u32], already: &[Call]) -> Vec<Call> {
    let mut out: Vec<Call> = Vec::new();
    if !on {
        return out;
    }
    for &q in started {
        let sent = |c: &Call| c.native == "Quest.Start" && c.target == q;
        if already.iter().any(sent) || out.iter().any(sent) {
            continue;
        }
        out.push(Call { native: "Quest.Start".into(), target: q, alias: -1, args: Vec::new(), route: Route::Everyone, root: Default::default() });
    }
    out
}

/// (r1024, radiant.rs) `ShieldKin.EventQuest` for each story-event quest the server's Story Manager started, once each: a game notes that the
/// server started it (its own engine's start of the same quest, for the same event, is then kept: client EncounterRules.h OwnQuestStart)
/// and runs nothing. A `Quest.Start` of one is refused by the engine.
pub fn sm_event_calls(on: bool, started: &[u32]) -> Vec<Call> {
    let once: BTreeSet<u32> = started.iter().copied().filter(|_| on).collect();
    once.into_iter()
        .map(|q| Call { native: "ShieldKin.EventQuest".into(), target: q, alias: -1, args: Vec::new(), route: Route::Everyone, root: Default::default() })
        .collect()
}

fn collect_parts(model: &mut Model, vm: &mut Vm, forms: &BTreeMap<String, u32>, unbound_before: u64, asked: Option<(u32, u16)>) -> Outcome {
        let mut out = Outcome { unbound: vm.stats.unbound - unbound_before, ..Default::default() };
        out.events = std::mem::take(&mut model.events);
        out.errors = std::mem::take(&mut vm.errors);
        out.errors.append(&mut model.native_errors); // (r1051)
        let commands = std::mem::take(&mut model.commands);
        out.calls = commands
            .iter()
            .map(|c| Call { native: c.native.clone(), target: c.target, alias: c.alias, args: c.args.iter().map(wire_arg).collect(), route: route_of(model, c), root: c.root.clone() })
            .collect();
        // Quest and alias script variables the scripts changed: the engine reads them too (scene and
        // package conditions: GetVMQuestVariable), so every game's copy of the script follows.
        let bindings = &model.bindings;
        for (h, script, var, v) in vm.take_var_changes(|h| bindings.contains_key(&h.form)) {
            if h.alias < 0 && matches!(v.t, T::Int | T::Float | T::Bool) {
                let n = match v.t { T::Int => v.i as f32, T::Float => v.f, _ => v.b as i32 as f32 };
                model.quest_vars.insert((h.form, var.clone()), n); // GetVMQuestVariable reads these
            }
            let value = wire_arg(&v);
            if matches!(value, CmdArg::Form(f, _) if f >= 0xFD00_0000) {
                continue; // a stand-in: no game has it
            }
            out.calls.push(Call {
                native: "ShieldKin.SetVar".into(),
                target: h.form,
                alias: h.alias,
                args: vec![CmdArg::Str(script), CmdArg::Str(var), value],
                route: Route::Everyone,
                root: Default::default(),
            });
        }
        // (r886) what the server's Story Manager started: every game starts it (client OwnQuestStartsStop stops its own engine's starts)
        let started = std::mem::take(&mut model.sm_started);
        // (r1024, SK_RADIANT_BODIES) ... but one the engine starts only through its own Story Manager is told as started, never as a Start
        let (event, started): (Vec<u32>, Vec<u32>) = started.into_iter().partition(|&q| crate::radiant::on() && crate::radiant::event_scoped(model, q));
        out.calls.extend(sm_start_calls(sm_start_relay_on(), &started, &out.calls));
        out.calls.extend(sm_event_calls(sm_start_relay_on(), &event));
        let mut seen_asked = false;
        for e in &out.events {
            if e.starts_with("cmd ") {
                out.commands += 1;
            } else if let Some(rest) = e.strip_prefix("stage ") {
                let mut it = rest.split(' ');
                let (Some(q), Some(s)) = (it.next(), it.next().and_then(|s| s.parse::<u16>().ok())) else { continue };
                let quest = forms.get(q).copied().or_else(|| u32::from_str_radix(q, 16).ok());
                if quest.is_some_and(|f| Some((f, s)) == asked) {
                    if !seen_asked {
                        seen_asked = true;
                        out.before = out.stages.len(); // (what was set before the asked stage: its quest's startup)
                    }
                } else if let Some(quest) = quest {
                    out.stages.push((quest, s));
                }
            }
        }
        out
    }

/// (mq-run round 97) The standing state of each (class, reference) from fragment calls (quest, stage, class, reference, value) in
/// any order: per quest in stage order, a later stage's call wins (the engine ran them in that order); across quests the later
/// quest form. Sorted by (class, reference).
pub fn last_door_states(mut calls: Vec<(u32, i32, &'static str, u32, i32)>) -> Vec<(&'static str, u32, i32)> {
    calls.sort_by_key(|c| (c.0, c.1)); // (stable: a fragment's own calls keep their order)
    let mut last: std::collections::BTreeMap<(&'static str, u32), i32> = std::collections::BTreeMap::new();
    for (_, _, cls, subject, value) in calls {
        last.insert((cls, subject), value);
    }
    last.into_iter().map(|((c, s), v)| (c, s, v)).collect()
}

/// (r1122, 12-29, `SK_DISABLED_BOX_EMPTY`, default on; 0: off) A disabled trigger box holds nobody: when a body goes out of one, no script
/// runs (`disabled_trigger_silent_on`), but the count its scripts keep (`bAllTargetsInTrigger`, GetTriggerObjectCount) is emptied, so a
/// condition that waits for the box to be empty is not held for good. Enabled again, it counts who is really inside from none.
/// OUR co-op rule, NOT a proven engine rule. The engine most likely leaves the variable true (no leave fires on a disabled trigger) and
/// relies on Tsun's push to have the player outside by then: MQ304TsunBridgeShoutScene 0004FA26 phase 1 waits for 0004FA24's to be false,
/// MQ304 150 disables that box, and a party member still in it held Tsun's next scenes and MQ305 for good (mq_legs_14_16). Owed after
/// Act 1: the engine's handling of who is listed in a trigger as it is disabled, decompiled; and the push (Fragment_13 is not in our .pex).
pub fn disabled_box_empty_on() -> bool {
    std::env::var("SK_DISABLED_BOX_EMPTY").map_or(true, |v| v.trim() != "0") // (r1122, 12-29) SK_DISABLED_BOX_EMPTY: on by default, =0 off
}

/// (r1124, 12-29, `SK_DISABLED_TRIGGER_SILENT`, default on; 0: as before) A disabled trigger tells its scripts nobody's leave: the engine's
/// trap listener skips it whole (docs/re/AI.md, "The test"). The server's volumes forget who was in it (storytrig.rs) and used to tell that as a
/// leave: whole leg 05b on 5da5209e, MQ105 140 opened the sprint trial's gate for good and disabled the start trigger 0003FB00, and #1's leave
/// of it then shut the gate again and started the trial over. An enter still runs: the party gate fires a held box its scene has disabled.
pub fn disabled_trigger_silent_on() -> bool {
    std::env::var("SK_DISABLED_TRIGGER_SILENT").map_or(true, |v| v.trim() != "0") // (r1124, 12-29)
}

/// (r747) The events `Story::trigger_hold` reads: the two the server runs (storytrig.rs; OnTrigger is not ported).
const HOLD_ENTRY: [&str; 2] = ["ontriggerenter", "ontriggerleave"];

/// (r747) What `Story::trigger_hold` reads of one script whatever reference carries it (`HoldCache`).
#[derive(Clone, Copy, Debug, Default)]
pub struct HoldFacts {
    loaded: bool,
    trap: bool,
    on_trigger: bool,
    activates: bool,
    /// its OnTriggerEnter / OnTriggerLeave calls Enable / Disable / SetStage at all: without it no property can make `scan_switches` find one
    may_switch: bool,
}

/// (r747) `Story::trigger_hold_in`'s reads that do not depend on the reference: each script's facts by name, and the forced aliases by reference.
#[derive(Default)]
pub struct HoldCache {
    /// (r981) the boxes `SK_HOLD_SHARED_BOXES` alone makes the server's: a player's leave of one is the party's only when no other player is
    /// inside (storytrig.rs `Triggers::last_leave`)
    pub carried: BTreeSet<u32>,
    scripts: BTreeMap<String, HoldFacts>,
    forced: Option<BTreeMap<u32, Vec<(u32, i32)>>>,
}

fn hold_facts(vm: &mut Vm, script: &str) -> HoldFacts {
    if vm.get_script(script).is_none() {
        return HoldFacts::default();
    }
    HoldFacts {
        loaded: true,
        trap: ["traptriggerbase", "traphitbase", "trapbase"].iter().any(|t| vm.extends(script, t)),
        on_trigger: script_defines(vm, script, "ontrigger"),
        activates: script_calls(vm, script, &HOLD_ENTRY, &["activate"]),
        may_switch: script_calls(vm, script, &HOLD_ENTRY, &["enable", "enablenowait", "disable", "disablenowait", "setstage", "setcurrentstageid"]),
    }
}

/// (r747) `script` and its parents, at most 6 deep, as `scan_switches` walks them; with `own`, only up to the engine's own base scripts
/// (whose events are empty declarations: ObjectReference's OnTrigger is no OnTrigger of the box's).
fn script_chain(vm: &mut Vm, script: &str, own: bool) -> Vec<std::rc::Rc<crate::papyrus::pex::Script>> {
    const ENGINE: [&str; 5] = ["objectreference", "referencealias", "alias", "activemagiceffect", "form"];
    let mut chain = Vec::new();
    let mut name = script.to_ascii_lowercase();
    while !name.is_empty() && chain.len() < 6 && !(own && ENGINE.contains(&name.as_str())) {
        let Some(sc) = vm.get_script(&name) else { break };
        name = sc.parent.to_ascii_lowercase();
        chain.push(sc);
    }
    chain
}

/// (r747, `Story::trigger_hold`) Whether `script` (or a parent of its own, any state) defines the function or event `function`.
fn script_defines(vm: &mut Vm, script: &str, function: &str) -> bool {
    let f = function.to_ascii_lowercase();
    script_chain(vm, script, true).iter().any(|sc| sc.states.values().any(|fns| fns.contains_key(&f)))
}

/// (r747, `Story::trigger_hold`) Whether any of `entry` (any state, the script and its parents) calls one of `methods` (lower case) on
/// anything, directly or through a function it calls on `self` (ObjectReference's own helpers too: DisableLinkChain), as `scan_switches`
/// follows them: read from the compiled code, nothing run.
fn script_calls(vm: &mut Vm, script: &str, entry: &[&str], methods: &[&str]) -> bool {
    use crate::papyrus::pex::Op;
    let chain = script_chain(vm, script, false);
    let (mut todo, mut read): (Vec<String>, BTreeSet<String>) = (entry.iter().map(|e| e.to_ascii_lowercase()).collect(), BTreeSet::new());
    while let Some(fname) = todo.pop() {
        if !read.insert(fname.clone()) {
            continue;
        }
        for f in chain.iter().flat_map(|sc| sc.states.values().filter_map(|fns| fns.get(&fname))) {
            for ins in f.code.iter().filter(|i| i.op == Op::CallMethod && i.args.len() >= 2) {
                let (m, obj) = (ins.args[0].s().to_ascii_lowercase(), ins.args[1].s().to_ascii_lowercase());
                if methods.contains(&m.as_str()) {
                    return true;
                }
                if obj == "self" {
                    todo.push(m);
                }
            }
        }
    }
    false
}

/// (mq-run round 413, `Story::trigger_walls`) What `function` of `script` (and of its parents; any state) would switch and set, read
/// from its compiled code, nothing run: the (reference, on) of each Enable / Disable (and the NoWait kinds) and the (quest, stage) of
/// each SetStage. An object operand is followed, flow-insensitively over the whole script (a reference cached by another event, as
/// dunCGEnableDisableScript's OnCellLoad does), from: a property's value (`props`), an alias property's reference (GetReference: its
/// fill), a linked reference (GetLinkedRef: every link of the object, whatever the keyword), an assignment or a cast, and `self`
/// (`me`). A helper function called on `self` is read too. A stage is a literal or an integer property.
/// (r884, 12-20) `SK_TRIG_ACTOR_FILTER`, default on; `=0` off (every script's stages count for a player's entry, as before).
pub fn actor_filter_on() -> bool {
    std::env::var("SK_TRIG_ACTOR_FILTER").map_or(true, |v| v != "0")
}

/// The player's base form (Skyrim.esm 00000007): what `GetActorBase` gives for any player.
const PLAYER_BASE: u32 = 0x7;

/// (r884, 12-20) Whether `function` (OnTriggerEnter) of `script` (and its parents) can never run its body for a player, read from its
/// compiled code, nothing run. The engine's trap listener sends OnTriggerEnter for ANY body in the box (docs/re/AI.md 18: the
/// controller of any actor, no filter of its own); WHO counts is the script's own test of the action reference. True when every
/// OnTriggerEnter of the chain (any state) compares the action reference (the first parameter, through assigns and casts) or its
/// `GetActorBase` with a property whose value is another form than the player (PLAYER_REF / PLAYER_BASE), and none calls
/// `Game.GetPlayer` (a script that also tests the player may let one in: conservative, false). Act 1: defaultSetStageTRIGSpecificActor
/// (`GetActorBase == TriggerActor`: Hadvar's 0010326D and 0010D966, the cart horses', Alduin's 0010660B) and MQ104DragonCrashScript
/// (`triggerRef == TriggerActor`, the dragon); out/reports/r884/trigger_filters.txt is the sweep. Unknown, no compare, or a property
/// with no value: false (the box may be the player's).
pub fn player_filtered_out(vm: &mut Vm, script: &str, props: Option<&BTreeMap<String, Value>>, function: &str) -> bool {
    use crate::papyrus::pex::Op;
    let low = |s: &str| s.to_ascii_lowercase();
    let mut chain = Vec::new();
    let mut name = script.to_string();
    while !name.is_empty() && chain.len() < 6 {
        let Some(sc) = vm.get_script(&name) else { break };
        name = sc.parent.clone();
        chain.push(sc);
    }
    // the properties' values by the names the code reads them by (the auto variable, `prop:` for a PropGet)
    let mut forms: BTreeMap<String, u32> = BTreeMap::new();
    for p in chain.iter().flat_map(|sc| sc.properties.iter()) {
        let Some(v) = props.and_then(|m| m.iter().find(|(k, _)| k.eq_ignore_ascii_case(&p.name)).map(|(_, v)| v)) else { continue };
        if v.t == T::Object && v.h.form != 0 && v.h.alias < 0 {
            forms.insert(format!("prop:{}", low(&p.name)), v.h.form);
            if p.is_auto {
                forms.insert(low(&p.auto_var), v.h.form);
            }
        }
    }
    let fname = low(function);
    // (an empty body, ObjectReference's own declaration, does nothing for anyone)
    let fns: Vec<_> = chain.iter().flat_map(|sc| sc.states.values().filter_map(|fns| fns.get(&fname).cloned())).filter(|f| f.code.iter().any(|i| i.op != Op::Return)).collect();
    if fns.is_empty() {
        return false;
    }
    fns.iter().all(|f| {
        let Some((p0, _)) = f.params.first() else { return false };
        let (mut refs, mut bases) = (BTreeSet::from([low(p0)]), BTreeSet::new());
        let mut props_read = forms.clone();
        let mut rejects = false;
        for ins in &f.code {
            let a: Vec<String> = ins.args.iter().take(3).map(|x| low(x.s())).collect();
            match ins.op {
                Op::CallStatic if a.get(1).is_some_and(|m| m == "getplayer") => return false,
                Op::Assign | Op::Cast if a.len() >= 2 => {
                    if refs.contains(&a[1]) {
                        refs.insert(a[0].clone());
                    }
                    if bases.contains(&a[1]) {
                        bases.insert(a[0].clone());
                    }
                    if let Some(&v) = props_read.get(&a[1]) {
                        props_read.insert(a[0].clone(), v);
                    }
                }
                Op::PropGet if a.len() >= 3 && a[1] == "self" => {
                    if let Some(&v) = forms.get(&format!("prop:{}", a[0])) {
                        props_read.insert(a[2].clone(), v);
                    }
                }
                Op::CallMethod if a.len() >= 3 && a[0] == "getactorbase" && refs.contains(&a[1]) => {
                    bases.insert(a[2].clone());
                }
                Op::CmpEq if a.len() >= 3 => {
                    for (x, y) in [(&a[1], &a[2]), (&a[2], &a[1])] {
                        let Some(&v) = props_read.get(y.as_str()) else { continue };
                        if (refs.contains(x.as_str()) && v != PLAYER_REF) || (bases.contains(x.as_str()) && v != PLAYER_BASE) {
                            rejects = true;
                        }
                    }
                }
                _ => {}
            }
        }
        rejects
    })
}

fn scan_switches(vm: &mut Vm, model: &Model, script: &str, props: Option<&BTreeMap<String, Value>>, me: crate::papyrus::vm::Handle, function: &str) -> (Vec<(u32, bool)>, Vec<(u32, u16)>) {
    use crate::papyrus::pex::{Arg, Op};
    use crate::papyrus::vm::Handle;
    let low = |s: &str| s.to_ascii_lowercase();
    let mut chain = Vec::new();
    let mut name = script.to_string();
    while !name.is_empty() && chain.len() < 6 {
        let Some(sc) = vm.get_script(&name) else { break };
        name = sc.parent.clone();
        chain.push(sc);
    }
    let mut objs: BTreeMap<String, BTreeSet<Handle>> = BTreeMap::new();
    let mut ints: BTreeMap<String, i32> = BTreeMap::new();
    objs.entry("self".into()).or_default().insert(me);
    for p in chain.iter().flat_map(|sc| sc.properties.iter()) {
        let Some(v) = props.and_then(|m| m.iter().find(|(k, _)| k.eq_ignore_ascii_case(&p.name)).map(|(_, v)| v)) else { continue };
        let mut keys = vec![format!("prop:{}", low(&p.name))];
        if p.is_auto {
            keys.push(low(&p.auto_var));
        }
        let mut hs: Vec<Handle> = Vec::new();
        if v.t == T::Object && v.h.form != 0 {
            hs.push(v.h);
        }
        if let Some(a) = &v.arr {
            hs.extend(a.borrow().iter().filter(|e| e.t == T::Object && e.h.form != 0).map(|e| e.h));
        }
        for k in keys {
            if v.t == T::Int {
                ints.insert(k.clone(), v.i);
            }
            objs.entry(k).or_default().extend(hs.iter().copied());
        }
    }
    let all: Vec<_> = chain.iter().flat_map(|sc| sc.states.values().flat_map(|fns| fns.values().cloned())).collect();
    for _ in 0..3 {
        for f in &all {
            for ins in &f.code {
                let a: Vec<String> = ins.args.iter().take(3).map(|x| low(x.s())).collect();
                let (dest, from): (&str, Vec<Handle>) = match ins.op {
                    Op::Assign | Op::Cast if a.len() >= 2 => {
                        if let Some(&n) = ints.get(&a[1]) {
                            ints.insert(a[0].clone(), n);
                        }
                        (&a[0], objs.get(&a[1]).into_iter().flatten().copied().collect())
                    }
                    Op::PropGet if a.len() >= 3 && a[1] == "self" => {
                        if let Some(&n) = ints.get(&format!("prop:{}", a[0])) {
                            ints.insert(a[2].clone(), n);
                        }
                        (&a[2], objs.get(&format!("prop:{}", a[0])).into_iter().flatten().copied().collect())
                    }
                    Op::CallMethod if a.len() >= 3 => {
                        let on = objs.get(&a[1]).into_iter().flatten().copied();
                        let got: Vec<Handle> = match a[0].as_str() {
                            "getreference" | "getref" | "getactorreference" | "getactorref" => {
                                on.filter(|h| h.alias >= 0).map(|h| Handle::form(model.start_fill(h.form, h.alias))).filter(|h| h.form != 0).collect()
                            }
                            "getlinkedref" | "getnthlinkedref" => on
                                .filter(|h| h.alias < 0)
                                .flat_map(|h| model.world.refs.get(&h.form).map(|r| r.links.iter().map(|l| Handle::form(l.1)).collect::<Vec<_>>()).unwrap_or_default())
                                .collect(),
                            _ => Vec::new(),
                        };
                        (&a[2], got)
                    }
                    _ => continue,
                };
                if !from.is_empty() && dest != "self" {
                    objs.entry(dest.to_string()).or_default().extend(from);
                }
            }
        }
    }
    let (mut switched, mut stages) = (Vec::new(), Vec::new());
    let (mut todo, mut read) = (vec![low(function)], BTreeSet::new());
    while let Some(fname) = todo.pop() {
        if !read.insert(fname.clone()) {
            continue;
        }
        for f in chain.iter().flat_map(|sc| sc.states.values().filter_map(|fns| fns.get(&fname))) {
            for ins in f.code.iter().filter(|i| i.op == Op::CallMethod && i.args.len() >= 3) {
                let (m, obj) = (low(ins.args[0].s()), low(ins.args[1].s()));
                let on = objs.get(&obj).into_iter().flatten().copied().filter(|h| h.alias < 0 && h.form != PLAYER_REF);
                match m.as_str() {
                    "enable" | "enablenowait" => switched.extend(on.map(|h| (h.form, true))),
                    "disable" | "disablenowait" => switched.extend(on.map(|h| (h.form, false))),
                    "setstage" | "setcurrentstageid" => {
                        let stage = match ins.args.get(3) {
                            Some(Arg::Int(n)) => Some(*n),
                            Some(x) => ints.get(&low(x.s())).copied(),
                            None => None,
                        };
                        if let Some(n) = stage.filter(|n| (0..=u16::MAX as i32).contains(n)) {
                            stages.extend(on.map(|h| (h.form, n as u16)));
                        }
                    }
                    _ if obj == "self" => todo.push(m),
                    _ => {}
                }
            }
        }
    }
    (switched, stages)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// (r886, SK_SM_START_RELAY) each quest the server's Story Manager started is one `Quest.Start` to every game, once, and none when a
    /// script's own `Quest.Start` of it already goes out; off: none
    #[test]
    fn r886_sm_starts_are_told_to_every_game_once() {
        let script = Call { native: "Quest.Start".into(), target: 0x2D385, alias: -1, args: Vec::new(), route: Route::Everyone, root: Default::default() };
        let calls = sm_start_calls(true, &[0xF2593, 0xF2593, 0x2D385], &[script]);
        assert_eq!(calls.len(), 1, "{calls:?}");
        assert_eq!((calls[0].native.as_str(), calls[0].target, calls[0].route), ("Quest.Start", 0xF2593, Route::Everyone));
        assert!(sm_start_calls(false, &[0xF2593], &[]).is_empty(), "the off-switch");
    }

    /// (r625) The restore's standing restraints: the last call per actor wins, a void (a not-re-read fragment's SetRestrained) drops
    /// every one before it.
    #[test]
    fn r625_fold_restraints_last_call_wins_and_a_void_clears() {
        assert_eq!(fold_restraints(&[(0x45921, true)]), vec![0x45921]);
        assert_eq!(fold_restraints(&[(0x45921, true), (0x45921, false)]), Vec::<u32>::new());
        assert_eq!(fold_restraints(&[(0x45921, true), (0x32D9F, true), (0, false)]), Vec::<u32>::new());
        assert_eq!(fold_restraints(&[(0, false), (0x32D9F, true)]), vec![0x32D9F]);
    }

    /// (r737) The gym's server: the story's folder has no doors file, SK_CATALOG's are pretty-printed (read as none), the shared
    /// catalogue's are in the catalogue's form: every folder is read, an earlier folder's word first. (r760: SK_PLACED_DOORS_ALL
    /// productionized; its off cases, the first folder with doors files taken whatever it gives, went with the off path.)
    #[test]
    fn r737_every_catalogue_folder_gives_its_placed_doors() {
        let root = std::env::temp_dir().join(format!("sk-r737-doors-{}", std::process::id()));
        let (story, sim, shared) = (root.join("story"), root.join("sim"), root.join("shared"));
        for d in [&story, &sim, &shared] {
            std::fs::create_dir_all(d).unwrap();
        }
        let door = |r: &str, flags: u32| format!(r#""{r}": {{"locked": false, "lock": null, "load": false, "scale": 1.0, "flags": {flags}, "story": []}}"#);
        std::fs::write(sim.join("helgen-doors.json"), "{\n \"doors\": {\n  \"0010757B\": {\n   \"locked\": false,\n   \"scale\": 1.0,\n   \"flags\": 1024\n  }\n }\n}\n").unwrap();
        // (an earlier folder's word stands: 000E3A79 there with an open-by-default candidate bit, here without)
        std::fs::write(sim.join("keep-doors.json"), format!(r#"{{"doors": {{{}}}}}"#, door("000E3A79", 4))).unwrap();
        std::fs::write(shared.join("i-000371DD-doors.json"), format!(r#"{{"doors": {{{}, {}}}}}"#, door("00045F3C", 0), door("000E3A79", 0))).unwrap();
        let dirs = vec![story.clone(), sim.clone(), shared.clone(), sim.clone()];
        let mut m = crate::papyrus::model::Model::default();
        assert_eq!(placed_doors_from(&mut m, &dirs), 3, "every folder is read, each once (entries: the keep's 1, the shared file's 2)");
        assert_eq!(m.placed_doors.len(), 2, "two doors");
        assert_eq!(m.placed_door_open(0x45F3C), Some(false), "the hidden door's placed state: shut");
        assert_eq!(m.placed_door_open(0xE3A79), None, "the earlier folder's flags stand (a candidate bit: not known)");
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn r604_owner_adoptions_count_the_same_whoever_is_host_and_never_a_command_sent_to_every_game() {
        // build 412 leg 11: Paarthurnax 0003C57D (owner #3), DragonActorSCRIPT.onLoad's registrations and QF_MQ206's landing marker;
        // build 409 had the host = his owner and logged nothing, 412 had host #2 and logged 21 `scene` lines for the same commands
        const PAARTHURNAX: u32 = 0x3C57D;
        const DRAGON: u32 = 0xFDAE9; // felled by the server's fight (r604 SK_FALLEN_TO_ALL): to every game
        let call = |native: &str, target: u32, route: Route| Call { native: native.into(), target, alias: -1, args: vec![], route, root: Default::default() };
        let calls = vec![
            call("Form.RegisterForAnimationEvent", PAARTHURNAX, Route::Owner(PAARTHURNAX)),
            call("Actor.SetForcedLandingMarker", PAARTHURNAX, Route::Owner(PAARTHURNAX)),
            call("Actor.SetGhost", DRAGON, Route::Owner(DRAGON)),
            call("ObjectReference.Enable", 0x1234, Route::Everyone),
            call("Scene.Start", 0x5678, Route::Host),
            call("Game.RequestSave", 0, Route::Dropped),
        ];
        let to_all = |f: u32| f == DRAGON;
        let owner_of = |_| 3u16;
        let as_owner = owner_adoptions(&calls, to_all, owner_of, 3); // 409: the host is his owner
        let as_other = owner_adoptions(&calls, to_all, owner_of, 2); // 412: another game is the host
        assert_eq!(as_owner, as_other, "the host election does not change the count");
        assert_eq!(
            as_owner,
            vec![("Form.RegisterForAnimationEvent:0003C57D".to_string(), 3), ("Actor.SetForcedLandingMarker:0003C57D".to_string(), 3)],
            "only the owner-alone commands, once each: not the felled dragon's (every game), the world's, a scene's (the host's) or a dropped one"
        );
        // the host's skip of an owner-routed command is not `scene` (counted once above); its own engine's outcome still is
    }

    #[test]
    fn every_party_size_gets_its_own_seats_and_no_one_is_stacked() {
        let ty = "objectreference".to_string();
        let seat_cmd = Call { native: "Actor.SetVehicle".into(), target: PLAYER_REF, alias: -1, args: vec![CmdArg::Form(0x000BB970, ty.clone())], route: Route::Everyone, root: Default::default() };
        assert_eq!(personalize(&seat_cmd, 1).len(), 1, "slot 1 keeps the script's seat");
        // Any party size: every slot its own spot, the carts filled evenly, nobody on top of anyone.
        for party in [3usize, 8, 16, 32] {
            let mut spots: Vec<(u32, [f32; 4])> = vec![(0x000BB970, [-15.0, -68.0, 173.0, 0.0])];
            spots.extend((2..=party).map(|k| seat(&SET_PIECES[0], k)));
            let per_cart = |c: u32| spots.iter().filter(|s| s.0 == c).count() as i64;
            assert!((per_cart(0x000BB970) - per_cart(0x000B9DF3)).abs() <= 1, "party of {party}: carts filled evenly");
            for (a, sa) in spots.iter().enumerate() {
                for sb in &spots[a + 1..] {
                    let d = (sa.1[0] - sb.1[0]).hypot(sa.1[1] - sb.1[1]);
                    assert!(sa.0 != sb.0 || d >= if party <= 8 { 25.0 } else { 9.0 }, "party of {party}: two players {d} apart");
                }
            }
            for (c, p) in &spots {
                let v = SET_PIECES[0].vehicles.iter().find(|v| v.form == *c).unwrap();
                for t in v.taken {
                    assert!((p[0] - t[0]).hypot(p[1] - t[1]) >= if party <= 8 { 25.0 } else { 9.0 }, "party of {party}: a player on a rider's seat");
                }
            }
        }
        let mut seats = Vec::new();
        for slot in 2..=4 {
            let out = personalize(&seat_cmd, slot);
            assert_eq!(out.len(), 2);
            assert_eq!(out[1].native, "ShieldKin.SeatOffset");
            let CmdArg::Form(cart, _) = out[0].args[0] else { panic!() };
            seats.push((cart, format!("{:?}", out[1].args)));
        }
        seats.dedup();
        assert_eq!(seats.len(), 3, "three distinct extra seats");
        assert!(seats.iter().any(|(c, _)| *c == 0x000B9DF3), "spread over both carts");
        let mv = Call { native: "Game.PlayerDelayedMoveTo".into(), target: 0, alias: -1, args: vec![CmdArg::Form(0x05000800, ty)], route: Route::Everyone, root: Default::default() };
        let nudges: Vec<String> = (2..=8).map(|k| format!("{:?}", personalize(&mv, k)[1].args)).collect();
        assert_eq!(nudges.iter().collect::<std::collections::BTreeSet<_>>().len(), 7, "every slot its own spot");
        let npc = Call { native: "Actor.SetVehicle".into(), target: 0x0001B131, alias: -1, args: vec![CmdArg::Form(0x000BB970, "objectreference".into())], route: Route::Owner(0x0001B131), root: Default::default() };
        assert_eq!(personalize(&npc, 3).len(), 1, "NPCs keep their seats");
    }

    #[test]
    fn a_new_game_starts_the_start_game_enabled_quests_on_the_server() {
        // quest 0x101 is Start Game Enabled with start-up stage 0 (the load marked it running quietly, as `start_game_enabled` does);
        // 0x102 is not; 0x103 is but ran already (a stage done: a restored campaign)
        let d = sk_sim::ai::dialogue::Dialogue::parse("Q 00000101 A flags=1 priority=0\nQ 00000102 B flags=0 priority=0\nQ 00000103 C flags=1 priority=0\n").unwrap();
        let mut model = Model::default();
        model.startup_stage.insert(0x101, 0);
        model.startup_stage.insert(0x103, 0);
        crate::papyrus::runtime::start_game_enabled(&mut model, &d);
        model.quests.get_mut(&0x103).unwrap().done.insert(5);
        let vm = Vm::new(Box::new(|_: &str| None));
        let mut s = Story { model, vm, forms: BTreeMap::new(), navmesh: None, dialogue: Some(d), scenes: None, scene_clock: None, stages_run: 0, commands: 0, errors: 0, restored_at: BTreeMap::new(), restored_foes: Vec::new(), restored_pairs: Vec::new(), restored_restraints: Vec::new(), restored_ledger: Vec::new(), restored_scene_at: Vec::new(), seeded_running: BTreeSet::new(), seed_timers: Vec::new(), items_taken: BTreeSet::new(), inv_taken: BTreeMap::new(), crossings: BTreeMap::new(), duels: Default::default(), rend: BTreeMap::new(), kill_stages: None, ref_anim: None, enables_exact: false, record_bodies: Vec::new(), record_made: BTreeSet::new(), record_two: BTreeSet::new(), kept: None, alias_order_reads: Default::default(), seats: Default::default(), fact_grid_cell: fact_grid_cell_on(), fact_cells: Default::default(), scene_stage_phases: Default::default() };
        let out = s.start_new_game(1.0);
        assert!(s.model.quests[&0x101].done.contains(&0) && s.model.quests[&0x101].initialized, "started for real: its start-up stage set (old code: running, no stage)");
        assert!(out.events.iter().any(|e| e.starts_with("start ")), "{:?}", out.events);
        assert!(!s.model.quests.contains_key(&0x102));
        assert!(!s.model.quests[&0x103].done.contains(&0), "a quest that ran is not started again");
        let again = s.start_new_game(2.0);
        assert!(again.events.is_empty(), "once: {:?}", again.events);
    }

    #[test]
    fn a_new_game_starts_the_main_quest_on_the_server_with_no_games_report() {
        // (r444, the lock-down) MQ101 is not Start Game Enabled (flags 0x100, Run Once): the engine's new game starts it and its stage 0
        // runs. Before, the host's report set MQ101 0 (gym batch-1202-1033); under SK_STRICT_STORY that report is refused, so the
        // server must start it itself. A restored campaign (a stage done) is not started again.
        let mq101 = crate::carts::MQ101;
        let d = sk_sim::ai::dialogue::Dialogue::parse(&format!("Q {mq101:08X} MQ101 flags=100 priority=80\n")).unwrap();
        let mk = |d: sk_sim::ai::dialogue::Dialogue| {
            let vm = Vm::new(Box::new(|_: &str| None));
            Story { model: Model::default(), vm, forms: BTreeMap::new(), navmesh: None, dialogue: Some(d), scenes: None, scene_clock: None, stages_run: 0, commands: 0, errors: 0, restored_at: BTreeMap::new(), restored_foes: Vec::new(), restored_pairs: Vec::new(), restored_restraints: Vec::new(), restored_ledger: Vec::new(), restored_scene_at: Vec::new(), seeded_running: BTreeSet::new(), seed_timers: Vec::new(), items_taken: BTreeSet::new(), inv_taken: BTreeMap::new(), crossings: BTreeMap::new(), duels: Default::default(), rend: BTreeMap::new(), kill_stages: None, ref_anim: None, enables_exact: false, record_bodies: Vec::new(), record_made: BTreeSet::new(), record_two: BTreeSet::new(), kept: None, alias_order_reads: Default::default(), seats: Default::default(), fact_grid_cell: fact_grid_cell_on(), fact_cells: Default::default(), scene_stage_phases: Default::default() }
        };
        let mut s = mk(d.clone());
        s.start_new_game(1.0);
        assert_eq!(s.stage_of(mq101), Some(0), "the server's new game starts MQ101 at stage 0 by itself");
        assert!(s.model.quests[&mq101].running && s.model.quests[&mq101].done.contains(&0));
        // a restored campaign: MQ101 already past 0 is left alone
        let mut r = mk(d);
        r.model.quests.entry(mq101).or_default().done.insert(250);
        r.model.quests.get_mut(&mq101).unwrap().stage = 250;
        r.start_new_game(1.0);
        assert!(!r.model.quests[&mq101].done.contains(&0), "a campaign past the start is not restarted");
    }

    #[test]
    fn objective_display_is_the_servers_record_for_every_game() {
        let mut model = Model::default();
        model.bindings.insert(0x35D5F, Default::default());
        model.bindings.get_mut(&0x35D5F).unwrap().editor_id = "MQ201".into();
        let vm = Vm::new(Box::new(|_: &str| None));
        let mut s = Story { model, vm, forms: [("MQ201".to_string(), 0x35D5F)].into(), navmesh: None, dialogue: None, scenes: None, scene_clock: None, stages_run: 0, commands: 0, errors: 0, restored_at: BTreeMap::new(), restored_foes: Vec::new(), restored_pairs: Vec::new(), restored_restraints: Vec::new(), restored_ledger: Vec::new(), restored_scene_at: Vec::new(), seeded_running: BTreeSet::new(), seed_timers: Vec::new(), items_taken: BTreeSet::new(), inv_taken: BTreeMap::new(), crossings: BTreeMap::new(), duels: Default::default(), rend: BTreeMap::new(), kill_stages: None, ref_anim: None, enables_exact: false, record_bodies: Vec::new(), record_made: BTreeSet::new(), record_two: BTreeSet::new(), kept: None, alias_order_reads: Default::default(), seats: Default::default(), fact_grid_cell: fact_grid_cell_on(), fact_cells: Default::default(), scene_stage_phases: Default::default() };
        assert!(s.objective_call(0x35D5F).is_none(), "nothing recorded, nothing to say");
        assert!(s.objective_calls().is_empty());
        let q = s.model.quests.entry(0x35D5F).or_default();
        q.objectives.insert(5, "completed".into());
        q.objectives.insert(10, "displayed".into());
        q.objectives.insert(20, "displayed".into());
        q.objectives.insert(30, "failed".into());
        let c = s.objective_call(0x35D5F).unwrap();
        assert_eq!((c.native.as_str(), c.target, c.route), ("ShieldKin.SyncObjectives", 0x35D5F, Route::Everyone));
        let texts: Vec<_> = c.args.iter().map(|a| if let CmdArg::Str(t) = a { t.clone() } else { panic!() }).collect();
        assert_eq!(texts, ["10,20", "5", "30"]);
        assert_eq!(format!("{:?}", s.objective_call(0x35D5F).unwrap().args), format!("{:?}", c.args), "idempotent: same record, same command");
        assert_eq!(s.objective_calls().len(), 1, "the late joiner's snapshot");
        let events = ["active MQ201 on".to_string(), "objectives MQ106 all completed".to_string(), "stage 00035D5F 1".to_string()];
        assert_eq!(s.quests_touched(Some((0x32926, 200)), &events), vec![0x32926, 0x35D5F]);
    }

    #[test]
    fn the_activate_parents_file_brings_the_trigger_volumes_an_old_catalogue_lacks() {
        // mq-run round 12: the gym's shared catalogue has no XP lines, so the server's story had no trigger volume (MQ106 20, the
        // Sleeping Giant's room trigger 0003FB03, came only from a game's report and its ::playerInRoom_var never set): gym.sh's
        // per-build file carries them with the XA lines.
        let vm = Vm::new(Box::new(|_: &str| None));
        let mut s = Story { model: Model::default(), vm, forms: Default::default(), navmesh: None, dialogue: None, scenes: None, scene_clock: None, stages_run: 0, commands: 0, errors: 0, restored_at: BTreeMap::new(), restored_foes: Vec::new(), restored_pairs: Vec::new(), restored_restraints: Vec::new(), restored_ledger: Vec::new(), restored_scene_at: Vec::new(), seeded_running: BTreeSet::new(), seed_timers: Vec::new(), items_taken: BTreeSet::new(), inv_taken: BTreeMap::new(), crossings: BTreeMap::new(), duels: Default::default(), rend: BTreeMap::new(), kill_stages: None, ref_anim: None, enables_exact: false, record_bodies: Vec::new(), record_made: BTreeSet::new(), record_two: BTreeSet::new(), kept: None, alias_order_reads: Default::default(), seats: Default::default(), fact_grid_cell: fact_grid_cell_on(), fact_cells: Default::default(), scene_stage_phases: Default::default() };
        let n = s.add_activate_parents("XA 0001A000 0001B000\nXP 0003FB03 152.09 213.06 107.94 1 1.0000\nXP 00000AAA 10 10 10 2 2.0\nXP 00000BBB 1 1 1 0 1.0\nXP bad\n");
        assert_eq!(n, 3, "one XA, a box and a sphere (type 0 is no volume; a broken line is skipped)");
        let w = &s.model.world;
        assert_eq!(w.activate_parents.get(&0x1A000), Some(&vec![0x1B000]));
        assert_eq!(w.primitives.get(&0x3FB03), Some(&([152.09, 213.06, 107.94], false)));
        assert_eq!(w.primitives.get(&0xAAA), Some(&([20.0, 20.0, 20.0], true)), "scaled half-extents, a sphere");
        assert!(!w.primitives.contains_key(&0xBBB));
    }

    /// Round 163: Dragonrend's grounding (Prevent Flying, 22 s in word 3) lapses after its last word, not while the dragon is in its
    /// bleedout or the server's ground fight holds it; SetNoBleedoutRecovery(false) ends the bleedout (MQ206 230 on Alduin); a script's
    /// SetAllowFlying(false) never lapses. With SK_STORY_REND_LAPSE=0 the landing stays for good (round 99's rule): the test fails.
    #[test]
    fn dragonrends_grounding_lapses_after_its_effect_unless_held() {
        const ALDUIN: u32 = 0x0004_424B;
        const OTHER: u32 = 0x0004_4C00;
        let vm = Vm::new(Box::new(|_: &str| None));
        let mut s = Story { model: Model::default(), vm, forms: Default::default(), navmesh: None, dialogue: None, scenes: None, scene_clock: None, stages_run: 0, commands: 0, errors: 0, restored_at: BTreeMap::new(), restored_foes: Vec::new(), restored_pairs: Vec::new(), restored_restraints: Vec::new(), restored_ledger: Vec::new(), restored_scene_at: Vec::new(), seeded_running: BTreeSet::new(), seed_timers: Vec::new(), items_taken: BTreeSet::new(), inv_taken: BTreeMap::new(), crossings: BTreeMap::new(), duels: Default::default(), rend: BTreeMap::new(), kill_stages: None, ref_anim: None, enables_exact: false, record_bodies: Vec::new(), record_made: BTreeSet::new(), record_two: BTreeSet::new(), kept: None, alias_order_reads: Default::default(), seats: Default::default(), fact_grid_cell: fact_grid_cell_on(), fact_cells: Default::default(), scene_stage_phases: Default::default() };
        let rend = [sk_sim::combat::shouts::DRAGONREND_EFFECT, sk_sim::combat::shouts::DRAGONREND_PREVENT_FLYING];
        s.effects_applied(ALDUIN, &rend, 100.0);
        s.model.landing.insert(OTHER, 100.0); // (a script's SetAllowFlying(false))
        assert!(s.grounded_since(ALDUIN).is_some());
        s.effects_applied(ALDUIN, &rend, 116.0); // (the next word renews it)
        assert!(s.rend_lapses(130.0, |_| false).is_empty(), "16 s after the last word: still grounded");
        assert!(s.rend_lapses(140.0, |_| true).is_empty(), "the ground fight holds him");
        s.model.bleeding.insert(ALDUIN, 120.0);
        assert!(s.rend_lapses(140.0, |_| false).is_empty(), "his bleedout holds him");
        let calls = vec![Call { native: "Actor.SetNoBleedoutRecovery".into(), target: ALDUIN, alias: -1, args: vec![CmdArg::Bool(false)], route: Route::Everyone, root: Default::default() }];
        s.bleedout_recoveries(&calls);
        assert_eq!(s.rend_lapses(140.0, |_| false), vec![ALDUIN], "out of his bleedout, 24 s after the word: he may fly");
        assert!(s.grounded_since(ALDUIN).is_none());
        assert!(s.grounded_since(OTHER).is_some(), "a script's grounding never lapses");
    }

    #[test]
    fn the_authoritys_objective_report_is_merged_forward_only() {
        let vm = Vm::new(Box::new(|_: &str| None));
        let mut s = Story { model: Model::default(), vm, forms: Default::default(), navmesh: None, dialogue: None, scenes: None, scene_clock: None, stages_run: 0, commands: 0, errors: 0, restored_at: BTreeMap::new(), restored_foes: Vec::new(), restored_pairs: Vec::new(), restored_restraints: Vec::new(), restored_ledger: Vec::new(), restored_scene_at: Vec::new(), seeded_running: BTreeSet::new(), seed_timers: Vec::new(), items_taken: BTreeSet::new(), inv_taken: BTreeMap::new(), crossings: BTreeMap::new(), duels: Default::default(), rend: BTreeMap::new(), kill_stages: None, ref_anim: None, enables_exact: false, record_bodies: Vec::new(), record_made: BTreeSet::new(), record_two: BTreeSet::new(), kept: None, alias_order_reads: Default::default(), seats: Default::default(), fact_grid_cell: fact_grid_cell_on(), fact_cells: Default::default(), scene_stage_phases: Default::default() };
        let (q, r) = parse_objective_record("objectives 00035D5F d=10,20 c=5 f=").unwrap();
        assert_eq!((q, r.len()), (0x35D5F, 3));
        assert!(s.objective_call(q).is_none(), "nothing reported yet");
        assert!(s.report_objectives(q, &r), "the first report changes the record");
        assert!(!s.report_objectives(q, &r), "the same report again changes nothing (no ledger line, no resend)");
        let c = s.objective_call(q).unwrap();
        let texts: Vec<_> = c.args.iter().map(|a| if let CmdArg::Str(t) = a { t.clone() } else { panic!() }).collect();
        assert_eq!(texts, ["10,20", "5", ""]);
        assert!(s.report_objectives(q, &[(10, "completed"), (20, "failed")]), "displayed -> completed/failed moves forward");
        assert!(!s.report_objectives(q, &[(10, "displayed"), (5, "displayed")]), "a stale report never takes a state back");
        assert_eq!(s.objective_record(q).unwrap(), "objectives 00035D5F d= c=5,10 f=20");
        assert!(parse_objective_record("objectives zz d=1").is_none());
        assert_eq!(s.objective_calls().len(), 1, "a late joiner is told it");
    }

    #[test]
    fn objective_records_survive_a_restart() {
        let mk = || {
            let mut model = Model::default();
            model.bindings.insert(0x35D5F, Default::default());
            let vm = Vm::new(Box::new(|_: &str| None));
            Story { model, vm, forms: BTreeMap::new(), navmesh: None, dialogue: None, scenes: None, scene_clock: None, stages_run: 0, commands: 0, errors: 0, restored_at: BTreeMap::new(), restored_foes: Vec::new(), restored_pairs: Vec::new(), restored_restraints: Vec::new(), restored_ledger: Vec::new(), restored_scene_at: Vec::new(), seeded_running: BTreeSet::new(), seed_timers: Vec::new(), items_taken: BTreeSet::new(), inv_taken: BTreeMap::new(), crossings: BTreeMap::new(), duels: Default::default(), rend: BTreeMap::new(), kill_stages: None, ref_anim: None, enables_exact: false, record_bodies: Vec::new(), record_made: BTreeSet::new(), record_two: BTreeSet::new(), kept: None, alias_order_reads: Default::default(), seats: Default::default(), fact_grid_cell: fact_grid_cell_on(), fact_cells: Default::default(), scene_stage_phases: Default::default() }
        };
        let mut s = mk();
        let q = s.model.quests.entry(0x35D5F).or_default();
        q.objectives.insert(5, "completed".into());
        q.objectives.insert(10, "displayed".into());
        q.objectives.insert(30, "failed".into());
        let line = s.objective_record(0x35D5F).unwrap();
        assert_eq!(line, "objectives 00035D5F d=10 c=5 f=30");
        let mut r = mk();
        r.restore_objectives(&[parse_objective_record(&line).unwrap()]);
        assert_eq!(r.objective_record(0x35D5F).unwrap(), line);
        assert_eq!(format!("{:?}", r.objective_call(0x35D5F).unwrap().args), format!("{:?}", s.objective_call(0x35D5F).unwrap().args));
        assert!(parse_objective_record("quest 00035D5F stage 10 seq 1 by #1").is_none());
        assert_eq!(parse_objective_record("objectives 00035D5F d= c= f=").unwrap().1.len(), 0);
    }

    /// (r787, 12-17) A seeded start takes the saves' objective display (m8ck-cave: MQ102 shows 10, its RiverwoodFriend), forward only;
    /// the ledger's own record, restored after it, replaces its quest's (main.rs's order); a quest the ledger lacks keeps the saves'.
    #[test]
    fn a_seeded_start_shows_the_saves_objectives_and_the_ledger_wins() {
        const MQ102: u32 = 0x4E50D;
        const OTHER: u32 = 0x105A60;
        let vm = Vm::new(Box::new(|_: &str| None));
        let mut s = Story { model: Model::default(), vm, forms: Default::default(), navmesh: None, dialogue: None, scenes: None, scene_clock: None, stages_run: 0, commands: 0, errors: 0, restored_at: BTreeMap::new(), restored_foes: Vec::new(), restored_pairs: Vec::new(), restored_restraints: Vec::new(), restored_ledger: Vec::new(), restored_scene_at: Vec::new(), seeded_running: BTreeSet::new(), seed_timers: Vec::new(), items_taken: BTreeSet::new(), inv_taken: BTreeMap::new(), crossings: BTreeMap::new(), duels: Default::default(), rend: BTreeMap::new(), kill_stages: None, ref_anim: None, enables_exact: false, record_bodies: Vec::new(), record_made: BTreeSet::new(), record_two: BTreeSet::new(), kept: None, alias_order_reads: Default::default(), seats: Default::default(), fact_grid_cell: fact_grid_cell_on(), fact_cells: Default::default(), scene_stage_phases: Default::default() };
        assert!(s.objective_call(MQ102).is_none(), "a seed's ledger with no objectives record: nothing to show");
        s.model.quests.entry(OTHER).or_default().objectives.insert(5, "completed".into()); // (what the server's own scripts set)
        let saved: BTreeMap<u32, Vec<(i32, &'static str)>> = [(MQ102, vec![(10, "displayed")]), (OTHER, vec![(5, "displayed"), (10, "displayed")])].into_iter().collect();
        assert_eq!(s.seed_objectives(&saved), vec![MQ102, OTHER]);
        let args = |s: &Story, q| format!("{:?}", s.objective_call(q).unwrap().args);
        assert_eq!(args(&s, MQ102), format!("{:?}", [CmdArg::Str("10".into()), CmdArg::Str("".into()), CmdArg::Str("".into())]), "every game is told MQ102 shows 10");
        assert_eq!(s.objective_record(OTHER).unwrap(), "objectives 00105A60 d=10 c=5 f=", "forward only: the saves' 5 displayed takes nothing back");
        assert!(s.seed_objectives(&saved).is_empty(), "again: nothing changes");
        s.restore_objectives(&[parse_objective_record("objectives 0004E50D d= c=10,30 f=").unwrap()]);
        assert_eq!(s.objective_record(MQ102).unwrap(), "objectives 0004E50D d= c=10,30 f=", "the ledger's record wins");
        assert_eq!(s.objective_record(OTHER).unwrap(), "objectives 00105A60 d=10 c=5 f=", "a quest the ledger lacks keeps the saves'");
    }

    #[test]
    fn a_started_quest_sets_its_startup_stage_once() {
        let mut model = Model::default();
        model.startup_stage.insert(0x101, 5);
        let mut vm = Vm::new(Box::new(|_: &str| None));
        assert!(model.start(&mut vm, 0x101));
        let q = &model.quests[&0x101];
        assert!(q.running && q.stage == 5 && q.done.contains(&5), "start-up stage set on start");
        assert_eq!(model.events.iter().filter(|e| e.starts_with("stage ")).count(), 1);
        // a stage asked of a stopped quest: it starts (start-up stage first), then the asked stage
        assert!(model.set_stage(&mut vm, 0x102, 10) && model.quests[&0x102].stage == 10 && model.quests[&0x102].done.len() == 1);
        model.startup_stage.insert(0x103, 7);
        assert!(model.set_stage(&mut vm, 0x103, 20) && model.quests[&0x103].done.len() == 2, "start-up 7 then 20");
        // the asked stage IS the start-up stage: it runs once, and the request is not a duplicate
        model.startup_stage.insert(0x104, 0);
        assert!(model.set_stage(&mut vm, 0x104, 0), "asked 0 on a stopped quest whose start-up is 0");
    }

    /// (12-15; r928, row main::npc_batch::live-position removed) e43cdae7: 0004D367 stood at its record's place on the server and all three
    /// saves had it behind a wall. Whatever the checkpoint has (nothing, the actor's place, another's), the server's place for a held
    /// actor is its own: the checkpoint's, the saves' vote, else the record's. No game's batch is asked for one.
    #[test]
    fn a_held_actors_place_is_the_checkpoints_else_the_records() {
        use crate::papyrus::model::Ref;
        use crate::savefile::{Place, Seeds};
        use std::rc::Rc;
        let mut s = bare_story(&[]);
        let (held, voted, cell) = (0x4D367, 0x4D368, 0x5DE24);
        let home = [-2079., -5227., -1333.];
        let there = [-3445., -5497., -1227.];
        Rc::make_mut(&mut s.model.world.cells).insert(cell, crate::papyrus::model::CellData { interior: true, ..Default::default() });
        for form in [held, voted] {
            Rc::make_mut(&mut s.model.world.refs).insert(form, Ref { base: 0x10A1A6, cell, pos: home, ..Default::default() });
        }
        let mut seeds = Seeds::default();
        seeds.places.insert(voted, Place { space: cell, pos: there, yaw: 0.0 });
        assert_eq!(s.seed_places(&seeds), 1);
        assert_eq!(s.ref_place(held), Some((cell, home)), "a checkpoint that lacks it: the record's place");
        assert_eq!(s.ref_place(voted), Some((cell, there)), "the saves' vote");
        assert!(s.server_moved(held, cell, there));
        assert_eq!(s.ref_place(held), Some((cell, there)), "then wherever the server moves it");
    }

    #[test]
    fn starts_dead_only_on_placed_actors_and_saved_flags_win() {
        use std::rc::Rc;
        use crate::papyrus::model::Ref;
        let mut s = bare_story(&[]);
        let (a, b, door) = (0x5329D, 0x5329E, 0x528C2);
        let world = &mut s.model.world;
        Rc::make_mut(&mut world.types).insert(0x55953, "NPC_".into());
        for f in [a, b, door] {
            Rc::make_mut(&mut world.types).insert(f, if f == door { "REFR" } else { "ACHR" }.into());
            Rc::make_mut(&mut world.refs).insert(f, Ref { base: 0x55953, cell: 0x152AA, ..Default::default() });
        }
        world.initially_disabled.insert(b);
        let ids = s.starts_dead("SD 0005329D\nSD 0005329E\nSD 0005329D\nSD FF123456\nSD 000528C2\nSD 00000014\nSD bad!\n", None);
        assert_eq!(ids, [a,b]);
        assert!(s.is_dead(a) && s.is_dead(b) && !s.is_dead(door));
        assert!(s.ref_enabled(a) && !s.ref_enabled(b));
        let w = crate::savefile::ServerWorld::parse("v 1\nA 0005329D 000152AA 0 0 0 - 1 0\n").unwrap();
        s.apply_server_world_flags(&w);
        assert!(!s.is_dead(a) && s.is_dead(b));
        assert!(s.starts_dead("SD 0005329D", Some(&w)).is_empty());
        assert!(!s.is_dead(a));
    }

    /// (r1125) Leg 05c's checkpoint: no `D` line, so its `dead 0` for a corpse of Ustengrav is no word that it lives; with `D 1` it is.
    #[test]
    fn a_checkpoint_that_never_heard_of_deaths_raises_no_placed_corpse() {
        use std::rc::Rc;
        use crate::papyrus::model::Ref;
        const CORPSE: u32 = 0x523BE;
        const LIVING: u32 = 0x39994;
        let sd = "SD 000523BE\n";
        let play = |known: &str, fixed: bool| {
            let mut s = bare_story(&[]);
            let world = &mut s.model.world;
            Rc::make_mut(&mut world.types).insert(0x4192C, "NPC_".into());
            for f in [CORPSE, LIVING] {
                Rc::make_mut(&mut world.types).insert(f, "ACHR".into());
                Rc::make_mut(&mut world.refs).insert(f, Ref { base: 0x4192C, cell: 0x152AA, ..Default::default() });
            }
            let mut w = crate::savefile::ServerWorld::parse(&format!("v 1\n{known}A 000523BE 000152AA 0 0 0 - 1 0\nA 00039994 000152AA 0 0 0 - 1 0\n")).unwrap();
            if fixed {
                w.placed_dead(sd);
            }
            let told = s.starts_dead(sd, Some(&w));
            s.apply_server_world_flags(&w);
            assert!(!s.is_dead(LIVING), "a living one of the same checkpoint stays alive");
            assert_eq!(told.contains(&CORPSE), s.is_dead(CORPSE));
            s.is_dead(CORPSE)
        };
        assert!(!play("", false), "the fault: the corpse stands up on the server");
        assert!(play("", true), "it stays dead");
        assert!(!play("D 1\n", true), "a server that knew it raised keeps it alive");
    }

    fn bare_story(quests: &[(u32, i32)]) -> Story {
        let mut model = Model::default();
        for &(q, startup) in quests {
            model.bindings.insert(q, crate::papyrus::model::QuestBinding { editor_id: "-".into(), ..Default::default() });
            model.startup_stage.insert(q, startup);
        }
        let vm = Vm::new(Box::new(|_: &str| None));
        Story { model, vm, forms: BTreeMap::new(), navmesh: None, dialogue: None, scenes: None, scene_clock: None, stages_run: 0, commands: 0, errors: 0, restored_at: BTreeMap::new(), restored_foes: Vec::new(), restored_pairs: Vec::new(), restored_restraints: Vec::new(), restored_ledger: Vec::new(), restored_scene_at: Vec::new(), seeded_running: BTreeSet::new(), seed_timers: Vec::new(), items_taken: BTreeSet::new(), inv_taken: BTreeMap::new(), crossings: BTreeMap::new(), duels: Default::default(), rend: BTreeMap::new(), kill_stages: None, ref_anim: None, enables_exact: false, record_bodies: Vec::new(), record_made: BTreeSet::new(), record_two: BTreeSet::new(), kept: None, alias_order_reads: Default::default(), seats: Default::default(), fact_grid_cell: fact_grid_cell_on(), fact_cells: Default::default(), scene_stage_phases: Default::default() }
    }

    /// A game reports MQ202 130 for a quest the server hasn't started: the server starts it, its startup stage runs
    /// first, then 130. The outcome says so (`before`), so the ledger writes and tells them in that order and its last
    /// line is 130, not the startup stage (which a game that has run it would otherwise be dragged back to).
    #[test]
    fn a_quest_started_for_a_stage_puts_its_startup_before_it() {
        let mut s = bare_story(&[(0x36191, 5)]);
        let out = s.set_stage(0x36191, 130, 1.0);
        assert_eq!(out.stages, vec![(0x36191, 5)]);
        assert_eq!(out.before, 1, "the startup stage was set before the asked one");
        assert_eq!(s.stage_of(0x36191), Some(130));
        // a running quest: nothing comes before
        let out = s.set_stage(0x36191, 140, 2.0);
        assert!(out.stages.is_empty() && out.before == 0);
    }

    /// The engine's SetStage (SkyrimVR.exe 0x1403803D0): a lower stage, done or not, never lowers the current stage; one not yet
    /// done runs. batch-1120-1115: the party at MQ102A 60, a player leaving Riverwood runs MQ102PlayerScript.OnLocationChange's
    /// SetStage(55): 55 runs, GetStage stays 60 (every game read 60; the server had stepped back to 55). A resumed ledger the same.
    #[test]
    fn a_lower_stage_runs_and_the_current_stage_stays() {
        let mut s = bare_story(&[(0x2BF9C, 3)]);
        for st in [10, 20, 30] {
            s.set_stage(0x2BF9C, st, 1.0);
        }
        assert_eq!(s.stage_of(0x2BF9C), Some(30));
        let out = s.set_stage(0x2BF9C, 10, 2.0);
        assert!(out.events.is_empty() && out.stages.is_empty(), "a done stage does not re-run");
        assert_eq!(s.stage_of(0x2BF9C), Some(30), "nor does it lower the stage");
        s.set_stage(0x2BF9C, 25, 3.0);
        assert!(s.is_done(0x2BF9C, 25), "a lower stage not yet done runs");
        assert_eq!(s.stage_of(0x2BF9C), Some(30), "and GetStage stays at the higher stage");
        // resume: an old ledger whose last line was a lower stage replays to the engine's stage
        let mut r = bare_story(&[(0x2BF9C, 3)]);
        r.restore(&[(0x2BF9C, 3), (0x2BF9C, 10), (0x2BF9C, 20), (0x2BF9C, 30), (0x2BF9C, 10)]);
        assert_eq!(r.stage_of(0x2BF9C), Some(30));
    }

    /// Against a real cache when SK_GAMEDATA_CACHE points at one (Bethesda data never ships with the repo).
    #[test]
    fn mq101_fork_follows_the_choice() {
        let Ok(dir) = std::env::var("SK_GAMEDATA_CACHE") else { return };
        let mut s = Story::load(Path::new(&dir)).unwrap();
        // Ralof's path (FactionPath = 2); its chain reaches stage 250, whose entries read FactionPath mid-run.
        let mut events = s.set_stage(0x0003372B, 220, 1.0).events;
        for t in 2..30 {
            events.extend(s.tick(t as f64).events);
        }
        assert_eq!(s.model.quest_vars.get(&(0x0003372B, "::factionpath_var".to_string())), Some(&2.0));
        assert!(events.iter().any(|e| e.starts_with("stage MQ101 250")), "{events:?}");
        assert!(events.iter().any(|e| e == "cmd Scene.Start 0004E1E2"), "Ralof's keep scene: {events:?}");
        assert!(!events.iter().any(|e| e == "cmd Scene.Start 00020167"), "not Hadvar's");
    }

    /// batch-1120-1115, reproduced from the run's own campaign (tests/data/mq102-stepback-ledger.txt, the leg's pristine ledger off
    /// m8ck-cave) and the leg's stages, then a player leaving Riverwood (MQ102PlayerScript.OnLocationChange: SetStage MQ102A 55 and MQ102
    /// 50, neither run yet): both run, and no quest's current stage goes down (the engine's SetStage, SkyrimVR.exe 0x1403803D0). The old
    /// model put MQ102A at 55 and MQ102 at 50 while every game read 60. Against a real cache (SK_GAMEDATA_CACHE, else SK_CATALOG).
    #[test]
    fn mq102_leaving_riverwood_never_steps_back() {
        let Some(dir) = std::env::var("SK_GAMEDATA_CACHE").ok().or_else(|| std::env::var("SK_CATALOG").ok()) else { return };
        let Ok(mut s) = Story::load(Path::new(&dir)) else { return };
        let ledger = include_str!("../tests/data/mq102-stepback-ledger.txt");
        let history: Vec<(u32, u16)> = ledger
            .lines()
            .filter_map(|l| {
                let t: Vec<&str> = l.split_whitespace().collect();
                (t.len() >= 4 && t[0] == "quest" && t[2] == "stage").then(|| Some((u32::from_str_radix(t[1], 16).ok()?, t[3].parse().ok()?))).flatten()
            })
            .collect();
        s.restore(&history);
        const MQ102A: u32 = 0x0002BF9C;
        const MQ102: u32 = 0x0004E50D;
        for (q, st) in [(MQ102A, 35), (MQ102A, 40), (MQ102A, 23), (MQ102A, 52), (MQ102A, 60), (MQ102, 60)] {
            s.set_stage(q, st, 1.0);
        }
        assert_eq!(s.stage_of(MQ102A), Some(60));
        assert_eq!(s.stage_of(MQ102), Some(60));
        s.location_change(0x00013163, 0, 2.0);
        for t in 3..8 {
            s.tick(t as f64);
        }
        assert!(s.is_done(MQ102A, 55) && s.is_done(MQ102, 50), "the location change's stages ran");
        assert_eq!(s.stage_of(MQ102A), Some(60), "MQ102A stays at 60, as every game read it");
        assert_eq!(s.stage_of(MQ102), Some(60), "MQ102 stays at 60");
    }

    /// (mq-run round 366) A two-state activator's start-up animation follows the ledger's `act2` fact, not its placed isOpen. Bleak
    /// Falls Barrow's retractable bridge 0006EF5C is placed isOpen 1 (drawn back; startOpenAnim 'startRaised'); the gym's fixture sets
    /// `act2 0006EF5C 0` (run out) and then the party's games load the cell: the bridge's OnLoad (default2StateActivator's
    /// SetDefaultState) on the server's VM sent every game PlayAnimationAndWait 'startRaised' behind the fact (batch-1205-1321
    /// 23c61a1d: drawn back in two games, run out in the third, two bots through the missing deck). On: the script reads the fact and
    /// the games are sent the shut state's animation, in the load after the fact and in one before it (an instance made earlier).
    /// Off (SK_ACT2_SCRIPT_VAR=0): 'startRaised', as before. Against a real catalog (SK_CATALOG).
    #[test]
    fn r366_a_two_state_activators_load_animation_follows_the_act2_fact() {
        let Some(dir) = std::env::var("SK_CATALOG").ok().or_else(|| std::env::var("SK_GAMEDATA_CACHE").ok()) else { return };
        const BRIDGE: u32 = 0x0006EF5C;
        let anims = |out: &Outcome| -> Vec<String> { out.events.iter().filter(|e| e.contains("PlayAnimation") && e.contains("0006EF5C")).cloned().collect() };
        for (on, fact_first) in [(true, true), (true, false), (false, true)] {
            let Ok(mut s) = Story::load(Path::new(&dir)) else { return };
            if s.model().two_state_start(BRIDGE).is_none() {
                return; // (a catalogue without the barrow)
            }
            assert_eq!(s.model().two_state_start(BRIDGE), Some(true), "placed drawn back");
            let cell = s.model().world.refs.get(&BRIDGE).expect("placed").cell;
            s.model_mut().act2_script_var = on;
            let mut heard = std::collections::BTreeSet::new();
            if !fact_first {
                // the placed state's own start-up, before any fact: the script's instance exists from here on
                let out = s.cell_loaded(cell, None, &mut heard, 1.0);
                assert!(anims(&out).iter().any(|e| e.contains("startRaised")), "placed open, no fact: its start-open animation: {:?}", anims(&out));
                s.cell_unloaded(cell, None, 2.0);
                s.model_mut().own_loaded.remove(&BRIDGE);
                heard.clear();
            }
            s.set_two_state(BRIDGE, false);
            let out = s.cell_loaded(cell, None, &mut heard, 3.0);
            let got = anims(&out);
            assert!(!got.is_empty(), "the bridge's OnLoad plays its state: {:?}", out.events);
            assert_eq!(got.iter().any(|e| e.contains("startRaised")), !on, "on {on}, fact first {fact_first}: {got:?}");
        }
    }

    #[test]
    fn keep_bridge_restores_the_placed_scripts_state_before_hadvars_pull() {
        let Some(dir) = std::env::var("SK_CATALOG").ok().or_else(|| std::env::var("SK_GAMEDATA_CACHE").ok()) else { return };
        const BRIDGE: u32 = 0x000945B8;
        const LEVER: u32 = 0x000945B9;
        let Ok(mut s) = Story::load(Path::new(&dir)) else { return };
        if !s.model().world.refs.contains_key(&BRIDGE) {
            return;
        }
        assert_eq!(s.model().two_state_start(BRIDGE), Some(true));
        s.add_activate_parents("XA 000945B8 000945B9\n");
        s.cell_loaded(0x0005DE24, None, &mut Default::default(), 1.0);
        let saved = s.runtime_record_full(&[], Some(0));
        assert!(saved.contains("vinst 000945B8 -1 duncgdefault2stateactivator"));
        s.restore_runtime_checked(&saved, Some(0), true, |_| Ok(())).unwrap();
        assert_eq!(s.model().two_state_open(BRIDGE), Some(true), "still raised after the reload at 460");
        crate::papyrus::host::activate_ref(&mut s.model, &mut s.vm, LEVER, 0x0002BFA2);
        assert_eq!(s.take_act2_flips().into_iter().filter(|f| f.0 == BRIDGE).collect::<Vec<_>>(), [(BRIDGE, false, LEVER)]);
        for i in 1..40 {
            s.tick(1.0 + i as f64 * 0.5);
        }
        let after = s.runtime_record_full(&[], Some(1));
        s.restore_runtime_checked(&after, Some(1), true, |_| Ok(())).unwrap();
        assert_eq!(s.model().two_state_open(BRIDGE), Some(false), "a later reload must keep the bridge lowered");
    }

    /// (mq-run round 376) The server's activation of a chain flips its two-state child once, on the fact and on the child's own script.
    /// Helgen Keep's chain 00090A06 (MQ101HadvarOpenGate's target) has gate 00090A05 as an activate child, placed shut. Round 366's
    /// `ledger_vars` handed the gate's script the flipped fact before its OnActivate, so its `SetOpen(!isOpen)` shut it again on the
    /// VM: the fact said open, the script's Conditional isOpen (what KeepIntroSceneA's phase 15 reads) said shut, and the scene held
    /// (leg00c: MQ101 320 refused, 368 by report). The script hears OnActivate with the isOpen it had; the fact flips after.
    #[test]
    fn r376_a_chains_gate_opens_once_on_the_fact_and_on_its_script() {
        let Some(dir) = std::env::var("SK_CATALOG").ok().or_else(|| std::env::var("SK_GAMEDATA_CACHE").ok()) else { return };
        const CHAIN: u32 = 0x00090A06;
        const GATE: u32 = 0x00090A05;
        const HADVAR: u32 = 0x0002BFA2;
        let Ok(mut s) = Story::load(Path::new(&dir)) else { return };
        if s.model().two_state_start(GATE).is_none() {
            return; // (a catalogue without Helgen Keep)
        }
        assert_eq!(s.model().two_state_start(GATE), Some(false), "placed shut");
        assert!(s.model().act2_script_var, "round 366's switch is on");
        s.add_activate_parents("XA 00090A05 00090A06\n"); // (the activate parents file's line, as the server loads it)
        crate::papyrus::host::activate_ref(&mut s.model, &mut s.vm, CHAIN, HADVAR);
        let flips = s.take_act2_flips();
        assert!(flips.contains(&(GATE, true, CHAIN)), "the gate's flip is queued for the act2 fact: {flips:?}");
        // the script's open animation runs out (a latent wait), then its isOpen is set
        for k in 1..=40 {
            s.tick(k as f64 * 0.5);
        }
        assert_eq!(s.script_var(GATE, "::isopen_var"), Some(1.0), "the fact: open");
        assert_eq!(s.vm.conditional_var(GATE, "::isopen_var"), Some(1.0), "the script's own isOpen, as the scene's condition reads it: open");
    }

    /// (r612, `script_activate_runs`, SK_SCRIPT_ACTIVATE_RUNS) A script's Activate on an activator with a script of its own and no
    /// activate children runs that script on the server: MQ105QuestScript.GreybeardSpeakingEffect (the Greybeards' "Dovahkiin" at High
    /// Hrothgar 00087764) activates the outro dust 000CB3A4 (base 000B77AB, FXdustDropOnActivateSCRIPT): its "waiting" OnActivate
    /// goes "done" and plays PlayAnim01 on the server, and no game is sent the Activate. Off: the Activate is the games' command and the
    /// dust's script never runs on the server (seen failing with the switch off). Against a real catalog (SK_CATALOG).
    #[test]
    fn r612_a_scripts_activate_runs_the_activators_own_script() {
        let Some(dir) = std::env::var("SK_CATALOG").ok() else { return };
        const MQ105: u32 = 0x000242BA;
        const DUST: u32 = 0x000CB3A4;
        for on in [true, false] {
            let Ok(mut s) = Story::load(Path::new(&dir)) else { return };
            if s.placed_ref(DUST).is_none() {
                return; // (a catalogue without High Hrothgar)
            }
            s.model_mut().script_activate_runs = on;
            let mut heard = std::collections::BTreeSet::new();
            s.cell_loaded(0x00087764, None, &mut heard, 1.0);
            s.vm.clock().set(2.0);
            let unbound = s.vm.stats.unbound;
            assert!(s.vm.call(&mut s.model, crate::papyrus::vm::Handle::form(MQ105), "mq105questscript", "GreybeardSpeakingEffect", vec![crate::papyrus::vm::Value::float(1.0)]));
            let mut out = s.collect(unbound, None);
            for k in 1..=30 {
                let o = s.tick(2.0 + k as f64 * 0.5);
                out.calls.extend(o.calls);
                out.events.extend(o.events);
            }
            let cmd = out.calls.iter().filter(|c| c.native.eq_ignore_ascii_case("ObjectReference.Activate") && c.target == DUST).count();
            let anim = out.calls.iter().filter(|c| c.native.eq_ignore_ascii_case("ObjectReference.PlayAnimation") && c.target == DUST).count();
            let state = s.script_states(DUST);
            if on {
                assert_eq!(cmd, 0, "the dust's Activate goes to no game: {:?}", out.events);
                assert!(anim >= 1, "its own OnActivate plays PlayAnim01 on the server: {:?}", out.events);
                assert_eq!(state, vec![("fxdustdroponactivatescript".to_string(), "done".to_string())]);
            } else {
                assert!(cmd >= 1, "off: the games' command");
                assert_eq!(anim, 0, "off: the dust's script does not run on the server");
            }
        }
    }

    /// mq-run round 324 (`SK_ACT2_VM_OWNS`; docs/re/INTERACTION.md section 14, batch-1204-2046): Bleak Falls Barrow's pillar puzzle on
    /// the server's VM, with the real scripts. The three pillars turned to their solve faces and lever 000AA8C3 pulled: the lever's
    /// `refActOnSuccess01.Activate(puzzleDoorActivator)` opens gate 0003B9F1 in the model (one flip queued, no game's command) and its
    /// GetOpenState reads 2 (opening), so `doorOpened` is true -- shown by what follows: pillar 000AA8CB turned off its solve face
    /// activates the gate again (the script does that only with puzzleSolved and doorOpened true) and it shuts; a second turn of
    /// another pillar shuts nothing (both flags cleared); the lever pulled with a face wrong activates the dart traps, not the gate.
    /// Off: the lever's Activate is a command for the games, no flip, and the pillar's turn is its one animation event, as before.
    /// Against a real catalog (SK_CATALOG).
    #[test]
    fn r324_the_pillar_puzzles_gate_is_the_vms_to_open_and_shut() {
        let Some(dir) = std::env::var("SK_CATALOG").ok().or_else(|| std::env::var("SK_GAMEDATA_CACHE").ok()) else { return };
        const CELL: u32 = 0x000371DE;
        const LEVER: u32 = 0x000AA8C3;
        const GATE: u32 = 0x0003B9F1;
        const DOOR_ACT: u32 = 0x0003E728;
        const PILLARS: [(u32, usize); 3] = [(0x000AA8CB, 2), (0x000AA8CC, 2), (0x000AA8CD, 1)]; // (pillar, turns from its placed face to its solve face)
        for on in [true, false] {
            let Ok(mut s) = Story::load(Path::new(&dir)) else { return };
            if s.model().two_state_start(GATE).is_none() {
                return; // (a catalogue without the barrow)
            }
            s.model_mut().act2_vm_owns = on;
            // (12-11) The "off" half pins the path BEFORE round 324. r612's rule (script_activate_runs, default on: a script's Activate on
            // an activator with a script of its own runs its OnActivate on the server, no game's command) took the gate's Activate from
            // the games whatever act2_vm_owns says, so this half read 0 commands where it expects 1: red with the real catalogue on build
            // 416's tree, unseen because no suite runs this test (found by r620; `SK_SCRIPT_ACTIVATE_RUNS=0` turned it green). The old
            // path is both rules off; r612's own test covers its rule.
            if !on {
                s.model_mut().script_activate_runs = false;
            }
            let mut heard = std::collections::BTreeSet::new();
            s.cell_loaded(CELL, None, &mut heard, 1.0);
            assert_eq!(s.model().two_state_open(GATE), Some(false), "placed shut");
            let mut t = 2.0;
            for (pillar, turns) in PILLARS {
                for _ in 0..turns {
                    let out = s.activated(pillar, t);
                    assert!(out.events.iter().any(|e| e.contains("PlayAnimationAndWait")), "the turn: {:?}", out.events);
                    t += 3.0;
                }
            }
            assert!(s.take_act2_flips().is_empty(), "turning to the solve faces moves no gate");
            let gate_cmd = |out: &Outcome| out.calls.iter().filter(|c| c.native.eq_ignore_ascii_case("ObjectReference.Activate") && c.target == GATE).count();
            let out = s.activated(LEVER, t);
            if !on {
                assert_eq!(gate_cmd(&out), 1, "off: the gate's Activate is a command for the games: {:?}", out.events);
                assert!(s.take_act2_flips().is_empty(), "off: no flip");
                assert_eq!(s.model().two_state_open(GATE), Some(false), "off: the server does not know the gate opened");
                let out = s.activated(PILLARS[0].0, t + 3.0);
                // (r953) the pillars' one activate child, 0004FCDF, is a bare XMarker (STAT 0000003B, no script): with the XA lines loaded the
                // engine's walk names it and nothing else follows
                let ran: Vec<_> = out.events.iter().filter(|e| **e != format!("activate 0004FCDF by its activate parent {:08X}", PILLARS[0].0)).collect();
                assert_eq!(ran.len(), 1, "off: the pillar's turn is its animation alone (doorOpened false): {:?}", out.events);
                assert!(ran[0].contains("PlayAnimationAndWait") && s.take_act2_flips().is_empty());
                println!("r324 story: the pillar gate checked against the real catalogue (switch off)");
                continue;
            }
            assert_eq!(gate_cmd(&out), 0, "the gate's Activate goes to no game: {:?}", out.events);
            assert_eq!(s.take_act2_flips(), vec![(GATE, true, DOOR_ACT)], "the lever opens the gate: {:?}", out.events);
            assert_eq!(s.model().open_state(GATE), 2, "opening");
            assert_eq!(s.script_var(GATE, "::isopen_var"), Some(1.0), "the conditions' isOpen");
            t += 3.0;
            s.vm.clock().set(t);
            assert_eq!(s.model().open_state(GATE), 1, "open, one animation later");
            // pillar 000AA8CB off its solve face: the script shuts the gate and clears puzzleSolved / doorOpened
            let out = s.activated(PILLARS[0].0, t);
            assert_eq!(s.take_act2_flips(), vec![(GATE, false, DOOR_ACT)], "the pillar's turn shuts the gate: {:?}", out.events);
            assert_eq!(gate_cmd(&out), 0);
            assert_eq!(s.model().open_state(GATE), 4, "closing");
            t += 3.0;
            // another pillar off its face: the flags are cleared, nothing more moves
            s.activated(PILLARS[1].0, t);
            assert!(s.take_act2_flips().is_empty(), "puzzleSolved and doorOpened were cleared: no second flip");
            assert_eq!(s.model().open_state(GATE), 3, "shut");
            // the lever with faces wrong: the darts, never the gate
            let out = s.activated(LEVER, t + 3.0);
            assert!(s.take_act2_flips().is_empty(), "faces wrong: {:?}", out.events);
            assert_eq!(out.calls.iter().filter(|c| c.native.eq_ignore_ascii_case("ObjectReference.Activate")).count(), 4, "the four dart traps: {:?}", out.events);
            println!("r324 story: the pillar gate checked against the real catalogue (switch on)");
        }
    }

    /// mq-run round 37 (batch-1125-0443 leg 0: 601 s at MQ101 270, KeepIntroScene phase 29 waiting `GetStageDone MQ101 280`): 280 is
    /// MQ101QuestScript.SetStageOnDeadCount(280), which MQ101EnemyScript.OnDeath runs on the trophy room prisoners (aliases 152 / 170,
    /// FactionPath 1, the Imperial path) and the barracks soldiers (173 / 174, path 2). They are created aliases (ALCO): the server's are
    /// runtime references no game has (each game's engine made its own), so the server must fight them itself (main.rs `story_foe`).
    /// Here: 270's Fragment_112 starts their fight on the player (StartCombat on the created actors), and their death on the server sets
    /// 280 by the quest's own rule. Against a real catalog (SK_CATALOG).
    #[test]
    fn mq101_trophy_room_prisoners_death_sets_280_on_the_server() {
        let Some(dir) = std::env::var("SK_CATALOG").ok().or_else(|| std::env::var("SK_GAMEDATA_CACHE").ok()) else { return };
        let Ok(mut s) = Story::load(Path::new(&dir)) else { return };
        const MQ101: u32 = 0x0003372B;
        s.set_stage(MQ101, 10, 1.0);
        s.set_stage(MQ101, 210, 2.0); // Hadvar's path: FactionPath 1
        let out = s.set_stage(MQ101, 270, 3.0);
        let foes: Vec<u32> = out
            .calls
            .iter()
            .filter(|c| c.native.eq_ignore_ascii_case("Actor.StartCombat") && matches!(c.args.first(), Some(CmdArg::Form(PLAYER_REF, _))))
            .map(|c| c.target)
            .collect();
        let held: Vec<(u32, i32, u32)> = foes.iter().filter_map(|&r| s.model().created_actor(r)).collect();
        assert!(held.iter().any(|h| h.0 == MQ101 && h.1 == 152) && held.iter().any(|h| h.0 == MQ101 && h.1 == 170), "270 sets the prisoners on the player: {foes:08X?} {held:?}");
        assert!(foes.iter().all(|&r| r >= 0xFD00_0000), "they are the server's runtime references (no game has them)");
        for &r in &foes {
            assert!(s.model_mut().runtime_place(r).is_some(), "the server knows where {r:08X} stands (its start marker)");
        }
        assert_eq!(foes.len(), 2, "only the path's two (Fragment_113's barracks soldiers are path 2's): {held:?}");
        assert!(!s.is_done(MQ101, 280));
        s.died(foes[0], true, 4.0);
        assert!(!s.is_done(MQ101, 280), "one of two (MQ101QuestScript's stage280Target is 2, the script's own initial value)");
        s.died(foes[1], true, 5.0);
        assert!(s.is_done(MQ101, 280), "both prisoners dead on the server set 280 (SetStageOnDeadCount, the quest's own rule)");
    }

    #[test]
    fn mq101_opening_on_real_data() {
        let Ok(dir) = std::env::var("SK_GAMEDATA_CACHE") else { return };
        let mut s = Story::load(Path::new(&dir)).unwrap();
        let out = s.set_stage(0x0003372B, 10, 1.0);
        assert!(out.commands > 10, "{:?}", out.events);
        assert!(out.events.iter().any(|e| e.starts_with("cmd Game.DisablePlayerControls")));
        assert!(out.calls.len() >= out.commands, "every engine command is a call (mirrored state adds more)");
        assert!(out.calls.iter().any(|c| c.native.eq_ignore_ascii_case("GlobalVariable.SetValue")), "state the engine needs too is mirrored");
        assert!(out.calls.iter().any(|c| c.native.eq_ignore_ascii_case("Game.DisablePlayerControls") && c.route == Route::Everyone));
        assert_eq!(s.set_stage(0x0003372B, 10, 2.0).events.len(), 0, "a stage runs once");
    }

    /// (mq-run round 179) A script's game-time update registration survives a server restart, exactly once. MQ102A 20's Fragment_7
    /// calls RegisterForSingleUpdateGameTime(24); MQ102QuestScript.OnUpdateGameTime sets 35. Before: the restored campaign (the ledger's
    /// stages, no fragment run) had no timer and 35 never came. Now the campaign's timers.txt (`timers_record`) re-arms it with the
    /// game time it had left; once fired it is gone from the record, and a restart after that re-arms nothing.
    #[test]
    fn a_game_time_update_survives_a_restart_and_fires_once() {
        use crate::papyrus::vm::GameClock;
        const MQ102A: u32 = 0x2BF9C;
        let Some(dir) = std::env::var("SK_GAMEDATA_CACHE").map(std::path::PathBuf::from).ok().or_else(|| std::env::var("HOME").ok().map(|h| Path::new(&h).join(".cache/sk-allq/catalog"))).filter(|d| d.join("bindings.txt").exists()) else { return };
        let clock = |days: f64, at: f64| GameClock { days, at, scale: 20.0 };
        let fresh = |hist: &[(u32, u16)], at: f64| {
            let mut st = Story::load(&dir).unwrap();
            st.set_game_clock(clock(2.0, at));
            st.restore(hist);
            st
        };
        // the session that ran 20: its fragment registered the update, due 24 game hours on (game days 2 + 1)
        let mut a = fresh(&[(MQ102A, 10)], 0.0);
        a.set_stage(MQ102A, 20, 1.0);
        a.tick(2.0);
        let kept = a.timers_record();
        let line = kept.iter().find(|l| l.starts_with("timer 0002BF9C -1 ") && l.contains(" OnUpdateGameTime game ")).cloned();
        let line = line.unwrap_or_else(|| panic!("no game-time registration kept: {kept:?}"));
        let due: f64 = line.split_whitespace().nth(6).unwrap().parse().unwrap();
        assert!((due - 3.0).abs() < 1e-3, "{line}");
        let hist = [(MQ102A, 10), (MQ102A, 20)];
        // the server stops 12 game hours in and starts again: without the record, 35 never comes (the old restore)
        let mut lost = fresh(&hist, 0.0);
        lost.set_game_clock(clock(2.5, 0.0));
        assert!(lost.timers_record().iter().all(|l| !l.starts_with("timer 0002BF9C ")));
        lost.set_game_clock(clock(4.0, 1.0));
        let mut got = lost.tick(2.0).stages;
        got.extend(lost.tick(3.0).stages);
        assert!(!got.contains(&(MQ102A, 35)), "{got:?}");
        // with it: re-armed, not due 11 game hours later, due at 24
        let mut b = fresh(&hist, 0.0);
        b.set_game_clock(clock(2.5, 0.0));
        assert_eq!(b.restore_timers(&kept), kept.len());
        b.set_game_clock(clock(2.95, 1.0));
        assert!(!b.tick(2.0).stages.contains(&(MQ102A, 35)), "not yet: 11 game hours left");
        b.set_game_clock(clock(3.01, 3.0));
        let mut got = b.tick(4.0).stages;
        got.extend(b.tick(5.0).stages);
        assert!(got.contains(&(MQ102A, 35)), "{got:?} now {:?}", b.stage_of(MQ102A));
        let after = b.timers_record();
        assert!(after.iter().all(|l| !(l.starts_with("timer 0002BF9C -1 ") && l.contains(" OnUpdateGameTime "))), "fired: gone {after:?}");
        // a restart after it fired: nothing to re-arm, and it never fires again
        let mut c = fresh(&[(MQ102A, 10), (MQ102A, 20), (MQ102A, 35)], 0.0);
        c.set_game_clock(clock(3.1, 0.0));
        c.restore_timers(&after);
        c.set_game_clock(clock(5.0, 1.0));
        let n0 = c.model().timers.iter().filter(|t| t.h.form == MQ102A && t.event == "OnUpdateGameTime").count();
        assert_eq!(n0, 0);
        let mut got = c.tick(2.0).stages;
        got.extend(c.tick(3.0).stages);
        assert!(got.is_empty() || !got.iter().any(|s| s.0 == MQ102A), "{got:?}");
    }

    /// (mq-run round 181) A campaign seeded from a save arms the update registration the save holds, against the clock the save had,
    /// exactly once. The save is the one a game makes between MQ102A 20 and 35: its Papyrus section's game-time list holds MQ102A
    /// (the quest itself, no alias), single, 1000 thousandths of a game day (24 h), 400 left (savefile.rs `SavedTimer`; synthetic here:
    /// no real save between 20 and 35 was to hand). Seeded at game day 2.0, it fires 35 at 2.4, not before, and once; a second seed
    /// before the arm replaces the first (never two); after it fired, timers_record (round 179's restart file) holds none.
    #[test]
    fn a_seeded_save_update_registration_fires_once_at_its_due_time() {
        use crate::papyrus::vm::GameClock;
        use crate::savefile::SavedTimer;
        const MQ102A: u32 = 0x2BF9C;
        let Some(dir) = std::env::var("SK_GAMEDATA_CACHE").map(std::path::PathBuf::from).ok().or_else(|| std::env::var("HOME").ok().map(|h| Path::new(&h).join(".cache/sk-allq/catalog"))).filter(|d| d.join("bindings.txt").exists()) else { return };
        let clock = |days: f64, at: f64| GameClock { days, at, scale: 20.0 };
        let mut st = Story::load(&dir).unwrap();
        st.restore(&[(MQ102A, 10), (MQ102A, 20)]);
        assert!(st.model().timers.iter().all(|t| t.h.form != MQ102A), "the restore registers nothing");
        let reg = SavedTimer { form: MQ102A, alias: -1, game: true, single: true, left: 400, interval: 1000 };
        st.seed_timers(vec![reg.clone()]);
        st.seed_timers(vec![reg]);
        assert!(st.seed_timers_pending());
        st.set_game_clock(clock(2.0, 0.0));
        let armed = st.arm_seed_timers();
        assert_eq!(armed.len(), 1, "{armed:?}");
        assert!(st.arm_seed_timers().is_empty(), "armed once");
        let n = st.model().timers.iter().filter(|t| t.h.form == MQ102A && t.event == "OnUpdateGameTime").count();
        assert_eq!(n, 1);
        st.set_game_clock(clock(2.39, 1.0));
        assert!(!st.tick(2.0).stages.contains(&(MQ102A, 35)), "not yet");
        st.set_game_clock(clock(2.41, 3.0));
        let mut got = st.tick(4.0).stages;
        got.extend(st.tick(5.0).stages);
        assert_eq!(got.iter().filter(|s| **s == (MQ102A, 35)).count(), 1, "{got:?}");
        assert!(st.timers_record().iter().all(|l| !l.starts_with("timer 0002BF9C -1 ")), "fired: gone");
        st.set_game_clock(clock(4.0, 6.0));
        assert!(!st.tick(7.0).stages.contains(&(MQ102A, 35)), "never again");
    }

    /// (r836) batch-1218-0407/96c3c152: every server door / lock / enable fact of that run was on a reference the plugin keeps in Tamriel's
    /// persistent cell 00000D74, which no game lists. On: the cell of its grid square, where the games file it; an actor, a stray of an
    /// ordinary cell, an interior and a square with no cell in the data keep theirs.
    #[test]
    fn r836_a_persistent_reference_outside_is_filed_under_its_grid_squares_cell() {
        use super::r836 as h;
        let st = h::helgen_story(false);
        assert_eq!(st.place_of(h::DOOR), (h::PERSISTENT, h::TAMRIEL), "off: the plugin's persistent cell, as before");
        assert_eq!(st.fact_cell_at(h::TAMRIEL, h::DOOR_POS), h::TAMRIEL, "off: the worldspace, as before");
        let st = h::helgen_story(true);
        assert_eq!(st.fact_cells().persistent, BTreeSet::from([h::PERSISTENT]), "the origin square's real cell is no persistent cell");
        assert_eq!(st.place_of(h::DOOR), (h::HELGEN, h::TAMRIEL), "the tower door: grid square (3, -21), 0000984A");
        assert_eq!(st.grid_cell_of(h::DOOR), Some(h::HELGEN));
        assert_eq!(st.place_of(h::FAR_GATE), (h::PERSISTENT, h::TAMRIEL), "a square the data has no cell for: unknown, not guessed");
        assert_eq!(st.place_of(h::STRAY), (h::HELGEN, h::TAMRIEL), "an ordinary cell's stray past its edge stays in its cell");
        assert_eq!(st.place_of(h::GUARD), (h::PERSISTENT, h::TAMRIEL), "an actor: where it stands now is not the data's");
        assert_eq!(st.place_of(h::KEEP_DOOR), (h::KEEP, h::KEEP), "an interior's reference: its cell");
        assert_eq!(st.place_of(0x1234), (0, 0), "not placed");
        assert_eq!(st.fact_cell_at(h::TAMRIEL, h::DOOR_POS), h::HELGEN, "the sim's actor standing there: that square's cell");
        assert_eq!(st.fact_cell_at(h::TAMRIEL, [18090.8, -76018.9, 0.0]), h::TAMRIEL, "no cell there: the worldspace kept");
        assert_eq!(st.fact_cell_at(h::KEEP, h::DOOR_POS), h::KEEP, "an interior space is its own cell");
    }
}

/// (r836) A small Helgen as world.txt has it (`R 0010757B 0004DFD9 00000D74 14937.8 -82688.3 8302.3`, `C 00000D74 00000000 0000003C 0 0 0 0`,
/// `C 000099A2 00018EEB 0000003C 0 0 0 0`, `C 0000984A 00018A4A 0000003C 0 3 -21 0`), for the fact-cell tests here and in desync.rs.
#[cfg(test)]
pub(crate) mod r836 {
    use super::*;
    use crate::papyrus::model::{CellData, Ref};
    pub const TAMRIEL: u32 = 0x3C;
    pub const PERSISTENT: u32 = 0xD74;
    pub const ORIGIN: u32 = 0x99A2;
    pub const HELGEN: u32 = 0x984A;
    pub const KEEP: u32 = 0x5DE24;
    pub const DOOR: u32 = 0x10757B;
    pub const DOOR_POS: [f32; 3] = [14937.8, -82688.3, 8302.3];
    pub const FAR_GATE: u32 = 0xA9D96;
    pub const STRAY: u32 = 0x1A0001;
    pub const GUARD: u32 = 0x1A0002;
    pub const KEEP_DOOR: u32 = 0x1A0003;

    pub fn helgen_story(on: bool) -> Story {
        let mut model = Model::default();
        let w = &mut model.world;
        let cell = |world: u32, grid: (i32, i32)| CellData { location: 0, world, interior: false, grid: Some(grid), persistent: false };
        let cells = std::rc::Rc::make_mut(&mut w.cells);
        cells.insert(PERSISTENT, cell(TAMRIEL, (0, 0)));
        cells.insert(ORIGIN, cell(TAMRIEL, (0, 0)));
        cells.insert(HELGEN, cell(TAMRIEL, (3, -21)));
        cells.insert(KEEP, CellData { interior: true, ..Default::default() });
        let refs = std::rc::Rc::make_mut(&mut w.refs);
        let mut put = |r: u32, base: u32, cell: u32, pos: [f32; 3]| {
            refs.insert(r, Ref { base, cell, pos, ..Default::default() });
        };
        put(DOOR, 0x4DFD9, PERSISTENT, DOOR_POS);
        put(FAR_GATE, 0xE41DA, PERSISTENT, [18090.8, -76018.9, 7999.6]);
        put(GUARD, 0x1A0100, PERSISTENT, [14900.0, -82600.0, 8300.0]);
        put(0x1A0004, 0x1F, ORIGIN, [100.0, 200.0, 0.0]);
        put(STRAY, 0x1F, HELGEN, [16400.0, -82600.0, 8300.0]); // (square (4, -21): just past its cell's east edge)
        put(KEEP_DOOR, 0x4DFD9, KEEP, [0.0; 3]);
        let types = std::rc::Rc::make_mut(&mut w.types);
        for (f, t) in [(0x4DFD9, "DOOR"), (0xE41DA, "DOOR"), (0x1A0100, "NPC_"), (0x1F, "STAT"), (DOOR, "REFR"), (GUARD, "ACHR")] {
            types.insert(f, t.to_string());
        }
        story_of(model, on)
    }

    /// A story on `model`'s world, the switch as given.
    pub fn story_of(model: Model, on: bool) -> Story {
        let vm = Vm::new(Box::new(|_: &str| None));
        Story { model, vm, forms: BTreeMap::new(), navmesh: None, dialogue: None, scenes: None, scene_clock: None, stages_run: 0, commands: 0, errors: 0, restored_at: BTreeMap::new(), restored_foes: Vec::new(), restored_pairs: Vec::new(), restored_restraints: Vec::new(), restored_ledger: Vec::new(), restored_scene_at: Vec::new(), seeded_running: BTreeSet::new(), seed_timers: Vec::new(), items_taken: BTreeSet::new(), inv_taken: BTreeMap::new(), crossings: BTreeMap::new(), duels: Default::default(), rend: BTreeMap::new(), kill_stages: None, ref_anim: None, enables_exact: false, record_bodies: Vec::new(), record_made: BTreeSet::new(), record_two: BTreeSet::new(), kept: None, alias_order_reads: Default::default(), seats: Default::default(), fact_grid_cell: on, fact_cells: Default::default(), scene_stage_phases: Default::default() }
    }

    /// (r836) On the catalogue's own world.txt (SK_CATALOG; skipped without it): the references of batch-1218-0407's 15 server door /
    /// lock / enable facts, every one in Tamriel's persistent cell 00000D74 in the plugin, each filed under its grid square's cell; the
    /// origin square's real cell 000099A2 is no persistent cell. Off: 00000D74, as the run had them.
    #[test]
    fn r836_the_runs_references_on_the_catalogues_world_land_in_their_grid_cells() {
        let Some(path) = std::env::var("SK_CATALOG").ok().map(|d| std::path::Path::new(&d).join("world.txt")).filter(|p| p.is_file()) else { return };
        let mut model = Model::default();
        model.load_world(path.to_str().unwrap()).unwrap();
        let st = story_of(model, true);
        let fc = st.fact_cells();
        assert!(fc.persistent.contains(&PERSISTENT) && !fc.persistent.contains(&ORIGIN), "{} persistent cells", fc.persistent.len());
        assert_eq!(st.place_of(DOOR), (HELGEN, TAMRIEL), "the tower door: 0000984A, the cell of `near #2 cell 0000984A`");
        for r in [0xA9D96, 0xAA79F, 0xACD7F, 0xACD81, 0xB6F6A, 0xEB625] {
            let (cell, space) = st.place_of(r);
            assert!(cell != PERSISTENT && space == TAMRIEL && st.grid_cell_of(r) == Some(cell), "{r:08X}: {cell:08X}");
        }
        let off = story_of(st.model, false);
        assert_eq!(off.place_of(DOOR), (PERSISTENT, TAMRIEL));
    }
}

/// (mq-run round 221) `SK_BOOK_READ` (default on; 0 off): a player's read of a book is an equip the server takes (playerin.rs, `is_equippable`),
/// and an equipped item's own base-object scripts hear `OnEquipped(player)` (host.rs `item_equipped`): the Elder Scroll (Dragon)
/// 0002D513 read inside the Time-Wound's trigger sets MQ206 20 on the server (before: `equip 0002D513 1 REFUSED: ... not a thing a
/// player equips`, and 20 came by the reader's game's report).
pub fn book_read_on() -> bool {
    std::env::var("SK_BOOK_READ").map_or(true, |v| v != "0")
}

/// (r624) `SK_BOOK_READ_EVENT` (default on; 0 off): a player's read of a book (the equip `book_read_on` takes) sends `OnRead` to the
/// book's references the party holds (`Story::read_refs`), on their scripts and their aliases' (host.rs `read`), as the engine does
/// when a book is opened: defaultSetStageAliasScript's TriggerType 10 (MQ201 190, the dossier), any book script's OnRead.
pub fn book_read_event_on() -> bool {
    std::env::var("SK_BOOK_READ_EVENT").map_or(true, |v| v != "0")
}

/// `SK_HELD_EQUIPPED` (r1085, 12-27; on, =0 off): a read book's references the party
/// holds send `OnEquipped(player)` to their aliases' scripts (host.rs `held_item_equipped`).
pub fn held_equipped_on() -> bool {
    std::env::var("SK_HELD_EQUIPPED").map_or(true, |v| v.trim() != "0")
}

pub use crate::papyrus::host::seat_activates_on; // (round 242, SK_SEAT_ACTIVATES)

/// (r1032, 12-25) `SK_SCENE_SEAT_SPAN` (default on; 0: off): `Story::seats_spanned`.
pub fn scene_seat_span_on() -> bool {
    std::env::var("SK_SCENE_SEAT_SPAN").map_or(true, |v| v.trim() != "0") // (r1032, 12-25)
}

/// (r1028) Who put an actor in a furniture (`Story::seat_word`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SeatBy {
    /// its package's seat the server holds (forcegreet.rs `seats`)
    Held,
    /// the first look from the data (seatdata.rs)
    FirstLook,
    /// a region or the inn's sim: its body walked there and sat down
    Region,
    /// a region that started it in there, as its cell's load does (simhost `SK_LOAD_POSE`)
    Loaded,
}

/// (mq-run round 365) The server's item moves (a quest's placed item taken out of a container, planted on an actor): on unless
/// `SK_ITEM_MOVES=0`.
pub fn item_moves_on() -> bool {
    std::env::var("SK_ITEM_MOVES").map_or(true, |v| v != "0")
}
