//! The story's alias-held actors are the server's (mq-run round 41; the world host list's next slice, docs/design/mq-run.md round 35).
//!
//! Before: an actor a running quest's alias holds (Hadvar, Ralof, the Helgen soldiers) was run by one game's engine (its owner, the
//! world host first) and streamed to the others (client Npcs.cpp `Sample(includeReplicas = IsHost())`), while the server's story ran
//! the same actor's scenes and alias packages on its own knowledge (scenes.rs `Away`, simhost `alias_walks`, Model `arrive` /
//! `partway`). Two simulations of one actor: round 36's chain pull (a replica on the keep's pull chain opened the gate in two games) and
//! every "by a game's report" stage a scene's package reached first in the host's engine.
//!
//! Now, in the quests and stages this covers (`Scope`, server `--story-actors Q:FROM[-TO],..`), the server holds each such actor as a
//! puppet on every screen, the host's included: `shieldkin.npc server` lists it (Npcs.cpp: a puppet whatever the gates, never released
//! to its own AI), the server streams its place (kNpcBatch on the world channel, 15 Hz, latest wins: a stream), and a game's report of
//! it is dropped (main.rs NPC_BATCH). Where it stands is the server's story knowledge, nothing new:
//! - on a scene's Travel or the alias's own Travel (the decompiled pace, mq-run round 35), the walk's point at its fraction of the time;
//! - else where the story has it (`ref_place`: its placement, a script's MoveTo, a walk's end).
//!
//! The puppet goes there along the navmesh (gamedata/navmesh.rs `route`, as the ride's horses do) and faces the way it walks; a goal in
//! another space or farther than `SNAP` is a jump (a load door, a MoveTo). The catch-up speed is presentation of the server's
//! knowledge, not an engine rule: the timing (when a walk is done, when a stage follows) is the story's, decided before any puppet moves.
//!
//! Not yet (said in the round's notes): Follow and Escort packages (an actor that follows a player stays where the story last had it), a
//! Patrol's route between its ends, the actors' idles and furniture (a UseIdle / SitTarget package shows the actor standing at its
//! marker), weapons drawn. A fight takes its actors (fights.rs) and the server's other drivers (the inn's sim, the streamed exteriors,
//! the ride) keep theirs.
use crate::gamedata::navmesh::Navmeshes;
use crate::papyrus::model::{characters_by_space_on, count_bodies_looked, room_sees_all_on, WALK_END_ROOM};
use crate::story::Story;
use std::collections::BTreeMap;

/// A quest's stretch the server holds its alias actors in: from `from` (inclusive) to `to` (exclusive; u16::MAX: to the quest's end).
/// `quest` ANY (`*:FROM` in the spec, mq-run round 258): every running quest.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Scope {
    pub quest: u32,
    pub from: u16,
    pub to: u16,
}

/// (mq-run round 258) A scope's quest that stands for every running quest (`*`).
pub const ANY: u32 = 0;

impl Scope {
    /// Whether this stretch covers quest `q` at `stage`.
    pub fn covers(&self, q: u32, stage: u16) -> bool {
        (self.quest == q || self.quest == ANY) && stage >= self.from && stage < self.to
    }
}

/// (mq-run round 258) The running quests the scopes cover now: the story's quests in their stretch (every running quest for a `*` scope).
pub fn scoped_quests(scope: &[Scope], st: &Story) -> Vec<u32> {
    let quests: Vec<u32> = if scope.iter().any(|s| s.quest == ANY) { st.running_quests() } else { scope.iter().map(|s| s.quest).collect() };
    let mut out: Vec<u32> = quests.into_iter().filter(|&q| st.stage_of(q).is_some_and(|g| scope.iter().any(|s| s.covers(q, g)))).collect();
    out.dedup();
    out
}

/// (mq-run round 258, `SK_STORY_ACTORS_WIDE=1`; default off) every running quest's filled alias near a player is the server's puppet
/// (`*:0` added to the default scope). Off by default: a puppet runs no Follow, Escort, Patrol, Sandbox, UseIdle or Sit procedure yet
/// (the module's "Not yet"), so a town's or a follower's alias actor would stand at its marker on every screen where the engine walks
/// it today; docs/design/npc-authority.md "Census and the scope" lists what each excluded package needs.
pub const WIDE_DEFAULT: bool = false;

pub fn wide() -> bool {
    std::env::var("SK_STORY_ACTORS_WIDE").map_or(WIDE_DEFAULT, |v| v == "1")
}

/// `Q:FROM[-TO]` items, comma separated (`Q` an editor id or a hex form id). Returns the scopes and the items it could not read.
pub fn parse_scope(spec: &str, edid: impl Fn(&str) -> Option<u32>) -> (Vec<Scope>, Vec<String>) {
    let (mut out, mut bad) = (Vec::new(), Vec::new());
    for item in spec.split(',').map(str::trim).filter(|s| !s.is_empty()) {
        let parsed = item.split_once(':').and_then(|(q, r)| {
            let quest = if q == "*" { Some(ANY) } else { edid(q).or_else(|| u32::from_str_radix(q, 16).ok()).filter(|&f| f != ANY) }?;
            let (from, to) = match r.split_once('-') {
                Some((a, b)) => (a.parse().ok()?, b.parse().ok()?),
                None => (r.parse().ok()?, u16::MAX),
            };
            Some(Scope { quest, from, to })
        });
        match parsed {
            Some(s) => out.push(s),
            None => bad.push(item.to_string()),
        }
    }
    (out, bad)
}

/// (mq-run round 256) Riften's gate guards (DialogueRiftenGateGuards 000E66FC's aliases: the north guard 000E66FB the main quest
/// talks to, the south and west guards) from the quest's start: the server's puppets on every screen, never one game's AI. Leg 08
/// (batch-1203-0025): 000E66FB was game-run (the census's "a running quest's alias ... the owner's engine runs its packages"), owned by
/// the host; the host's own stray blow on another Riften guard gave it a violent bounty with the Rift, and the host's engine turned the
/// guard on the host and walked him 2600 units from his post, while the other two games sat him at his post (the seat the server held):
/// one guard in two places, and every later Talk refused `far` against the host's copy. As a puppet he stands where the story has him
/// on every screen, and the thief's crime moves no NPC another player's story needs. `SK_GATE_GUARDS_PUPPET=0`: left to the games.
pub const GATE_GUARDS_SCOPE: &str = "000E66FC:0";

/// The server's default `--story-actors` (DEFAULT_SCOPE, and Riften's gate guards unless `SK_GATE_GUARDS_PUPPET=0`).
pub fn default_scope() -> String {
    let base = match std::env::var("SK_GATE_GUARDS_PUPPET").map_or(true, |v| v != "0") {
        true => format!("{DEFAULT_SCOPE},{GATE_GUARDS_SCOPE}"),
        false => DEFAULT_SCOPE.to_string(),
    };
    if wide() {
        format!("{base},*:0")
    } else {
        base
    }
}

/// The default stretch (round 41): MQ101 from 240 (Hadvar or Ralof leads the player to the keep; the keep's chain pull at 265, the
/// trophy room, the escape) to its end. Before 240 the execution, the dragon's attack and the tower are left to the games' engines for
/// now: their actors' deaths, archers and fights against the dragon are not the server's yet.
pub const DEFAULT_SCOPE: &str = "MQ101:240";

/// A goal farther than this (or in another space) is a jump, not a walk (game units; the client teleports beyond 5 m of error anyway).
pub const SNAP: f32 = 2048.0;
/// Within this of its goal the puppet stands.
const ARRIVE: f32 = 12.0;
/// The catch-up rate: the puppet closes this fraction of its distance to the goal a second (a walk's goal moving at the walk's pace is
/// followed `pace / CATCH_UP` units behind: 62 at a fast walk).
const CATCH_UP: f32 = 2.0;
/// Its top speed (NPC_Default_MT's run, scenes.rs RUN) and its least while it is not there yet.
const TOP: f32 = 370.0;
const LEAST: f32 = 40.0;
/// Only actors within this of a player in the same space are held (beyond it no game has them loaded: the uGridsToLoad 5 square is
/// 2.5 cells either way, 10240 units).
pub const NEAR: f32 = 10240.0;
/// At most this many held at once (bounded work per tick). (r850) 128, was 32: Helgen's yard at MQ101 130 needs more than 32, and who came
/// after them (Matlara, Ingrid, Vilod, two of the carts' soldiers, the headsman) had no server driver at all until some were let go.
pub const MAX: usize = 128;
/// (r850) `SK_STORY_ACTORS_MAX`: that bound (default MAX; 32: as before).
pub fn max_held() -> usize {
    static N: std::sync::OnceLock<usize> = std::sync::OnceLock::new();
    *N.get_or_init(|| std::env::var("SK_STORY_ACTORS_MAX").ok().and_then(|v| v.parse().ok()).unwrap_or(MAX))
}
/// A route is asked again when the goal moved this far from the route's end, or after ROUTE_SECS.
const ROUTE_MOVED: f32 = 96.0;
const ROUTE_SECS: f64 = 1.0;
/// A held actor the scopes stop wanting is let go only after this long (a player through a load door, a reconnect: no hand-back churn);
/// another driver taking it, its death or its quest's alias letting it go are at once.
pub const LET_GO_SECS: f64 = 3.0;

#[derive(Clone, Debug)]
pub struct Puppet {
    pub space: u32,
    pub pos: [f32; 3],
    pub yaw: f32,
    /// (a story restraint's hold, round 82) the furniture every game shows it in (0: none); a restrained puppet does not move
    pub furn: u32,
    /// held for the story's restraint (not a scope): it stays where it was taken
    pub restrained: bool,
    route: Vec<[f32; 3]>,
    route_goal: [f32; 3],
    route_at: f64,
    /// (scope quest, alias) that holds it
    pub holder: (u32, i32),
    /// since when the scopes have not wanted it (a party member away for a load door, a stage between scopes): let go after LET_GO_SECS
    unwanted: Option<f64>,
}

/// What `update` reads from the server beside the story.
pub struct World<'a> {
    /// the joined players' places (space, position)
    pub party: &'a [(u32, [f32; 3])],
    /// another server driver has it (the inn's sim, the streamed exteriors, a fight, the ride): not ours
    pub taken: &'a dyn Fn(u32) -> bool,
    /// where a game last had it (its owner's report: space, position), for a puppet's first place (no pop)
    pub reported: &'a dyn Fn(u32) -> Option<(u32, [f32; 3])>,
    /// the alias Travels the server walks now (simhost `alias_walks_now`)
    pub alias_walks: &'a [(u32, (u32, [f32; 3]), u32, f32)],
    pub nav: Option<&'a Navmeshes>,
    /// the furniture the state ledger has an actor in (its `furn` fact; 0: none)
    pub furn_of: &'a dyn Fn(u32) -> u32,
    /// (mq-run round 260) whether a puppet runs the actor's current package procedure (`puppet_runs`); asked only for an actor the
    /// wide scope alone covers, with `capable_rule` on. None: not known (no package data): taken, as before
    pub runs: &'a dyn Fn(u32) -> Option<Result<(), String>>,
}

/// (mq-run round 260) The procedures a story puppet runs by the engine's rule (docs/re/AI.md): Travel (7: the story's walks, `goal_of`),
/// Escort (17.7: the scene's / alias's escort walk, round 250, simhost `alias_walks`), Wait and the hold-in-place procedures (the actor
/// stands where its package puts it: what the puppet does), Sit / Sleep with the seat the server holds (7.3: in the furniture, the NPC
/// batch's furniture field, the path a region NPC's sit takes). Any other (Sandbox, Follow, Patrol, UseIdleMarker, Eat, ...) is not
/// run by a puppet: such an actor stays its game's under the wide scope, the census naming the procedure.
pub const PUPPET_PROCEDURES: &[&str] = &["Travel", "Escort", "Wait", "Sit", "Sleep", "HoldPosition"];

/// (mq-run round 260, `SK_PUPPET_SEATS`, default on; 0: off, a puppet stands at its marker) A puppet the server holds a seat for
/// (its package's Sit / Sleep: main.rs `held_seats`, the ledger's `furn` fact) is shown in it.
/// (mq-run round 357) Whether a held seat is the actor's now: only one in the space the story has the actor in (a seat the catalogue
/// does not place stands, as before). A MoveTo into another cell takes an actor out of its furniture in the engine.
pub fn seat_stands(seat_space: Option<u32>, story_space: u32) -> bool {
    seat_space.map_or(true, |s| s == story_space)
}

/// (r651) Whether a seat's place and the story's place for an actor agree (same space, within SEAT_AGREES); a seat the catalogue does
/// not place agrees (as `seat_stands`), an actor the story does not place does not.
pub fn seat_agrees(seat: Option<(u32, [f32; 3])>, actor: Option<(u32, [f32; 3])>) -> bool {
    match (seat, actor) {
        (None, _) => true,
        (Some((ss, sp)), Some((s, p))) => ss == s && d3(sp, p) <= SEAT_AGREES,
        _ => false,
    }
}

pub fn puppet_seats() -> bool {
    std::env::var("SK_PUPPET_SEATS").map_or(true, |v| v != "0")
}

/// (r651, `SK_SCENE_PACKAGE_SEAT`, default on; 0: off, the ledger's seat whatever the scene) While a scene the server plays has an
/// actor on a package (a package action whose phases hold the scene's phase now, done or not: the engine runs it until its last phase
/// ends), that package decides where the actor is, not the seat its ordinary package left in the ledger: the ledger's seat holds the
/// puppet only where it agrees with the story's place for the actor (a scene's SitTarget walked it there: `Model::arrive` put the
/// story's place on the seat). Gym batch-1211-2155/dfb22ef0-1 (leg 06, build 418, MQ105 265 -> 270 stalled 361 s): High Hrothgar's
/// interior region had seated Arngeir 000886B3 and Borri 000886B4 on 001094F7 by their GreybeardMeditation packages (`state: set (the
/// server's sim) furn ...`), a fact never retracted once the story took them (`interiors: ...: story hold`); each time a Travel of
/// MQ105OutroScene 000C4381 ended, the puppet went back to that seat (`story actors: 000886B3 sits in 001094F7`), 540 units from the
/// Greybeards' box 000C438B (radius 432), so MQ105GreybeardOutroScript never counted them in and MQ105PlayerOutroScript's 270 never came.
pub fn scene_package_seat() -> bool {
    std::env::var("SK_SCENE_PACKAGE_SEAT").map_or(true, |v| v != "0")
}

/// (r651, `SK_SCENE_WALK_END_BODY`, default on; 0: off, the puppet catches up at its own pace) A scene Travel the server ends by its
/// walk clock (`Model::arrive`: the story has the actor at the walk's end) has the puppet's body there in the same pass: the trigger
/// volumes test the body (storytrig.rs `npc_pose`), so a body still catching up would enter a box after the story thinks it arrived.
pub fn scene_walk_end_body() -> bool {
    std::env::var("SK_SCENE_WALK_END_BODY").map_or(true, |v| v != "0")
}

/// (r1158, 12-30, `SK_WALK_END_WALKS`, default on; 0: off, as before) What a game shows of a body `scene_walk_end_body` puts on its walk's end.
/// A puppet follows its walk's point half a second behind (`CATCH_UP`: 40 units at a walk, 135 at a jog, 185 at a run), so every scene walk's
/// end moved it that far in one step, in sight. Leg 04 whole (batch-1230-0444/e2fb8a41): Irileth and four soldiers at Mirmulnir's body, 117-455
/// units each, the three players within 164. Now the games are shown it walking the rest (`Shown`), at the pace it had; the server's own
/// body (the trigger boxes, the doors, the story) is at the end in that pass as before, so nothing the story waits for moves. Only where a
/// member's game may have the place loaded (`offer_reach`), on a navmesh way, at most `WALK_REST_SECS` long: else placed, the log says why.
pub fn walk_end_walks() -> bool {
    std::env::var("SK_WALK_END_WALKS").map_or(true, |v| v.trim() != "0") // (r1158, 12-30)
}
/// (r1166, 12-30, `SK_STANDS_AWAY`, default on; 0: off, as before) A scene's walk stands an actor up in one space while a player's game is in another.
/// That game was in his space when he sat, its engine keeps the 3D of a seated copy after the player left, and it has no batch of him that says
/// he stood. High Hrothgar, the horn's return (leg 06 on g12i, g12k and g12l, all nine games): Borri 000886B4 sat outdoors on 001094F2/F3 as the
/// party went in; the scene walked him to the door for 18 s and through it, and only then was each game's copy let out of its seat (1.0 s),
/// unloaded (1.2 s), waited for (2.0 s) and put inside: 4.2 s late. Now those games are told he stands when he stands (`stood_away`), so the
/// copy is out and unloaded before he comes in, and the server's `furn` fact of the seat goes where no game could show it (it stood 92 s).
pub fn stands_away() -> bool {
    std::env::var("SK_STANDS_AWAY").map_or(true, |v| v.trim() != "0") // (r1166, 12-30)
}
/// (r1166) How long a game in another space is sent him standing: past its settle of the copy (2 s), the seat's exit (1 s) and the unload (1.3 s).
pub const STANDS_AWAY_SECS: f64 = 6.0;

/// (r1158) The longest rest of a walk a game is shown walked after the walk's end: a longer one is placed (a body must not trail its story).
pub const WALK_REST_SECS: f32 = 2.0;
/// (r1158) A shown body still not on its server's one this long after its walk's end is put on it (it moved on, faster than it is followed).
const SHOWN_SECS: f64 = 4.0;
/// (r1158) The top speed of a shown body after one that moves on again.
pub const SHOWN_TOP: f32 = 500.0;

/// (r1158, 12-30, `SK_WALK_FROM_NEAR`, default on; 0: off, as before) A scene's walk outdoors that begins off the navmesh goes from the nearest
/// triangle with a way there. Origin: leg 04 on g12n (batch-1230-1131), guard FD000191: MQ104's scene 000A3F58 was stopped on his way to the
/// watchtower, the story had him on the line between that walk's ends, in the air at (6309, -13880, -4541), and his next walk had no route from
/// there: he stood the whole walk and was put 5,619 units on, beside the players. Never in an interior: the nearest triangle may be behind a wall.
pub fn walk_from_near() -> bool {
    std::env::var("SK_WALK_FROM_NEAR").map_or(true, |v| v.trim() != "0") // (r1158, 12-30)
}
/// (r1158) How far beside and how far above or below its place a walk off the navmesh may begin.
const NEAR_BESIDE: f32 = 256.0;
const NEAR_HIGH: f32 = 512.0;

/// (r1158) The way from `from`, a place outdoors on no navmesh triangle, to `to`: `from`, then the route from the nearest triangle's middle
/// (within `NEAR_BESIDE` and `NEAR_HIGH`) that has one. None: `from` is on the navmesh, or none of the six nearest has a way.
fn way_from_near(n: &Navmeshes, world: u32, from: [f32; 3], to: [f32; 3]) -> Option<Vec<[f32; 3]>> {
    if n.locate(world, 0, from, 200.0).is_some() {
        return None;
    }
    let mut near: Vec<[f32; 3]> = n.triangles_near(world, 0, from, NEAR_BESIDE).into_iter().map(|t| t.2).filter(|c| (c[2] - from[2]).abs() <= NEAR_HIGH).collect();
    near.sort_by(|a, b| d3(*a, from).total_cmp(&d3(*b, from)));
    let mut way = near.into_iter().take(6).find_map(|q| n.route(world, 0, q, to, 64.0, 4000).filter(|r| r.len() > 1))?;
    way.insert(0, from);
    Some(way)
}

/// (r1158) The way a scene's walk goes in one space (`world` 0: interior `cell`), without its own two ends where they stand off the navmesh: the
/// one search for the walk's time (`Model::travel_way`), its body (`walk_goal`) and where it is cut.
pub fn scene_way(n: &Navmeshes, world: u32, cell: u32, from: [f32; 3], to: [f32; 3]) -> Option<Vec<[f32; 3]>> {
    n.route(world, cell, from, to, 64.0, 4000).filter(|r| r.len() > 1)
        .or_else(|| walk_near_ends().then(|| way_near_ends(n, world, cell, from, to)).flatten())
        .or_else(|| (cell == 0 && walk_from_near()).then(|| way_from_near(n, world, from, to)).flatten())
}

/// (r1158, 12-30, `SK_WALK_NEAR_ENDS`, default on; 0: off, as before) A scene's walk whose start or end stands off the navmesh goes from and to the
/// nearest place on it, at most 128 units off, indoors too: the engine's own resolving of a place (docs/re/AI.md 7.2, `FUN_141102C20`: a triangle
/// under it, else the nearest by its closest point under 128). Origin: Dragonsreach (batch-1230-1227, -1313, -1500), Balgruuf 0001A677 from beside his
/// throne and Proventus 0001A67D from his place: no route, they stood for the whole walk and were put 434 to 1,527 units on.
pub fn walk_near_ends() -> bool {
    std::env::var("SK_WALK_NEAR_ENDS").map_or(true, |v| v.trim() != "0") // (r1158, 12-30)
}

/// (r1190, 12-31, `SK_WALK_WAIT_KEEPS_ROUTE`, default on; 0: off, as before) A body its walk's clock waits for walks one route until it has caught
/// up (`CAUGHT_UP`), instead of asking for a new one each `ROUTE_SECS`; what its walk's point moves on meanwhile is added to the route's end. Origin:
/// leg 06 (High Hrothgar, 000C4381): Arngeir 000886B3, 707 units behind from his bed. The search counts a triangle by its middle, so in the long
/// corridor triangles near (-2300, 0) a step turned the best way round and the next search turned it back; the clock stood, so the point did
/// too, and he ran to and fro for 60 s until the WALK ALARM.
pub fn walk_wait_keeps_route() -> bool {
    std::env::var("SK_WALK_WAIT_KEEPS_ROUTE").map_or(true, |v| v.trim() != "0") // (r1190, 12-31)
}
/// (r1190) How near its walk's point a body has caught up: its routes are asked for as any other's again.
const CAUGHT_UP: f32 = ROUTE_MOVED;

/// (r1158) The engine's reach for a place on no triangle (docs/re/AI.md 7.2: 16384 squared).
const RESOLVE_REACH: f32 = 128.0;

/// (r1158) A walk's two ends as `way_near_ends` has them: each itself on the navmesh, or its nearest place on it.
fn near_ends_of(n: &Navmeshes, world: u32, cell: u32, from: [f32; 3], to: [f32; 3]) -> Option<([f32; 3], [f32; 3])> {
    let on = |p: [f32; 3]| if n.locate(world, cell, p, 200.0).is_some() { Some(p) } else { n.nearest_place(world, cell, p, RESOLVE_REACH) };
    Some((on(from)?, on(to)?))
}

/// (r1158) `from`, then the way between the nearest places of the navmesh, for a walk with an end on no triangle. None: both ends are on it, or one has none near.
fn way_near_ends(n: &Navmeshes, world: u32, cell: u32, from: [f32; 3], to: [f32; 3]) -> Option<Vec<[f32; 3]>> {
    let (a, b) = near_ends_of(n, world, cell, from, to)?;
    if (a, b) == (from, to) {
        return None;
    }
    let mut way = n.route(world, cell, a, b, 64.0, 4000).filter(|r| r.len() > 1)?;
    if a != from {
        way.insert(0, from);
    }
    Some(way)
}

/// (r1158) Whether a member's game may have `pos` loaded (the regions' offer's reach).
fn in_reach(w: &World, interior: bool, space: u32, pos: [f32; 3]) -> bool {
    crate::interiors::offer_reach(w.party, space, pos, interior) != crate::interiors::AliasReach::Away
}

/// (r1158) What a walk's end far from the body comes of, from its way (no navmesh route; where it was going) and where the story has it.
fn end_why(way: Option<(bool, Option<[f32; 3]>)>, end: [f32; 3]) -> Option<&'static str> {
    match way {
        Some((true, _)) => Some("no navmesh route: its body stood where the walk began"),
        Some((_, Some(to))) if d3(to, end) > 64.0 => Some("cut short: the story has it on the straight line between the walk's ends"),
        _ => None,
    }
}

/// (r1158) The rest of a walk that ended with the body at `at` and the story's place `end`: its way, its length and its pace; Err: placed, why.
fn walk_rest(w: &World, interior: bool, space: u32, at: [f32; 3], end: [f32; 3], way: Option<(bool, Option<[f32; 3]>)>, near_ends: bool) -> Result<(Vec<[f32; 3]>, f32, f32), String> {
    if !in_reach(w, interior, space, at) && !in_reach(w, interior, space, end) {
        return Err("no player where a game could show it".into());
    }
    let named = |why: String| end_why(way, end).map_or(why.clone(), |c| format!("{c}; {why}"));
    let (world, cell) = if interior { (0, space) } else { (space, 0) };
    let mut route: Vec<[f32; 3]> = w.nav.and_then(|n| n.route(world, cell, at, end, 64.0, 4000).filter(|r| r.len() > 1).or_else(|| near_ends.then(|| way_near_ends(n, world, cell, at, end)).flatten())).ok_or_else(|| named("no navmesh way for the rest".into()))?.into_iter().skip(1).collect();
    if route.last().is_some_and(|l| d3(*l, end) > 1.0) {
        route.push(end); // (the route's end is on the navmesh, the walk's may stand off it)
    }
    let len = route.iter().fold((0.0, at), |(l, a), &b| (l + d3(a, b), b)).0;
    // (the body follows its walk's point `pace / CATCH_UP` behind, so this is the pace it had)
    let pace = (d3(at, end) * CATCH_UP).clamp(crate::papyrus::scenes::WALK, TOP);
    if len / pace > WALK_REST_SECS {
        return Err(named(format!("{:.1} s of walking left", len / pace)));
    }
    Ok((route, len, pace))
}

/// (r1158) A held actor as the games are shown it while it walks the rest of a walk that is over for the story.
#[derive(Clone, Debug)]
struct Shown {
    space: u32,
    pos: [f32; 3],
    yaw: f32,
    pace: f32,
    since: f64,
    /// where the server's body was at the last step (it may move on)
    after: [f32; 3],
    route: Vec<[f32; 3]>,
    route_goal: [f32; 3],
}

/// `left` units along `route` from `pos`: the points passed are taken off it.
fn walk_along(pos: &mut [f32; 3], yaw: &mut f32, route: &mut Vec<[f32; 3]>, mut left: f32) {
    while left > 0.0 && !route.is_empty() {
        let to = route[0];
        let (dx, dy, dz) = (to[0] - pos[0], to[1] - pos[1], to[2] - pos[2]);
        let d = (dx * dx + dy * dy + dz * dz).sqrt();
        if d > 1e-3 && (dx * dx + dy * dy) > 1.0 {
            *yaw = dx.atan2(dy);
        }
        if d <= left {
            *pos = to;
            route.remove(0);
            left -= d;
        } else {
            let k = left / d;
            *pos = [pos[0] + dx * k, pos[1] + dy * k, pos[2] + dz * k];
            left = 0.0;
        }
    }
}

/// (r651, `SK_ONE_SEAT_ONE_ACTOR`, default on; 0: off, two puppets may sit in one seat) One seat holds one puppet: the one already in
/// it keeps it, else the first in form order takes it; any other the ledger puts there stands. Gym batch-1211-2155/dfb22ef0-1: the
/// ledger had both Arngeir (set when the region still drove him) and Borri (set later, the region no longer counting Arngeir) in
/// 001094F7, and both puppets sat in it on every screen.
pub fn one_seat_one_actor() -> bool {
    std::env::var("SK_ONE_SEAT_ONE_ACTOR").map_or(true, |v| v != "0")
}

/// (r982, 12-23) SK_SCENE_WALKED_SEAT_FACT=0: the server's `furn` fact of a seat a scene walked its actor off stands, as before: Arvel "in his web"
/// 00046E90 on the ledger while every game was told he stands (ambush-wake-server, build 459, both modes: a divergence that never cleared).
pub fn walked_seat_fact() -> bool {
    std::env::var("SK_SCENE_WALKED_SEAT_FACT").map_or(true, |v| v != "0")
}

/// (r821, `SK_SCENE_WALKED_SEAT`, default on since r862; 0: off) `scene_package_seat`'s rule after the scene too, for an actor a scene the server
/// played walked (a Travel away from the sim moved the story's place for it: `scene_walked`): the ledger's seat holds its puppet only
/// where it agrees with the story's place for the actor. A MoveTo out of its furniture takes an actor out of it in the engine, and a
/// region's `furn` fact written before the story took the actor is never retracted. Sim run sim-1217-151128-p2/3fdaa3c3-1 (leg 03,
/// section 90 -> 180, build 448): the barrow's region sat Arvel 00039655 in his web 00046E90 (`state: set (the server's sim) furn
/// 00039655 290448`, +220 s); MS13ArvelRunsScene 0003A1E4 stood him up and walked him to 0003CC04 (6463, -7179), where 000561B7's
/// End fragment left him frenzied (Aggression 3); the scene stopped (+489.6 s) and the next pass sat his puppet back in the web, 4,600
/// units behind the party (`story actors: 00039655 sits in 00046E90 (the seat the server holds)`), on every screen. The fights take a
/// turned foe where the server has him (main.rs `turned_place`: the puppet), so no player came in reach, he was never fought, never
/// died, and the claw on him (MS13 40, the claw door, MQ103 180) never reached the party: no new stage for 181 s.
/// r862: on by default. The proof inputs gained furn_mnam.txt (the PC's gym builds always had it), so the barrow's region now sits
/// Arvel in his web on the Mac's proofs too, and ms13_arvel_claw's r718 pair went red the same way: the run scene walked him to
/// 0003CC04, the next pass sat his puppet back in the web.
pub fn scene_walked_seat() -> bool {
    std::env::var("SK_SCENE_WALKED_SEAT").map_or(true, |v| v != "0") // (r821, 12-17; on by default r862)
}

/// (r840, 12-18, `SK_SEAT_HOLDS_BODY`, on since batch 453: batch-1218-1703/73b65de9; =0 off) An NPC whose seat the server holds is the server's puppet, in that seat, wherever
/// a game could show it. The server's forced-greet pass holds the seat of every running quest's alias actor whose package sits it down
/// (main.rs `held_seats`), and that seat alone made the actor a "story hold" for the regions (interiors.rs `Driver::Hold`: no region takes
/// it, and no refusal is said), while the story actors took only the scopes' and the scenes' actors: so nobody on the server had its body.
/// Leg 08 (sim-1218-075337-m1_0e067a6d-1): Keerava 00019DC8, seated on 00046BAD by RDSScene05KeeravaStart 0005CE2B from the server's
/// start, was never streamed; a real game ran its own copy of her and the headless sim had none, so MQ202 20 (her line) never came.
/// 13 such seats are held at leg 08's start. Each NPC has one driver: never one a region, a fight, the inn's sim or a horse has
/// (`World::taken`), nor a dead one; a disabled one, or one the story has in another space than its seat, has no held seat (forcegreet.rs
/// `seat_hold`).
pub fn seat_holds_body() -> bool {
    std::env::var("SK_SEAT_HOLDS_BODY").map_or(true, |v| v.trim() != "0") // (r840, 12-18)
}

/// (coordinator, 12-25, `SK_SEAT_HOLD_STEADY`, default on; =0 off, as before) A puppet the server holds a seat for stays wanted while EITHER
/// its own place (the seat) or the story's place for it is where a game shows it. Before, it was TAKEN by the story's place and KEPT by the
/// puppet's own: with the party within NEAR of where the story has the actor and beyond NEAR of its seat, it was taken, seated, let go after
/// LET_GO_SECS, and taken again, for ever. Leg 00's cave segment on r1025's build (the PC's t466a and t466b, leg00d): MQ101's Headsman
/// (alias 47), made at his marker (15933, -79018, 8195) by the restore, his seat the block 000AA7CC 2,489 units on: `let go ... at
/// (15671, -81493, 8203)` then `is the server's ... a puppet on every screen at (15933, -79018, 8195)` every 3.4 s, and the census
/// counted the 0.2 s he was nobody's (`census (c): FD000002 is game-run`). A game with him in sight would have seen him jump between
/// the two places each time. tests/r840_seated_npc.rs has both cases.
pub fn seat_hold_steady() -> bool {
    std::env::var("SK_SEAT_HOLD_STEADY").map_or(true, |v| v.trim() != "0") // (coordinator, 12-25)
}

/// (r1070, 12-26, `SK_HOLD_LOADED_CELLS`, default on; =0 off, as before) A story hold (the seat the server holds for an NPC, a scene the
/// server plays holding it) reaches as far as the regions' offer does: any cell a member's game may have loaded (interiors.rs
/// `offer_reach`, docs/re/AI.md 25.5), not only NEAR's circle, which is smaller than the loaded square. Between the two the actor was
/// nobody's: the regions are offered it and never take it (a hold: `Driver::Hold`), and the story let it go. Build 469's
/// travel-far-ivarstead: Risaad 00074340 on his seat 00103717 outside Whiterun (15447, -9235; cell (3, -3)), the party at Pelagia Farm
/// (cell (5, -4), its games' grids reaching his cell) and on past 10,240 of him: `story actors: 00074340 let go (0003ACDB alias 15: ...
/// far from the party ...)`, then `no-game-run: KEPT 00074340 Risaad ... no server driver` to the scene's end: its only unmet check.
pub fn hold_loaded_cells() -> bool {
    std::env::var("SK_HOLD_LOADED_CELLS").map_or(true, |v| v.trim() != "0") // (r1070, 12-26)
}

/// (r651) How far the story's place for an actor may be from a seat's place and the seat still be where the scene has the actor.
pub const SEAT_AGREES: f32 = 64.0;

/// (build 420, `SK_RESTRAINED_PLACED`, default on; 0: off, a restrained puppet stays where its hold began, as before) A restraint stops
/// an actor's AI, not the story: a restrained puppet is still placed where a script's MoveTo puts it (a jump, never a walk) and is in
/// the furniture the state ledger has it in, whenever that was set. Gym batch-1211-2105/dfb22ef0-1 (leg 14 on build 418, stalled at
/// its start for 548 s): the restore took the trapped Odahviing 00045921 at his placement (21400, -7374, 1559) with no furniture yet;
/// the seat the server then held for him (000A85C3, the yoke: its own `furn` fact) and the leg's own `moveto 00045921 000A85C3` never
/// reached his puppet. So the server streamed him 14,520 units from the trap with no furniture while its ledger said the yoke (each
/// game: `furniture 000A85C3 -> 00000000 (the stream's field)`, then the ledger's put back: `DIVERGED ... furniture: server=000A85C3
/// Clara(#1)=none`), and the host's Talk beside his head, 339 from the yoke, was refused `far` against that place (`dlg: refused
/// 813402001 far -> #1`): MQ301 220 never came.
pub fn restrained_placed() -> bool {
    std::env::var("SK_RESTRAINED_PLACED").map_or(true, |v| v != "0")
}

// The alias-walk hold (r655's SK_ALIAS_WALK_HOLDS, f932966b; r659, 642db8d2; the only behaviour since r768, 12-16: the switch, its
// per-instance field and its off path are gone). An actor on an alias walk the server runs (simhost `alias_walks`, `World::alias_walks`)
// is the server's puppet for that walk: taken last in `wanted`, in the room the other holds leave, where its walk begins or ends within
// NEAR of a player (a game's loaded grid) or already held for it; its body on the walk's route at the walk's fraction (`walk_goal`:
// through load doors on the door route, else on the navmesh, else the straight line the walk was timed on); let go at its end by the
// rules every other hold has; a game's claim of it meanwhile refused (main.rs's NPC batch, said once per game). A MoveTo mid-walk starts
// the walk again from there and a walk is timed on the navmesh's legs (simhost `alias_walks`, `nav_walk_length`). Build 420
// (batch-1212-0117/061b11ea-1, region-ext-mq104-irileth-walk): nothing held Irileth 0001A67F on MQ104's alias Travel 0005C9EB to the
// fort, game #2's first claim was granted mid-walk (`npc own: 0001A67F #0 -> #2 (first claim)`) and her body stood 6,400 units short of
// the fort when the server's clock set 48; builds 435-440 (r767): the walk ran from Dragonsreach as a timer, the exterior region stood her
// at the gate and the server's place jumped 14,427 units at its end. Its isolated gym run passed on build 423 (batch-1212-1345/56c8fc16-3,
// worst 61.5 units); r659 traced r655's three reds, r768 the last (leg 12's menu: the story's trigger volumes tested bodies in cells no
// game had loaded, SK_TRIG_LOADED_ONLY).

/// `SK_SERVER_FOE_SKIPS_FLOWN` (default on; 0: off): `StoryActors::foe_bodies`.
pub fn foe_skips_flown() -> bool {
    std::env::var("SK_SERVER_FOE_SKIPS_FLOWN").map_or(true, |v| v != "0")
}

/// (mq-run round 260, `SK_STORY_ACTORS_CAPABLE`, default on; 0: off, the wide scope takes every alias actor as before) An actor only
/// the wide scope (`*:FROM`) covers is the server's puppet only when its package's procedure is one a puppet runs.
pub fn capable_rule() -> bool {
    std::env::var("SK_STORY_ACTORS_CAPABLE").map_or(true, |v| v != "0")
}

/// (mq-run round 260) Whether a puppet runs `procedure`: Ok, or the missing capability named.
/// `seat_held`: the server holds a seat for it (Sit / Sleep need one: the furniture it is shown in).
/// (r489, SK_FIGHT_OWNS_STORY_REF; default on, 0: off) One owner per body: the story references whose body is the server's fight now
/// (`spawns`: a server NetId -> the story's runtime reference, main.rs `story_spawns`; `drives`: Fights::drives on the NetId) are the
/// fight's while it holds them, never also a scene's puppet (leg 00k, build 396: KeepIntroSceneA took FD000006/7 as puppets after their
/// fight began). The story has them back when the fight lets them go.
pub fn fought_refs(spawns: &BTreeMap<u32, u32>, drives: &dyn Fn(u32) -> bool) -> std::collections::BTreeSet<u32> {
    if std::env::var("SK_FIGHT_OWNS_STORY_REF").is_ok_and(|v| v == "0") {
        return Default::default();
    }
    spawns.iter().filter(|(n, _)| drives(**n)).map(|(_, &r)| r).collect()
}

/// (r868, 12-20) `SK_FOUGHT_REF_DRIVEN` (default on; 0: off): a quest's created actor whose body is the server's fight now (`fought_refs`:
/// main.rs `story_foe` made it under a server NetId, and every game put its own copy away) has a server driver, the fight, for every
/// reader of "who drives it": the kept list (main.rs `driver_forms`, norun.rs) and the interiors' offer (a region never takes it as a
/// second body). Off, only the fight's NetId counted: MQ101 368's keep prisoners FD00000E/F/10 (aliases 68/69/96, the fragment's
/// PlaceAtMe; build 456, section-00-mq101-368-380) were let go by the story actors to their fight and then KEPT standing, "no server
/// driver", and the interior region took FD000010 as a second body beside its fight.
pub fn fought_ref_driven_on() -> bool {
    std::env::var("SK_FOUGHT_REF_DRIVEN").map_or(true, |v| v.trim() != "0") // (r868, 12-20)
}

/// (r868, `fought_ref_driven_on`) The story references the server's fights drive now, as drivers (empty with the switch off).
pub fn fight_driven_refs(spawns: &BTreeMap<u32, u32>, drives: &dyn Fn(u32) -> bool) -> std::collections::BTreeSet<u32> {
    if !fought_ref_driven_on() {
        return Default::default();
    }
    fought_refs(spawns, drives)
}

/// (r647, `SK_PUPPET_GREET_SEATS`, default on; 0: off, a ForceGreet stays its games' engines' whatever its seat, as before) A story
/// actor on a ForceGreet package whose seat the server holds (forcegreet.rs `Pass::seats`: the ForceGreetFromSitting tree's Sit) is the
/// server's puppet, seated there on every screen. Leg 11 (build 418, batch-1211-2155): Paarthurnax on MQ206PaarthurnaxForceGreet
/// 000C64FB was game-run; the host's engine, his first claimer, had him in combat with its player from the load on (the same engine
/// fight in builds 410 and 412, where another game owned him or a bot reached his perch first), so he flew off the perch 0009C21F, every
/// game's furniture diverged from the server's seat, the bots chased him in the air, and no player came within the branch's 1800 of the
/// perch: the forced greet (MQ206 10 -> 15) never fired in 405 s.
pub fn puppet_greet_seats_on() -> bool {
    match PUPPET_GREET_SEATS.load(std::sync::atomic::Ordering::Relaxed) {
        1 => false,
        2 => true,
        _ => std::env::var("SK_PUPPET_GREET_SEATS").map_or(true, |v| v != "0"),
    }
}
static PUPPET_GREET_SEATS: std::sync::atomic::AtomicU8 = std::sync::atomic::AtomicU8::new(0);
/// (tests) force `puppet_greet_seats_on` (None: the environment's).
pub fn set_puppet_greet_seats(v: Option<bool>) {
    PUPPET_GREET_SEATS.store(match v { None => 0, Some(false) => 1, Some(true) => 2 }, std::sync::atomic::Ordering::Relaxed);
}

pub fn puppet_runs(procedure: &Result<String, String>, seat_held: bool) -> Result<(), String> {
    match procedure {
        Ok(p) if matches!(p.as_str(), "Sit" | "Sleep") && !seat_held => Err(format!("its package's procedure {p} with no seat the server holds")),
        // (r647) a ForceGreet whose tree seats it (ForceGreetFromSitting 0009C220: Sit until a ForceGreet branch fires) with the seat held:
        // the server decides the greet (forcegreet.rs `pass`), and until then the puppet sits in that seat on every screen
        Ok(p) if p == "ForceGreet" && seat_held && puppet_greet_seats_on() => Ok(()),
        // (r876, SK_PUPPET_FIND) a Find whose found furniture the server holds as its seat (forcegreet.rs `find_seat`: the engine's Find, then
        // the tree's Sit / Sleep in it): the puppet is in that seat on every screen. Without a held seat it is not a puppet's (named below).
        Ok(p) if p == "Find" && seat_held && crate::forcegreet::puppet_find_on() => Ok(()),
        Ok(p) if PUPPET_PROCEDURES.contains(&p.as_str()) => Ok(()),
        Ok(p) => Err(format!("its package's procedure {p} (not a story puppet's)")),
        Err(why) => Err(format!("its package cannot be decided: {why}")),
    }
}


/// (r611, `SK_PROC_PATROL_INDEX`, default on; 0: off) `Procedures`' region is the world index (no positions: `WorldData::parse` keeps none,
/// no cell export), so its old Patrol test ("can this region place the route": every node's position) failed for every Patrol, and
/// every alias actor on one was game-run ("route cannot be placed in this region": Nelkir 0001A67B's DA08NelkirSneakAroundDragonsreach
/// 0002358A, the Greybeards' High Hrothgar Patrols, whose nodes are all in their cells' exports). With it on, the index judges the route
/// by the export's records (`Region::patrol_route_in_export`) and the region that takes the actor places it.
pub fn proc_patrol_index_on() -> bool {
    match PROC_PATROL_INDEX.load(std::sync::atomic::Ordering::Relaxed) {
        1 => false,
        2 => true,
        _ => std::env::var("SK_PROC_PATROL_INDEX").map_or(true, |v| v != "0"),
    }
}
static PROC_PATROL_INDEX: std::sync::atomic::AtomicU8 = std::sync::atomic::AtomicU8::new(0);
/// (tests) force `proc_patrol_index_on` (None: the environment's).
pub fn set_proc_patrol_index(v: Option<bool>) {
    PROC_PATROL_INDEX.store(match v { None => 0, Some(false) => 1, Some(true) => 2 }, std::sync::atomic::Ordering::Relaxed);
}

/// (mq-run round 264, `SK_PROC_INDEX`, default on; 0: off, round 260's rebuild per new set of alias actors) `Procedures`' world data is
/// world.txt parsed once for every form (all T and R lines: types, base objects, placed cells), built off the tick thread on the live
/// server (`installed`), so no new alias actor ever costs a world.txt pass, and every form an alias package's condition names has its
/// record type (round 260 kept only the forms of the actors' own lists' conditions: the alias packages' were "a form's record type").
pub fn proc_index_on() -> bool {
    std::env::var("SK_PROC_INDEX").map_or(true, |v| v != "0")
}

/// (mq-run round 264, `SK_PROC_STORY_FACTS`, default on; 0: off) `Procedures` decides package conditions on the story's own facts, as
/// round 237 did for scene packages: the script variables they read (GetVMQuestVariable / GetVMScriptVariable: the story VM's
/// Conditional scripts, `Story::vm_vars`), the stages done (GetStageDone: the story model's done set, `Story::stages_done`, which a
/// restore rebuilds from the ledger's stage history) and the references' cells where the story has them (`Story::place_of`: the
/// server's own record, never a game's report).
pub fn proc_story_facts_on() -> bool {
    std::env::var("SK_PROC_STORY_FACTS").map_or(true, |v| v != "0")
}

/// (r815, 12-17, `SK_PROC_FACTS_ONCE`, default on since r948, 12-22: 230 ms of the start's worst tick on the game PC without it, the same decisions with it, tests/r815_heavy_passes.rs; 0: off) Does one pass of hand-over decisions (`Procedures::begin_pass` .. `end_pass`:
/// main.rs `tick_interiors_live`'s alias-near loop, `alias_region_ok`, the wide scope's) read the story's facts once: the running quests and
/// each one's alias holders (`for_handover`'s check), their stages, the done stages, the script variables and the party's cells? Off, each
/// actor's `of` re-read them all (Helgen at MQ101 160: `interiors_alias_near` 113-728 ms a pass at first sight and at each MQ101 stage,
/// r809). The story does not change inside such a pass (the loops hold it borrowed), so every actor's decision reads the same values.
pub fn proc_facts_once_on() -> bool {
    match PROC_FACTS_ONCE.load(std::sync::atomic::Ordering::Relaxed) {
        1 => false,
        2 => true,
        _ => std::env::var("SK_PROC_FACTS_ONCE").map_or(true, |v| v != "0"), // (r815; on since r948) SK_PROC_FACTS_ONCE: a pass reads the story's facts once; default on, =0 off
    }
}
static PROC_FACTS_ONCE: std::sync::atomic::AtomicU8 = std::sync::atomic::AtomicU8::new(0);

/// (r815) Tests: the switch for this process (None: the environment's again).
pub fn set_proc_facts_once(on: Option<bool>) {
    PROC_FACTS_ONCE.store(on.map_or(0, |o| if o { 2 } else { 1 }), std::sync::atomic::Ordering::Relaxed);
}

/// (r1136, 12-29) `SK_PROC_OWN_FACTS` (default on; 0: off, as before): an actor's procedure is decided on the facts its own packages' conditions
/// read. Off, each decision asks the story for what EVERY package read so far names, and reads all their conditions again after each new one:
/// each actor met costs more than the last, and a city's twenty arrive in one pass (`interiors_alias_near` up to 183 ms, batch-1229-1721).
pub fn proc_own_facts_on() -> bool {
    static ENV: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    PROC_OWN_FACTS.get().unwrap_or_else(|| *ENV.get_or_init(|| std::env::var("SK_PROC_OWN_FACTS").map_or(true, |v| v.trim() != "0"))) // (r1136, 12-29) default on; 0: off
}
thread_local! {
    static PROC_OWN_FACTS: std::cell::Cell<Option<bool>> = const { std::cell::Cell::new(None) };
}
/// (r1136) Tests: `SK_PROC_OWN_FACTS` for this thread alone (None: the environment's).
pub fn set_proc_own_facts(on: Option<bool>) {
    PROC_OWN_FACTS.set(on);
}

/// (r815, `SK_PROC_FACTS_ONCE`) One pass's story facts, each read when first wanted: the running quests' stages and alias holders, the done
/// stages, the script variables asked so far (None: asked, the story has no value for it: left out, as `Story::vm_vars` leaves it), the
/// party's cells.
#[derive(Default)]
struct PassFacts {
    running: Option<Vec<u32>>,
    holders: BTreeMap<u32, Vec<(i32, u32)>>,
    stages: Option<BTreeMap<u32, u16>>,
    done: Option<BTreeMap<u32, std::collections::BTreeSet<u16>>>,
    vars: BTreeMap<(u32, String), Option<f32>>,
    party: Option<Vec<u32>>,
}

type IndexJob = std::thread::JoinHandle<(Option<String>, Option<sk_sim::worlddata::WorldData>, f64, Option<std::sync::Arc<sk_sim::worlddata::WorldData>>, Option<crate::interiors::Prepared>)>;

/// (mq-run round 260) The engine's current package procedure for the story's alias actors: simhost `procedure_of` over a Region whose
/// world data covers the actors asked. Cached per actor and the stage of the quest that holds it. Round 264: the world data is one
/// index of world.txt (`proc_index_on`), built on a thread on the live server.
#[derive(Default)]
pub struct Procedures {
    packages: Option<std::rc::Rc<String>>,
    world_txt: Option<std::rc::Rc<String>>,
    region: Option<crate::simhost::Region>,
    covered: std::collections::BTreeSet<u32>,
    cache: BTreeMap<u32, ((u32, u16), Result<String, String>)>,
    /// world.txt passes made (round 260: one per new set of alias actors; round 264's index: one)
    pub builds: usize,
    lazy: bool,
    /// (round 264) the index being built off the tick thread (`installed`)
    pending: Option<IndexJob>,
    /// (round 264) seconds spent building world data (world.txt passes), all told, and the longest a single `of` call blocked
    pub build_secs: f64,
    pub longest_block: f64,
    /// (mq-run round 278) the index, shared with the interiors' build threads (`SK_INTERIOR_REGIONS` on the live server: cloned on
    /// the index's own thread, so no clone ever blocks a tick)
    pub shared_world: Option<std::sync::Arc<sk_sim::worlddata::WorldData>>,
    /// (r763, `SK_BACKGROUND_BUILDS`) the interiors' set-up from the same index, made on the index's thread (`take_interiors_prep`)
    interiors_prep: Option<crate::interiors::Prepared>,
    /// (r815, `SK_PROC_FACTS_ONCE`) the facts of the pass in progress (`begin_pass`); None: outside a pass, or the switch off
    pass: Option<PassFacts>,
    /// (r815) reads of the story's facts by `for_handover` and `of`: the running quests, a quest's alias holders, the stages map, the done
    /// stages, a script-variable read, the party's cells (one each), for the tests
    pub fact_reads: u64,
}

impl Procedures {
    pub fn new(packages: Option<std::rc::Rc<String>>, world_txt: Option<std::rc::Rc<String>>) -> Procedures {
        Procedures { packages, world_txt, ..Default::default() }
    }

    /// The installed catalogue's packages.txt and world.txt (simhost `find_catalog`), read when first asked (the live server). With
    /// the index on (round 264) they are read and indexed on a thread; until it is done every actor's procedure is "not built yet".
    pub fn installed() -> Procedures {
        Procedures { lazy: true, ..Default::default() }
    }

    /// (mq-run round 273) The world index (round 264's: world.txt parsed for every form) and packages.txt's text, built if not yet:
    /// interiors.rs builds its regions from the same data (one world.txt pass per process). None: no data, or still being built.
    pub fn index(&mut self) -> Option<(&sk_sim::worlddata::WorldData, Option<std::rc::Rc<String>>)> {
        self.index_region()?.ok()?;
        let pk = self.packages.clone();
        self.region.as_ref().map(|r| (r.world_data_ref(), pk))
    }

    /// (mq-run round 278) The index for the interiors (shared, `Arc`) and packages.txt's text, once the index is in (live: built on
    /// its thread; None until then).
    pub fn shared_index(&mut self) -> Option<(std::sync::Arc<sk_sim::worlddata::WorldData>, Option<std::rc::Rc<String>>)> {
        self.index_region()?.ok()?;
        Some((self.shared_world.clone()?, self.packages.clone()))
    }

    /// (r763, `SK_BACKGROUND_BUILDS`) The interiors' set-up (interiors.rs `Prepared`: the index's own copy with its side files, its
    /// cells, the navmesh store), made on the index's thread, once the index is in: main.rs `tick_interiors_live` assembles the interiors
    /// from it (`Interiors::from_prepared`) instead of building it in that pass. None: not made (the switch off), not in yet, or taken.
    pub fn take_interiors_prep(&mut self) -> Option<crate::interiors::Prepared> {
        self.index_region()?.ok()?;
        self.interiors_prep.take()
    }

    /// (r815, `SK_PROC_FACTS_ONCE`) A pass of hand-over decisions begins: the story's facts are read once until `end_pass`. The caller
    /// holds the story unchanged in between (main.rs: a loop over the borrowed story). Off: nothing.
    pub fn begin_pass(&mut self) {
        self.pass = proc_facts_once_on().then(PassFacts::default);
    }

    /// (r815) The pass is over: the next decision reads the story again.
    pub fn end_pass(&mut self) {
        self.pass = None;
    }

    /// (r815) The running quests (the pass's, once).
    fn running(&mut self, st: &Story) -> Vec<u32> {
        match self.pass.as_mut() {
            Some(p) => {
                if p.running.is_none() {
                    self.fact_reads += 1;
                }
                p.running.get_or_insert_with(|| st.running_quests()).clone()
            }
            None => {
                self.fact_reads += 1;
                st.running_quests()
            }
        }
    }

    /// (r815) Does a running quest's alias hold `actor` (quest `q`'s holders: the pass's, once per quest)?
    fn holds(&mut self, st: &Story, q: u32, actor: u32) -> bool {
        match self.pass.as_mut() {
            Some(p) => {
                if !p.holders.contains_key(&q) {
                    self.fact_reads += 1;
                }
                p.holders.entry(q).or_insert_with(|| st.alias_holders(q)).iter().any(|h| h.1 == actor)
            }
            None => {
                self.fact_reads += 1;
                st.alias_holders(q).iter().any(|h| h.1 == actor)
            }
        }
    }

    /// The cached procedure of `actor` (whatever stage it was asked at).
    pub fn cached(&self, actor: u32) -> Option<&Result<String, String>> {
        self.cache.get(&actor).map(|c| &c.1)
    }

    /// (round 527) The procedure the region hand-over decides `actor` by (interiors.rs `drive`, `region_takes_alias`; live main.rs
    /// `tick_interiors_live` and `alias_region_ok`, the replay's `tick_interiors`). Decided here at first sight from the data the server
    /// has (`of`, with the first running quest whose alias holds it, as the hand-over's own loop finds it), not read only from the cache
    /// the census (replay) or the wide scope (live) fill later: before, a first-sight actor was "its procedure not asked yet" and a
    /// game's engine ran it for that pass, and live, where only the wide scope's candidates were ever asked, for every pass.
    /// A cached answer still current (its quest running at the stage it was asked at, still holding the actor) is reused, so an actor
    /// two quests hold is not decided again on every pass.
    pub fn for_handover(&mut self, st: &Story, actor: u32) -> Result<String, String> {
        if let Some(((q, s), v)) = self.cache.get(&actor).map(|(k, v)| (*k, v.clone())) {
            // (r815, SK_PROC_FACTS_ONCE: the running quests and the holders the pass's, read once)
            if st.stage_of(q) == Some(s) && self.running(st).contains(&q) && self.holds(st, q, actor) {
                return v;
            }
        }
        let running = self.running(st);
        let Some(q) = running.into_iter().find(|&q| self.holds(st, q, actor)) else {
            return Err("no running quest's alias holds it".into());
        };
        let stage = st.stage_of(q).unwrap_or(0);
        self.of(st, actor, q, stage).unwrap_or_else(|| Err("the server has no package data".into()))
    }

    /// (round 264) The index's region, once: from the thread's result (live) or built here from the texts given (`new`: headless).
    fn index_region(&mut self) -> Option<Result<(), String>> {
        if self.region.is_some() {
            return Some(Ok(()));
        }
        if std::mem::take(&mut self.lazy) {
            // (r763, SK_BACKGROUND_BUILDS) and the interiors' set-up from the same index, on the same thread (decided here, on the tick)
            let prep_interiors = crate::interiors::interior_regions_on() && crate::interiors::background_builds_on();
            self.pending = Some(std::thread::spawn(move || {
                let t0 = std::time::Instant::now();
                let read = |n: &str| crate::simhost::find_catalog(n).and_then(|p| std::fs::read_to_string(p).ok());
                let pk = read("packages.txt");
                let wd = read("world.txt").map(|w| sk_sim::worlddata::WorldData::parse(&w, &Default::default()));
                let shared = wd.as_ref().filter(|_| crate::interiors::interior_regions_on()).map(|w| std::sync::Arc::new(w.clone()));
                let secs = t0.elapsed().as_secs_f64();
                let prep = shared.as_ref().filter(|_| prep_interiors).map(|w| crate::interiors::Prepared::build(Some(w.clone()), crate::interiors::Prepared::installed_nav(), pk.as_deref()));
                (pk, wd, secs, shared, prep)
            }));
        }
        if let Some(job) = self.pending.take() {
            if !crate::journal::ready("story-actors", || job.is_finished()) {
                self.pending = Some(job);
                return Some(Err("the server's world data is still being built".into()));
            }
            let (pk, wd, secs, shared, prep) = job.join().ok()?;
            self.shared_world = shared;
            self.interiors_prep = prep;
            self.packages = pk.map(std::rc::Rc::new);
            self.build_secs += secs;
            self.builds += 1;
            let pk = self.packages.clone()?;
            self.region = Some(crate::simhost::Region::for_space(0, Some(pk), wd.unwrap_or_default(), &BTreeMap::new(), false));
            return Some(Ok(()));
        }
        let pk = self.packages.clone()?;
        let t0 = std::time::Instant::now();
        let wd = self.world_txt.take().map(|w| sk_sim::worlddata::WorldData::parse(&w, &Default::default())).unwrap_or_default();
        self.build_secs += t0.elapsed().as_secs_f64();
        self.builds += 1;
        self.region = Some(crate::simhost::Region::for_space(0, Some(pk), wd, &BTreeMap::new(), false));
        Some(Ok(()))
    }

    /// (r849) The package the server's selection gives ANY NPC now (a placed one no quest holds too: `stack` empty) and its procedure, as
    /// the regions decide it (simhost `Region::procedure_of`), on the world index with the story's facts. Not cached. None: no data.
    /// tests/r849_every_character.rs asks it of every NPC placed on the path of Act 1. Err: what `procedure_of` says it lacks.
    pub fn judge(&mut self, st: &Story, actor: u32, base: u32, cell: u32) -> Option<Result<(u32, String), String>> {
        if let Err(e) = self.index_region()? {
            return Some(Err(e));
        }
        self.decide(st, actor, base, cell, &st.alias_packages(actor))
    }

    /// (r852) Tests: after `judge`, the nodes no one decides in every package `actor` may run, its aliases' and its own (simhost
    /// `undecided_nodes`): (package, node, what is not known).
    pub fn undecided(&self, st: &Story, actor: u32, base: u32) -> Vec<(u32, usize, String)> {
        let Some(r) = self.region.as_ref() else { return Vec::new() };
        let own = r.packages_selectable(base);
        st.alias_packages(actor).into_iter().chain(own).flat_map(|p| r.undecided_nodes(p, actor).into_iter().map(move |(n, w)| (p, n, w))).collect()
    }

    /// (r849) Why the region's tree runner cannot run `pkg` for `actor` (simhost `tree_runs`), for a package refused by its procedure's name.
    pub fn tree_refuses(&self, pkg: u32, actor: u32) -> Option<String> {
        self.region.as_ref()?.tree_runs(pkg, actor).err()
    }

    /// (r852) Tests: the hour the index judges the schedules at.
    pub fn set_hour(&mut self, hour: f64) {
        let _ = self.index_region();
        if let Some(r) = self.region.as_mut() {
            r.hour = Some(hour);
        }
    }

    /// The index region's package data (r849: the sweep names each package, its template and its Location).
    pub fn packages(&self) -> Option<&sk_sim::packages::Packages> {
        self.region.as_ref().map(|r| r.packages())
    }

    /// (r852) The leaves `actor`'s package `pkg` reaches as the region would run it now (simhost `tree_runs`), after `judge`: what the NPC
    /// does, not only its package's first procedure. A Sandbox or Travel template is named as a whole.
    pub fn reached(&self, pkg: u32, actor: u32) -> Vec<String> {
        let Some(r) = self.region.as_ref() else { return Vec::new() };
        let nodes = r.tree_runs(pkg, actor).unwrap_or_default();
        let t = r.packages().tree(pkg);
        let name = |n: usize| match t.as_ref().and_then(|t| t.nodes.get(n)) {
            Some(sk_sim::ai::tree::Node::Procedure { name, .. }) => format!("{n}:{name}"),
            _ => format!("{n}"),
        };
        if nodes.is_empty() { vec![r.packages().template_name(pkg).to_string()] } else { nodes.into_iter().map(name).collect() }
    }

    /// `of`'s decision (and `judge`'s): the package and its procedure of `actor` (base, cell, its alias packages `stack`) on the index.
    fn decide(&mut self, st: &Story, actor: u32, base: u32, cell: u32, stack: &[u32]) -> Option<Result<(u32, String), String>> {
        let r = self.region.as_mut()?;
        r.route_index = proc_patrol_index_on();
        let stages_now = || st.running_quests().into_iter().filter_map(|x| st.stage_of(x).map(|s| (x, s))).collect::<BTreeMap<u32, u16>>();
        // (r815, SK_PROC_FACTS_ONCE) inside a pass, the story's facts are the pass's: each read once, the same values as a read here
        let reads = std::cell::Cell::new(0u64);
        let read = || reads.set(reads.get() + 1);
        r.stages = match self.pass.as_mut() {
            Some(p) => p.stages.get_or_insert_with(|| {
                read();
                stages_now()
            }).clone(),
            None => {
                read();
                stages_now()
            }
        };
        if proc_story_facts_on() {
            // (round 264) the story's own facts for the conditions: its VM's script variables, its done stages, its references' cells
            if r.prepare_procedure(base, stack).is_ok() {
                r.cond_subjects = [actor].into_iter().collect(); // (round 526) GetInFaction on the subject: this actor's ranks wanted
                // (r861) as the interiors hand their regions (`hand_story`): the story's fills of the aliases the stack's package inputs
                // name, and whether the story created the actor (sk-sim `SK_PACKAGE_ALIAS_INPUTS`, `SK_CREATED_NO_LINK`), before the
                // story's answers are asked for (GetDead on a fill). The index region decides the procedure the hand-over reads; before,
                // it read neither and refused WEDL03's GroupMovement (leg 06) and MQ201's created escape guards' default package (leg 07).
                r.hand_alias_fills(st, stack);
                r.set_story_refs(st, [actor]);
                r.facts_for(proc_own_facts_on().then_some((stack, base))); // (r1136, SK_PROC_OWN_FACTS)
                r.set_completed(|| st.completed_quests()); // (r900, SK_REGION_QUEST_COMPLETED)
                let party = match self.pass.as_mut() {
                    Some(PassFacts { done, vars, party, .. }) => {
                        r.set_vm_vars(
                            true,
                            |w| {
                                // only the variables this pass has not read yet (`Story::vm_vars` reads each want on its own)
                                let new: Vec<(u32, String)> = w.iter().filter(|x| !vars.contains_key(*x)).cloned().collect();
                                if !new.is_empty() {
                                    read();
                                    let got = st.vm_vars(&new);
                                    for x in new {
                                        let v = got.get(&x).copied();
                                        vars.insert(x, v);
                                    }
                                }
                                w.iter().filter_map(|x| vars.get(x).copied().flatten().map(|v| (x.clone(), v))).collect()
                            },
                            || {
                                done.get_or_insert_with(|| {
                                    read();
                                    st.stages_done()
                                })
                                .clone()
                            },
                        );
                        party
                            .get_or_insert_with(|| {
                                read();
                                st.party_cells()
                            })
                            .clone()
                    }
                    None => {
                        r.set_vm_vars(
                            true,
                            |w| {
                                read();
                                st.vm_vars(w)
                            },
                            || {
                                read();
                                st.stages_done()
                            },
                        );
                        read();
                        st.party_cells()
                    }
                };
                let cells = st.ref_cells_for(&r.condition_refs(stack, base));
                r.set_cells_now(cells, party);
            }
        }
        self.fact_reads += reads.get();
        Some(r.procedure_of(actor, base, cell, stack))
    }

    /// The procedure of `actor`'s package now (quest `q` at `stage` holds it): Ok(name) or Err(why undecidable). None: no data.
    pub fn of(&mut self, st: &Story, actor: u32, q: u32, stage: u16) -> Option<Result<String, String>> {
        if let Some((k, v)) = self.cache.get(&actor) {
            if *k == (q, stage) {
                return Some(v.clone());
            }
        }
        let t0 = std::time::Instant::now();
        let index = proc_index_on();
        if index {
            if let Err(e) = self.index_region()? {
                return Some(Err(e)); // (not cached: asked again once the index is in)
            }
        } else {
            if std::mem::take(&mut self.lazy) {
                let read = |n: &str| crate::simhost::find_catalog(n).and_then(|p| std::fs::read_to_string(p).ok()).map(std::rc::Rc::new);
                (self.packages, self.world_txt) = (read("packages.txt"), read("world.txt"));
            }
            let pk = self.packages.clone()?;
            if !self.covered.contains(&actor) {
                // (a rebuild covers every actor asked so far: one world.txt pass per new actor)
                self.covered.insert(actor);
                self.covered.extend(st.alias_actors().into_iter().map(|a| a.0));
                self.builds += 1;
                let b0 = std::time::Instant::now();
                let actors: Vec<crate::worldstream::Actor> = self.covered.iter().map(|&f| crate::worldstream::Actor { form: f, base: st.base_of(f), pos: [0.0; 3], yaw: 0.0, cell: st.place_of(f).0 }).collect();
                let shared = crate::streamnpcs::Shared::build(self.world_txt.as_deref().map(|s| s.as_str()), Some(pk.as_str()), &actors);
                self.region = Some(crate::simhost::Region::for_space(0, Some(pk.clone()), shared.world_data, &BTreeMap::new(), false));
                self.build_secs += b0.elapsed().as_secs_f64();
            }
        }
        let (cell, _) = st.place_of(actor);
        let v = self.decide(st, actor, st.base_of(actor), cell, &st.alias_packages(actor))?.map(|x| x.1);
        self.cache.insert(actor, ((q, stage), v.clone()));
        self.longest_block = self.longest_block.max(t0.elapsed().as_secs_f64());
        Some(v)
    }
}

/// The quests whose alias-held actors a story restraint makes the server's (mq-run round 82): MQ106 (Sahloknir, alias 47, in his
/// burial mound until MQ106AlduinScene's Alduin raises him); (r625) MQ301 (Odahviing, alias 4, in the yoke 000A85C3: 200's Fragment_15
/// SetRestrained(true) until MQ303 40's Fragment_16 SetRestrained(false); gym batch-1211-1137/bd30cd47-2's leg 14 had him a game's
/// (`npc own: 00045921 ... game-run as a running quest's alias`) and Freya's engine flew him off the yoke). Server
/// `--story-restraint Q,..`; `--no-story-restraint`: none.
pub const RESTRAINT_QUESTS: &str = "MQ106,MQ301";

/// A story restraint (mq-run round 82). FXDragonMoundScript.OnCellLoad (the mound 000CAF88; `pex.py dis`) restrains its dragonRef
/// (SetRestrained(true), SetGhost, SetAllowFlying(false), the underskin, `SkinGone`) until its OnActivate in state "waiting" (Alduin's
/// MQ106AlduinHoverAndResurrect) or AbortResurrection says SetRestrained(false). The engine's Actor::SetRestrained (+0x5EB970,
/// decompiled: client PuppetRules.h) puts a restrained actor in life state 6, where its AI does nothing: no package, no furniture exit,
/// no combat. So while the story's restraint stands no game's engine decides anything for that actor: the server holds it as a puppet
/// on every screen, in the furniture the ledger had it in, and a game's report of its own events is refused (`refuses_alias_report`).
/// The cause (stall-mq106-72-mound, batch-1128-1516): the story's SetRestrained(true) went to the owner alone (Route::Owner); ownership
/// moved to the world host, whose client released its replica (replica::Unsilence: `SetRestrained 0`), undoing the story's restraint;
/// its engine took Sahloknir out of furniture 000D33B8 80 ms later, every game followed, Freya's engine put him in combat, and her
/// OnCombatStateChanged report set 110. Returns Some(true) for a restraint, Some(false) for its end, None for another call.
pub fn restraint_call(native: &str, args: &[crate::net::CmdArg]) -> Option<bool> {
    if !native.eq_ignore_ascii_case("Actor.SetRestrained") {
        return None;
    }
    // (Papyrus: SetRestrained(bool abRestrained = true))
    Some(!matches!(args.first(), Some(crate::net::CmdArg::Bool(false)) | Some(crate::net::CmdArg::Int(0))))
}

#[derive(Default)]
pub struct StoryActors {
    pub on: bool,
    /// (mq-run round 299) the held flyers the server flies now (flyers.rs `Held::flown`): their place is the flight's pose, streamed as
    /// is (no navmesh route, no catch-up). (mq-run round 307) Every flyer the server flies, whichever writer (flyers.rs `fly_states`:
    /// Held, Aloft, a scene's flight grab, a Patrol), with its pose now: held wherever it is and streamed at that pose (`flown_poses`)
    flown: BTreeMap<u32, (u32, [f32; 3])>,
    /// (mq-run round 313) of `flown`, the ones Held flies (round 299's set): with `SK_FLOWN_STREAM=0` only these are sent (`sent`)
    flown_held: std::collections::BTreeSet<u32>,
    /// (r1009, SK_FLYER_OWNS_BODY) the bodies a flight left and no driver has yet, where the story has them (flyers.rs `Held::settle`),
    /// and those of them no other rule here holds: a region may take these from us (`holds_firmly`)
    between: BTreeMap<u32, (u32, [f32; 3])>,
    between_held: std::collections::BTreeSet<u32>,
    /// (r1009) of `between`, the ones left on the ground (`foe_bodies`)
    between_down: std::collections::BTreeSet<u32>,
    /// (mq-run round 313) this server's `SK_FLOWN_STREAM` (None: the process's env), per instance so tests compare both in parallel
    pub flown_stream: Option<bool>,
    /// (build 420) this server's `SK_RESTRAINED_PLACED` (None: the process's env), per instance so tests compare both in parallel
    pub restrained_placed: Option<bool>,
    /// (build 420) this server's `SK_SERVER_FOE_SKIPS_FLOWN` (None: the process's env), per instance for the tests
    pub foe_skips_flown: Option<bool>,
    /// (r651) this server's `SK_SCENE_PACKAGE_SEAT` / `SK_SCENE_WALK_END_BODY` / `SK_ONE_SEAT_ONE_ACTOR` (None: the process's env), per
    /// instance so tests compare both in parallel
    pub scene_package_seat: Option<bool>,
    pub scene_walk_end_body: Option<bool>,
    /// (r1158) this server's `SK_WALK_END_WALKS` (None: the process's env), per instance for the tests
    pub walk_end_walks: Option<bool>,
    /// (r1158) `SK_WALK_FROM_NEAR` (None: the environment's)
    pub walk_from_near: Option<bool>,
    /// (r1158) `SK_WALK_NEAR_ENDS` (None: the environment's)
    pub walk_near_ends: Option<bool>,
    /// (r1158) each walker and place that went by them, said once, in the next look
    near_notes: Vec<String>,
    near_said: std::collections::BTreeSet<(u32, u32)>,
    /// (r1190) this server's `SK_WALK_WAIT_KEEPS_ROUTE` (None: the environment's), per instance for the tests
    pub walk_wait_keeps_route: Option<bool>,
    /// (r1190) the bodies on the one route they keep until they have caught up with their walk
    keeps_route: std::collections::BTreeSet<u32>,
    /// (r1158, SK_WALK_ARRIVES) each walker's body a game may show, on a route: how far behind its walk's clock (the story's `walk_lag`)
    pub walk_lag: BTreeMap<u32, f32>,
    /// (r1158) the held actors the games are shown walking the rest of a walk the server's body is at the end of
    shown: BTreeMap<u32, Shown>,
    /// (r1158) the actors on an alias walk at the last update (a jump's log line names what moved it)
    alias_walkers: std::collections::BTreeSet<u32>,
    pub one_seat_one_actor: Option<bool>,
    /// (r821) this server's `SK_SCENE_WALKED_SEAT` (None: the process's env), per instance for the tests
    pub scene_walked_seat: Option<bool>,
    /// (r840) this server's `SK_SEAT_HOLDS_BODY` (None: the process's env), per instance for the tests
    pub seat_holds_body: Option<bool>,
    /// (coordinator, 12-25) this server's `SK_SEAT_HOLD_STEADY` (None: the process's env), per instance for the tests
    pub seat_hold_steady: Option<bool>,
    /// (r1070) `hold_loaded_cells` here (None: the switch)
    pub hold_loaded_cells: Option<bool>,
    /// (r850) the actors the server's scenes hold, with the switch on (`set_scene_held`)
    scene_held: std::collections::BTreeSet<u32>,
    /// (r840) the seats the server holds (NPC -> furniture), with the switch on (`set_seated`)
    seated: BTreeMap<u32, u32>,
    /// (r821) the held actors a scene's walk away from the sim moved since the story took them (`scene_walked_seat`)
    scene_walked: std::collections::BTreeSet<u32>,
    /// (r821) a puppet whose ledger seat `scene_walked_seat` refused: the seat, logged once per seat
    walked_refused: BTreeMap<u32, u32>,
    /// (r982) the ledger seats a scene walked their actor away from, not yet retracted (`take_seats_left`)
    seats_left: Vec<(u32, u32)>,
    /// (r1166, `stands_away`) an actor a scene's walk stood up from the ledger's seat: (the seat, the space, until when the games in another are told)
    stood: BTreeMap<u32, (u32, u32, f64)>,
    pub stands_away: Option<bool>,
    /// (r1032, story.rs `settle_seats`) this pass: the held actors with a seat to sit in, and those a scene has elsewhere than their seat
    pub seat_wants: BTreeMap<u32, u32>,
    pub seat_off: std::collections::BTreeSet<u32>,
    /// (r655) the held actors the alias-walk hold wanted at the last update (`walk_holds`: a game's claim of one is refused as such)
    walk_held: std::collections::BTreeSet<u32>,
    /// (r651) the actors on a scene's walk at the last update (`scene_walk_end_body`: whose walk ended since)
    scene_walkers: std::collections::BTreeSet<u32>,
    /// (r651) a puppet the ledger put in a seat another puppet holds (`one_seat_one_actor`): the seat, logged once per seat
    seat_refused: BTreeMap<u32, u32>,
    pub scope: Vec<Scope>,
    /// (mq-run round 113, the server's `--no-scene-actors` off) the cast of every scene the server plays (Story::scene_cast: the actors
    /// its package actions name) is held as well, in any quest and stage, wherever it is (no NEAR: a scene's walk may start where no
    /// player is), first and before the scopes' actors (MAX). Once a scene took it, it stays the server's after the scene while its quest
    /// still holds it in an alias and it is within NEAR of the party (`scene_taken`); far from the party, or let go by its quest, it is the
    /// games' again after LET_GO_SECS, as a scope's actor is.
    pub scenes: bool,
    pub scene_taken: std::collections::BTreeSet<u32>,
    pub puppets: BTreeMap<u32, Puppet>,
    /// the held set changed since the last `take_changed` (tell every game the puppets again)
    changed: bool,
    told: Vec<u32>,
    pub taken_total: u64,
    pub released_total: u64,
    pub jumps: u64,
    pub off_mesh: u64,
    last: Option<f64>,
    /// (round 82) the quests whose alias actors a story restraint makes the server's (RESTRAINT_QUESTS)
    pub restraint_quests: Vec<u32>,
    /// the actors the story's scripts restrained (SetRestrained true sent, no false since): actor -> when
    pub restrained: BTreeMap<u32, f64>,
    /// (mq-run round 151) the NPCs the inn's sim handed over when the story took them to another space (simhost `handed_forms`):
    /// held wherever the story has them (one of each, the server's), until the sim takes them back
    pub handed: Vec<u32>,
    /// (mq-run round 215) the actors the story's restraint held and its SetRestrained(false) raised (Sahloknir, Alduin's raise at
    /// MQ106 100): once no playing scene casts them they are no puppet of round 113's `scene_taken` rule (`raised_let_go`)
    pub raised: std::collections::BTreeSet<u32>,
    /// `SK_RAISED_LET_GO=0` (read by `new`): a raised actor stays a scene's puppet, as before round 215
    pub keep_raised: bool,
    /// (r742, SK_HELD_DRAGON_STANDS) the raised actors that stay held after the scene that cast them: main.rs and the leg replay set it
    /// each pass to the raised flyers the story turned on the players (fights.rs `held_foe_flyer`). The server's fight takes such a
    /// dragon where it stands (fights.rs `stands_held`); round 215's let-go handed it to a game's engine (build 432: Sahloknir's fight
    /// came only because the server's detection saw him in the one pass between MQ106 110 and the let-go)
    pub raised_held: std::collections::BTreeSet<u32>,
    /// (r607, `walk_route_on`) each walking puppet's route, asked once per walk
    pub walk_routes: BTreeMap<u32, WalkRoute>,
    /// (r995) the walks whose way over the ground is still being planned (groundways.rs): the walker stands
    way_waits: BTreeMap<u32, WalkKey>,
    /// (r607) walks with no navmesh route known (the puppet stands, then is placed at the end)
    pub walk_unrouted: u64,
}

/// (mq-run round 215, leg 06 on 0b861daa, batch-1202-0744) A raised dragon is a game's to fight, as round 82 meant ("from then the dragon
/// is a game's to fight"). Round 113's scene rule had taken Sahloknir again: MQ106AlduinScene 00032DA3 casts him (alias 47, phase 11's
/// Travel 000D33B6) before the raise lets the restraint go, so `scene_taken` kept him the server's puppet after the scene stopped
/// (phase 17) for as long as MQ106's alias 47 holds him: to the quest's end. A puppet has no AI on any screen and the server's fight
/// starts on a game's sighting or a blow, so no fight ever came (`story actors: 4 held now [.. 00032D9F ..]` to the leg's end, 0 fights,
/// the bots 470 off on the mound for 7 minutes, MQ106 150 never). `SK_RAISED_LET_GO=0`: off (kept, as before).
pub fn raised_let_go() -> bool {
    std::env::var("SK_RAISED_LET_GO").map_or(true, |v| v != "0")
}

/// (`shieldkin.npc place`, mq-run round 64) How often every game is told where the server has its own NPCs that are in another space
/// than that game's player (seconds). A stream: latest wins, so a lost or late one is covered by the next; a game that joins or
/// resumes has it within this.
pub const AWAY_PLACES_EVERY: f64 = 2.0;

/// The `shieldkin.npc place` payload for a game whose player is in `player_space`: `FORM:SPACE:X:Y:Z` (hex, hex, whole units) for each
/// of the server's NPCs (`places`: form, space, position) in another space. A game in our space has the 15 Hz batch instead; one whose
/// space the server does not know yet (0) gets none of either kind. None: nothing to tell. The client (Npcs.cpp PlaceUnloaded,
/// [Experimental] UnloadedAtServer) puts its copy with no 3D there and parks it, so its own engine never walks it (leg 7's Delphine).
pub fn away_places_payload(player_space: u32, places: &[(u32, u32, [f32; 3])]) -> Option<String> {
    if player_space == 0 {
        return None;
    }
    let mut seen = std::collections::BTreeSet::new();
    let toks: Vec<String> = places
        .iter()
        .filter(|(f, _, _)| seen.insert(*f))
        .filter(|(_, s, _)| *s != 0 && *s != player_space)
        .map(|(f, s, p)| format!("{f:08X}:{s:08X}:{:.0}:{:.0}:{:.0}", p[0], p[1], p[2]))
        .collect();
    (!toks.is_empty()).then(|| toks.join(" "))
}

fn d2(a: [f32; 3], b: [f32; 3]) -> f32 {
    ((a[0] - b[0]).powi(2) + (a[1] - b[1]).powi(2)).sqrt()
}

fn d3(a: [f32; 3], b: [f32; 3]) -> f32 {
    ((a[0] - b[0]).powi(2) + (a[1] - b[1]).powi(2) + (a[2] - b[2]).powi(2)).sqrt()
}

/// (mq-run round 307) The pose of every flyer the server flies (`states`: flyers.rs `fly_states`, every writer): a Patrol's from its
/// flight (`patrol`: Flyers::poses, never written to the story's place), every other writer's from the story's place (`place`: Aloft, a
/// scene's flight grab and Held write it, Model::fly_to). A flyer with neither is left out. (mq-run round 313) This is the simulation's
/// one body of each flyer whatever `SK_FLOWN_STREAM` says: the switch changes only what is sent (`StoryActors::sent`), never which
/// bodies the story actors hold, so the triggers, shout cones and fights read the same body with the stream on or off. A flyer the
/// server's fight has is the fight's (`World::taken`, main.rs and the leg replay alike: the fight is its writer and its body).
pub fn flown_poses(
    states: &BTreeMap<u32, crate::flyers::FlyState>,
    held: &std::collections::BTreeSet<u32>,
    patrol: &[(u32, u32, [f32; 3])],
    place: impl Fn(u32) -> Option<(u32, [f32; 3])>,
) -> BTreeMap<u32, (u32, [f32; 3])> {
    let mut out = BTreeMap::new();
    for &a in states.keys().chain(held.iter()) {
        if let Some(p) = patrol.iter().find(|p| p.0 == a).map(|p| (p.1, p.2)).or_else(|| place(a)) {
            out.insert(a, p);
        }
    }
    out
}

/// (mq-run round 307/313) `SK_FLOWN_STREAM` (default on): every flyer the server flies is sent at its flight's pose; `0` sends only
/// Held's (round 299's). A sending switch only (`StoryActors::sent`).
pub fn flown_stream() -> bool {
    std::env::var("SK_FLOWN_STREAM").map_or(true, |v| v != "0")
}

/// Where the story has `actor` now: on a walk, its point at the walk's fraction (one space: the straight line from where it began to
/// the destination, the same line `Model::partway` leaves it on when the walk is cut); else its place.
pub fn goal_of(st: &Story, actor: u32, scene_walks: &[(u32, (u32, [f32; 3]), u32, f32)], alias_walks: &[(u32, (u32, [f32; 3]), u32, f32)]) -> Option<(u32, [f32; 3])> {
    let walk = scene_walks.iter().chain(alias_walks).find(|w| w.0 == actor);
    if let Some(&(_, from, dest, frac)) = walk {
        if let Some((ds, dp)) = st.model().walk_to(actor, dest).filter(|(s, _)| *s == from.0) {
            let f = frac.clamp(0.0, 1.0);
            let _ = ds;
            return Some((from.0, [from.1[0] + (dp[0] - from.1[0]) * f, from.1[1] + (dp[1] - from.1[1]) * f, from.1[2] + (dp[2] - from.1[2]) * f]));
        }
    }
    st.ref_place(actor)
}

/// (r607) `SK_WALK_ROUTE` (default on; 0: off, the straight line as before): a walk the story times (a scene's Travel away from the
/// sim, an alias Travel) puts its puppet on the navmesh route from where the walk began to its destination, at the walk's fraction of
/// the route's length; with no route known, the puppet stands where the walk began and is placed at the destination when the walk ends.
/// Never the straight line: build 412 (658d1f2e-1), MQ101 320's KeepScene2A Travel 000BF488 slid Hadvar from (895, 4186) to the marker
/// 000BF482 (1263, 2754) through the storeroom's west wall on every screen, where the engine walks him through the door 000938F2.
pub fn walk_route_on() -> bool {
    std::env::var("SK_WALK_ROUTE").map_or(true, |v| v != "0")
}

type WalkKey = (u32, u32, [i32; 3], u32);

/// (r607) One walk's route, asked once: the key is (actor, the walk's start space, its start rounded, the destination reference).
#[derive(Clone, Debug)]
pub struct WalkRoute {
    key: WalkKey,
    /// the route's points from the walk's start to the destination (empty: no route known)
    pub pts: Vec<[f32; 3]>,
    len: f32,
    /// (r655) a walk through load doors: Model::nav_walk's (space, point, the walk's length up to it); empty for a one-space walk
    legs: Vec<(u32, [f32; 3], f32)>,
    /// (r1158) an end of the walk stands off the navmesh: it goes by the nearest place (`way_near_ends`)
    near: bool,
}

/// (r977, 12-23) `SK_WALK_ON_GROUND`, default on; 0: a walk too long for one navmesh route goes on the straight line, as before. Origin: Riverwood's
/// guard 0001B747, off to Whiterun with MQ102's soldiers (43,000 units: no route within the search's nodes), walked through the hill on every
/// screen, and when his walk was cut short stood 21.6 units inside rock 0001F21E, under the ground, for good.
pub fn walk_on_ground_on() -> bool {
    match WALK_ON_GROUND.load(std::sync::atomic::Ordering::Relaxed) {
        1 => false,
        2 => true,
        // (r977, 12-23) default on; `0`: the straight line
        _ => std::env::var("SK_WALK_ON_GROUND").map_or(true, |v| v != "0"),
    }
}
static WALK_ON_GROUND: std::sync::atomic::AtomicU8 = std::sync::atomic::AtomicU8::new(0);
/// (r977, tests) force `walk_on_ground_on` (None: the environment's).
pub fn set_walk_on_ground(v: Option<bool>) {
    WALK_ON_GROUND.store(match v { None => 0, Some(false) => 1, Some(true) => 2 }, std::sync::atomic::Ordering::Relaxed);
}

/// (r977) A straight outdoor leg `a`-`b` of worldspace `world` as a way over the navmesh: by points on it a grid cell apart, a route between each two
/// (none: the line between them). A STAND-IN for the engine's own long way (its low-level search over the NAVI infos, not ported).
fn over_ground(nav: &Navmeshes, world: u32, a: [f32; 3], b: [f32; 3]) -> Vec<[f32; 3]> {
    let _w = sk_sim::worklog::span("ground way", || format!("{world:08X} ({:.0}, {:.0}) to ({:.0}, {:.0})", a[0], a[1], b[0], b[1])); // (r990: a measure)
    let n = (d3(a, b) / 4096.0).ceil().max(1.0) as usize;
    let mut out = vec![a];
    // (r995, SK_ROUTE_ONE_SEARCH) the routes from where the way has got to
    let mut here = nav.routes_from(world, a);
    // (bench tick-cost, SK_GROUND_OFF_MESH) a place no route can start from (on no navmesh triangle: every route from it is "none"), kept
    // while the way is still there: the points between are not asked for, the same nothing found
    let mut off_mesh: Option<[f32; 3]> = None;
    'points: for k in 1..=n {
        let from = out[out.len() - 1];
        if here.from() != from {
            here = nav.routes_from(world, from);
        }
        if k < n && crate::gamedata::navmesh::ground_off_mesh_on() {
            if off_mesh != Some(from) {
                off_mesh = nav.locate(world, 0, from, 200.0).is_none().then_some(from);
            }
            if off_mesh.is_some() {
                continue;
            }
        }
        if k == n {
            out.extend(here.route_dry(b, 64.0, 4000).or_else(|| here.route(b, 64.0, 4000)).unwrap_or_default());
            out.push(b);
            break;
        }
        let f = k as f32 / n as f32;
        let p = [a[0] + (b[0] - a[0]) * f, a[1] + (b[1] - a[1]) * f, a[2] + (b[2] - a[2]) * f];
        let far = |q: [f32; 3]| (q[0] - p[0]).powi(2) + (q[1] - p[1]).powi(2);
        // the nearest dry point of the navmesh there with a dry way to it, for the server's walkers (Nords) do not swim: one on a piece of its own
        // (a rock's top) or an islet has none (0001B743, cut short on one in Riverwood's river, stood there for good). None near: through the water
        let mut near: Vec<[f32; 3]> = nav.triangles_near(world, 0, p, 2048.0).into_iter().filter(|t| nav.tri_flags(t.0, t.1) & crate::gamedata::navmesh::WATER == 0).map(|t| t.2).collect();
        near.sort_by(|x, y| far(*x).total_cmp(&far(*y)));
        let mut asked: Vec<[f32; 3]> = Vec::new();
        for q in near {
            if asked.len() == 6 {
                break;
            }
            if asked.iter().any(|x| d3(*x, q) < 256.0) {
                continue;
            }
            asked.push(q);
            if let Some(way) = here.route_dry(q, 64.0, 4000) {
                out.extend(way);
                out.push(q);
                continue 'points;
            }
        }
        if let Some((q, way)) = asked.iter().find_map(|q| Some((*q, here.route(*q, 64.0, 4000)?))) {
            out.extend(way);
            out.push(q);
        }
        // (none: on to the next point from here)
    }
    out
}

/// (bench tick-cost) Tests: `over_ground`, a walker's way over the ground of `world` from `a` to `b`.
pub fn ground_way(nav: &Navmeshes, world: u32, a: [f32; 3], b: [f32; 3]) -> Vec<[f32; 3]> {
    over_ground(nav, world, a, b)
}

/// The way `from`-`to` a walk goes, through load doors, each point with the walk's length up to it: the navmesh's (Model::nav_walk); no navmesh
/// path for a leg: the straight legs between the doors the walk was timed on, (r977) over the ground outdoors. (r995, SK_WALK_OFF_TICK) None:
/// a leg's way over the ground is still being planned; never with `now`. `asked`: this walk was asked for before and had no navmesh path.
fn long_way(st: &Story, nav: Option<&Navmeshes>, from: (u32, [f32; 3]), to: (u32, [f32; 3]), asked: bool, now: bool) -> Option<Vec<(u32, [f32; 3], f32)>> {
    if let Some(way) = (!asked).then(|| st.model().nav_walk(from, to)).flatten() {
        return Some(way);
    }
    let Some((_, ls)) = st.model().walk_route(from, to) else { return Some(Vec::new()) };
    // (every leg is asked for, so that they are planned side by side)
    let legs: Vec<Option<Vec<[f32; 3]>>> = ls.iter().map(|&(sp, a, b)| match nav.filter(|_| walk_on_ground_on() && !st.is_interior(sp)) {
        None => Some(vec![a, b]),
        Some(n) => match st.ground_ways() {
            Some(w) if now => Some(w.now(sp, a, b)),
            Some(w) => w.ask(sp, a, b),
            None => Some(over_ground(n, sp, a, b)),
        },
    }).collect();
    let legs: Option<Vec<Vec<[f32; 3]>>> = legs.into_iter().collect();
    {
        let legs = legs?;
        let mut out: Vec<(u32, [f32; 3], f32)> = Vec::new();
        let mut total = 0.0f32;
        for ((sp, _, _), pts) in ls.into_iter().zip(legs) {
            for (i, p) in pts.iter().enumerate() {
                total += if i == 0 { 0.0 } else { d3(pts[i - 1], *p) };
                out.push((sp, *p, total));
            }
        }
        Some(out)
    }
}

/// (bench act1-sims, 12-25) `SK_CUT_WALK_INSIDE`, default on; 0: off, as before: a walk that began in an interior and is cut short leaves its
/// actor on the straight line between the walk's ends. Origin: section-00-mq101-460-500's sim on 930fe60f (build 467), 1 FAIL in its first 2 runs:
/// MQ101's two Stormcloaks FD000004 and FD000006 were on the server's alias Travel 0003EB76 through Helgen's keep 0005DE24, the party killed the
/// torture room's two before they arrived, MQ101 470 changed their package and the walk was cut "79% of the way". Their puppets stood on the
/// navmesh way at (-2677, -3140, -1315); the story was left with them on the line through the rock at (-971, -3666, -1077), 240 units above
/// any floor, and the server's fight that took them in that pass took them THERE (createdfoes.rs reads the story's place). Nobody could reach
/// them and they could reach nobody: the fight never ended and MQ101 500 was never set (the sim's stall rule ended the run at 202 s). The engine
/// has such an actor where its path follower walked it, node to node along its path, and re-evaluates its package there (docs/re/AI.md 22.1,
/// 4.4): never on a line through walls. r977 (`SK_WALK_ON_GROUND`) closed this for outdoor walks only.
pub fn cut_walk_inside_on() -> bool {
    match CUT_WALK_INSIDE.load(std::sync::atomic::Ordering::Relaxed) {
        1 => false,
        2 => true,
        // (bench act1-sims, 12-25) default on; `0`: the straight line
        _ => std::env::var("SK_CUT_WALK_INSIDE").map_or(true, |v| v != "0"),
    }
}
static CUT_WALK_INSIDE: std::sync::atomic::AtomicU8 = std::sync::atomic::AtomicU8::new(0);
/// (bench act1-sims, tests) force `cut_walk_inside_on` (None: the environment's).
pub fn set_cut_walk_inside(v: Option<bool>) {
    CUT_WALK_INSIDE.store(match v { None => 0, Some(false) => 1, Some(true) => 2 }, std::sync::atomic::Ordering::Relaxed);
}

/// (r977) Where a walk `from`-`to` cut short `frac` of the way leaves its actor: the point of the way his puppet was on (`walk_goal`). None: the
/// switch off, (bench act1-sims, `SK_CUT_WALK_INSIDE` off) the walk's start in an interior, or no way known. Those who walked together (Riverwood's three guards) went one way at one pace: each
/// stops behind the one already there, a body's room back, not in him.
pub fn cut_place(st: &Story, form: u32, from: (u32, [f32; 3]), to: (u32, [f32; 3]), frac: f32) -> Option<(u32, [f32; 3])> {
    let way = if st.is_interior(from.0) {
        // (bench act1-sims, SK_CUT_WALK_INSIDE) the navmesh way his puppet was walked on (`walk_goal`: the same search, the same ends); none
        // known: the line, as before
        if !cut_walk_inside_on() || !walk_route_on() {
            return None;
        }
        st.model().nav_walk(from, to)?
    } else {
        if !walk_on_ground_on() {
            return None;
        }
        long_way(st, st.navmesh(), from, to, false, true)?
    };
    let len = way.last().map(|l| l.2).filter(|&l| l > 0.0)?;
    let mut at = len * frac.clamp(0.0, 1.0);
    if room_sees_all_on() {
        // (r1136, SK_ROOM_SEES_ALL) r1123's rule and its helpers: in nobody's room, whoever they are; the start taken too: beside it
        let m = st.model();
        let taken = |p: (u32, [f32; 3])| !m.bodies_near(form, p.0, p.1, WALK_END_ROOM).is_empty();
        while at > 0.0 && taken(along_legs(&way, at)) {
            at = (at - 96.0).max(0.0);
        }
        let p = along_legs(&way, at);
        return Some(if at > 0.0 { p } else { m.clear_spot(form, p, p.1, 256.0) });
    }
    let end = along_legs(&way, at);
    // (r1136, SK_CHARACTERS_BY_SPACE) the same characters, asked of that space's alone; off: picked out of every reference, at each cut
    let states = &st.model().refs;
    let who: Vec<u32> = if characters_by_space_on() {
        st.model().characters_in(end.0).into_iter().filter(|r| states.contains_key(r)).collect()
    } else {
        count_bodies_looked(states.len());
        states.keys().copied().filter(|&r| st.is_actor(r)).collect()
    };
    let others: Vec<[f32; 3]> = who.into_iter().filter(|&r| r != form).filter_map(|r| st.ref_place(r)).filter(|p| p.0 == end.0 && d3(p.1, end.1) < 1024.0).map(|p| p.1).collect();
    while at > 0.0 && others.iter().any(|o| d3(*o, along_legs(&way, at).1) < 64.0) {
        at = (at - 96.0).max(0.0);
    }
    Some(along_legs(&way, at))
}

/// (r655) The point `at` units along a walk through load doors (Model::nav_walk's points, non-empty; a door is a step of no length).
pub fn along_legs(legs: &[(u32, [f32; 3], f32)], at: f32) -> (u32, [f32; 3]) {
    for w in legs.windows(2) {
        let (a, b) = (w[0], w[1]);
        if a.0 == b.0 && at <= b.2 && b.2 > a.2 {
            let k = ((at - a.2) / (b.2 - a.2)).clamp(0.0, 1.0);
            return (a.0, [a.1[0] + (b.1[0] - a.1[0]) * k, a.1[1] + (b.1[1] - a.1[1]) * k, a.1[2] + (b.1[2] - a.1[2]) * k]);
        }
        if at < b.2 {
            return (a.0, a.1);
        }
    }
    let l = legs[legs.len() - 1];
    (l.0, l.1)
}

/// (r607) The point at `frac` of a route's length (`pts` non-empty).
pub fn along(pts: &[[f32; 3]], len: f32, frac: f32) -> [f32; 3] {
    let mut left = len * frac.clamp(0.0, 1.0);
    for w in pts.windows(2) {
        let d = d3(w[0], w[1]);
        if d >= left && d > 0.0 {
            let k = left / d;
            return [w[0][0] + (w[1][0] - w[0][0]) * k, w[0][1] + (w[1][1] - w[0][1]) * k, w[0][2] + (w[1][2] - w[0][2]) * k];
        }
        left -= d;
    }
    *pts.last().unwrap()
}

/// (r995, 12-24) `SK_WALK_START_STANDS` (default on; `0`: off, its whole way is planned first): a walk none of which is walked yet has its
/// walker where the walk begins, whatever its way. An alias Escort's walk is told as one that begins, each step, where the escort is
/// (simhost.rs `alias_walks_now`): leg 06 planned Delphine's way to Kynesgrove again for each of 41 steps, to stand her at its first point.
pub fn walk_start_stands_on() -> bool {
    match WALK_START_STANDS.load(std::sync::atomic::Ordering::Relaxed) {
        1 => false,
        2 => true,
        _ => std::env::var("SK_WALK_START_STANDS").map_or(true, |v| v.trim() != "0"), // (r995, 12-24) default on; 0: off
    }
}
static WALK_START_STANDS: std::sync::atomic::AtomicU8 = std::sync::atomic::AtomicU8::new(0);
/// (r995, tests) force `walk_start_stands_on` (None: the environment's).
pub fn set_walk_start_stands(v: Option<bool>) {
    WALK_START_STANDS.store(match v { None => 0, Some(false) => 1, Some(true) => 2 }, std::sync::atomic::Ordering::Relaxed);
}

impl StoryActors {
    /// (r995, tests) The way of `actor`'s walk is still being planned.
    pub fn way_waited(&self, actor: u32) -> bool {
        self.way_waits.contains_key(&actor)
    }

    /// (r995, SK_WALK_OFF_TICK) The way of `actor`'s walk is still being planned: it stands where it is (not held yet: where the walk began).
    fn stands_waiting(&mut self, actor: u32, key: WalkKey, from: (u32, [f32; 3])) -> (u32, [f32; 3]) {
        self.way_waits.insert(actor, key);
        self.puppets.get(&actor).map_or(from, |p| (p.space, p.pos))
    }

    /// (r607) Where the story has `actor` now, its walks on the navmesh route (`walk_route_on`; off: `goal_of`'s straight line).
    pub fn walk_goal(&mut self, st: &Story, nav: Option<&Navmeshes>, actor: u32, scene_walks: &[(u32, (u32, [f32; 3]), u32, f32)], alias_walks: &[(u32, (u32, [f32; 3]), u32, f32)]) -> Option<(u32, [f32; 3])> {
        sk_sim::worklog::set_actor(actor); // (bench tick-cost: a measure: whose search a span names)
        if !walk_route_on() {
            return goal_of(st, actor, scene_walks, alias_walks);
        }
        let walk = scene_walks.iter().chain(alias_walks).find(|w| w.0 == actor).copied();
        let Some((_, from, dest, frac)) = walk else {
            self.walk_routes.remove(&actor);
            self.way_waits.remove(&actor);
            return st.ref_place(actor);
        };
        if frac <= 0.0 && walk_start_stands_on() && st.ref_place(dest).is_some() {
            return Some(from); // (r995, SK_WALK_START_STANDS)
        }
        // (r1123, SK_TRAVEL_ENDS_IN_RADIUS) to where the walk ends: the destination's place, or short of it by its package's radius
        let Some((_, dp)) = st.model().walk_to(actor, dest).filter(|(s, _)| *s == from.0) else {
            // (r655, the alias-walk hold) a walk through load doors (Dragonsreach to the fort): the body on the walk's route through
            // the doors (Model::nav_walk, the legs `walk_length` timed it on) at the walk's fraction of its length; none known: where the
            // story has it. (A scene's walk through doors too: before r768 that body stood inside until the walk ended.)
            if let Some(to) = st.model().walk_to(actor, dest) {
                let key = (actor, from.0, [from.1[0] as i32, from.1[1] as i32, from.1[2] as i32], dest);
                if self.walk_routes.get(&actor).is_none_or(|r| r.key != key) {
                    // (no navmesh path for a leg: the straight legs between the doors the walk was timed on)
                    let asked = self.way_waits.get(&actor) == Some(&key);
                    let Some(legs) = long_way(st, nav, from, to, asked, false) else { return Some(self.stands_waiting(actor, key, from)) };
                    self.way_waits.remove(&actor);
                    let len = legs.last().map_or(0.0, |l| l.2);
                    self.walk_routes.insert(actor, WalkRoute { key, pts: Vec::new(), len, legs, near: false });
                }
                let r = &self.walk_routes[&actor];
                if !r.legs.is_empty() && r.len > 0.0 {
                    return Some(along_legs(&r.legs, r.len * frac.clamp(0.0, 1.0)));
                }
            }
            self.walk_routes.remove(&actor);
            return st.ref_place(actor);
        };
        let key = (actor, from.0, [from.1[0] as i32, from.1[1] as i32, from.1[2] as i32], dest);
        if self.walk_routes.get(&actor).is_none_or(|r| r.key != key) {
            let (world, cell) = if st.is_interior(from.0) { (0, from.0) } else { (from.0, 0) };
            let asked = self.way_waits.get(&actor) == Some(&key);
            let mut pts = nav.filter(|_| !asked).and_then(|n| n.route(world, cell, from.1, dp, 64.0, 4000)).filter(|r| r.len() > 1).unwrap_or_default();
            let mut near = false;
            if pts.is_empty() && self.walk_near_ends.unwrap_or_else(walk_near_ends) && scene_walks.iter().any(|w| w.0 == actor) {
                pts = nav.and_then(|n| way_near_ends(n, world, cell, from.1, dp)).unwrap_or_default(); // (r1158)
                near = !pts.is_empty();
                if let Some((a, b)) = nav.filter(|_| !pts.is_empty() && self.near_said.insert((actor, dest))).and_then(|n| near_ends_of(n, world, cell, from.1, dp)) {
                    self.near_notes.push(format!("story actors: {actor:08X}'s scene walk to {dest:08X}: an end off the navmesh, by the nearest place on it: {:.0} units from its start, {:.0} from its end (SK_WALK_NEAR_ENDS; walls not checked)", d3(a, from.1), d3(b, dp)));
                }
            }
            if pts.is_empty() && cell == 0 && self.walk_from_near.unwrap_or_else(walk_from_near) && scene_walks.iter().any(|w| w.0 == actor) {
                pts = nav.and_then(|n| way_from_near(n, world, from.1, dp)).unwrap_or_default(); // (r1158)
            }
            if !pts.is_empty() {
                // (the route runs from the walk's start to the destination itself: its ends may stand just off the navmesh)
                pts.insert(0, from.1);
                pts.push(dp);
            } else {
                self.walk_unrouted += !asked as u64;
                if let Some(n) = nav.filter(|_| walk_on_ground_on() && cell == 0 && alias_walks.iter().any(|w| w.0 == actor)) {
                    // (r977: an alias walk's, on a line until then)
                    let way = st.ground_ways().map_or_else(|| Some(over_ground(n, world, from.1, dp)), |w| w.ask(world, from.1, dp));
                    let Some(way) = way else { return Some(self.stands_waiting(actor, key, from)) };
                    self.way_waits.remove(&actor);
                    pts = way;
                }
            }
            let len = pts.windows(2).map(|w| d3(w[0], w[1])).sum();
            self.walk_routes.insert(actor, WalkRoute { key, pts, len, legs: Vec::new(), near });
        }
        let r = &self.walk_routes[&actor];
        if r.pts.is_empty() {
            // (r659, the alias-walk hold) an alias walk with no navmesh route (the gym's moveto put Irileth on Whiterun's gate door's
            // own spot, off the navmesh): on the straight line the walk was timed on, not standing at its start for the whole walk and
            // jumping to its end (every game would see her stand 54 s at the gate, then vanish to the fort)
            if alias_walks.iter().any(|w| w.0 == actor) {
                let k = frac.clamp(0.0, 1.0);
                return Some((from.0, [from.1[0] + (dp[0] - from.1[0]) * k, from.1[1] + (dp[1] - from.1[1]) * k, from.1[2] + (dp[2] - from.1[2]) * k]));
            }
            // (no route known: stands where the walk began, placed at the destination when the walk would end)
            return Some((from.0, if frac >= 1.0 { dp } else { from.1 }));
        }
        Some((from.0, along(&r.pts, r.len, frac)))
    }

    pub fn new(on: bool, scope: Vec<Scope>) -> StoryActors {
        StoryActors { on, scope, keep_raised: !raised_let_go(), ..Default::default() }
    }

    /// The scene rule on or off (`scenes`).
    pub fn with_scenes(mut self, on: bool) -> StoryActors {
        self.scenes = on;
        self
    }

    /// Either rule is on: `update` has work.
    pub fn active(&self) -> bool {
        self.on || self.scenes || !self.flown.is_empty() || !self.between.is_empty() || !self.puppets.is_empty()
    }

    /// The scene cast the rule takes now (empty with `scenes` off or the story's Model::scene_actors off).
    fn cast(&self, st: &Story) -> Vec<(u32, i32, u32)> {
        if !self.scenes || !st.scene_actors_on() {
            return Vec::new();
        }
        st.scene_cast()
    }

    /// Whether a scene took `form` and its quest (the holder's) still holds it in an alias.
    fn scene_kept(&self, st: &Story, form: u32) -> bool {
        self.scene_taken.contains(&form) && !self.raised_out(form) && self.puppets.get(&form).is_some_and(|p| st.alias_holders(p.holder.0).iter().any(|h| h.1 == form))
    }

    /// (mq-run round 260) Quest `q` is in the scopes only by a `*:FROM` scope (no named scope covers it at its stage), with
    /// `capable_rule` on: its actors are the server's only where a puppet runs their procedure.
    pub fn wide_only(&self, st: &Story, q: u32) -> bool {
        let stage = st.stage_of(q).unwrap_or(0);
        capable_rule() && !self.scope.iter().any(|s| s.quest == q && s.covers(q, stage)) && self.scope.iter().any(|s| s.quest == ANY && s.covers(q, stage))
    }

    /// (mq-run round 260) The actors the wide scope alone would take now (alive, placed, near a player, not another driver's): (form,
    /// quest, stage). The caller asks each one's procedure (`Procedures::of`) before `update`.
    pub fn wide_candidates(&self, st: &Story, party: &[(u32, [f32; 3])]) -> Vec<(u32, u32, u16)> {
        let mut out = Vec::new();
        if !self.on {
            return out;
        }
        for q in scoped_quests(&self.scope, st).into_iter().filter(|&q| self.wide_only(st, q)) {
            let stage = st.stage_of(q).unwrap_or(0);
            for (_, r) in st.alias_holders(q) {
                if st.is_dead(r) || out.iter().any(|o: &(u32, u32, u16)| o.0 == r) {
                    continue;
                }
                let Some((space, pos)) = self.puppets.get(&r).map(|p| (p.space, p.pos)).or_else(|| st.ref_place(r)) else { continue };
                if party.iter().any(|&(ps, pp)| ps == space && d2(pp, pos) <= NEAR) {
                    out.push((r, q, stage));
                }
            }
        }
        out
    }

    pub fn holds(&self, form: u32) -> bool {
        self.puppets.contains_key(&form)
    }

    /// (r655, the alias-walk hold) Held for an alias walk the server runs now: a game's claim of it is refused for that walk.
    pub fn walk_holds(&self, form: u32) -> bool {
        self.walk_held.contains(&form) && self.puppets.contains_key(&form)
    }

    /// (mq-run round 151) The NPCs a region's sim handed over to the story (simhost `handed_forms`), each step: the server's puppets
    /// wherever the story has them; any turns the step on.
    /// (mq-run round 299) The held flyers the server flies this step (flyers.rs `Held::flown`); (round 307) every flyer the server flies,
    /// with its pose (`flown_poses`): each is a puppet on every screen, streamed where its flight has it.
    /// (round 313) `held`: the ones Held flies (`Held::flown`), the only ones sent with `SK_FLOWN_STREAM=0`.
    pub fn set_flown(&mut self, flown: BTreeMap<u32, (u32, [f32; 3])>, held: &std::collections::BTreeSet<u32>) {
        self.flown = flown;
        self.flown_held = held.clone();
    }

    /// (r1009) `set_flown` from every flight's poses (`flown_poses` over `fly_states`), the bodies between two drivers set apart: they are
    /// held too, last and only until another driver takes them.
    pub fn set_flights(&mut self, mut flown: BTreeMap<u32, (u32, [f32; 3])>, held: &crate::flyers::Held) {
        self.between = flown.iter().filter(|(a, _)| held.between(**a)).map(|(&a, &p)| (a, p)).collect();
        self.between_down = self.between.keys().copied().filter(|&a| held.between_down(a)).collect();
        flown.retain(|a, _| !held.between(*a));
        self.set_flown(flown, &held.flown());
    }

    /// (r1009, SK_FLYER_OWNS_BODY) The flyers the server flies whose pose is sent, held here yet or not: a body its region gave up in the
    /// flights' pass is the story actors' at their next step, and no puppet list between the two may leave it out.
    pub fn sent_flights(&self) -> Vec<u32> {
        if !crate::flyers::flyer_owns_body_on() {
            return Vec::new();
        }
        self.flown.keys().copied().filter(|&f| self.sent(f)).collect()
    }

    /// (r1009) `holds`, but not a body held only between a flight and its next driver: a region may take that one.
    pub fn holds_firmly(&self, form: u32) -> bool {
        self.holds(form) && !self.between_held.contains(&form)
    }

    /// (r1009) The bodies held after their flight that another driver took just now (`taken`): let go before either streams again, so
    /// that one writer has each. The lines to log.
    pub fn let_go_between(&mut self, taken: &dyn Fn(u32) -> bool) -> Vec<String> {
        let gone: Vec<u32> = self.between_held.iter().copied().filter(|&f| taken(f)).collect();
        let mut log = Vec::new();
        for f in gone {
            self.between_held.remove(&f);
            self.between.remove(&f);
            if self.puppets.remove(&f).is_some() {
                self.released_total += 1;
                self.changed = true;
                log.push(format!("story actors: {f:08X} let go: the driver after its flight has it"));
            }
        }
        log
    }

    /// (r1009) The pose a flight gives `form` now: its flight's, or where its flight left it.
    fn flight_pose(&self, form: u32) -> Option<(u32, [f32; 3])> {
        self.flown.get(&form).or_else(|| self.between.get(&form).filter(|_| self.between_held.contains(&form))).copied()
    }

    /// (mq-run round 313) Whether the games are sent this held actor (the told list, the pose stream, the away places). Every puppet
    /// is, except, with `SK_FLOWN_STREAM=0`, a flyer another writer than Held flies (round 299's sending). A sending switch only: the
    /// server's body of the actor, and everything the server decides from it, is the same either way.
    pub fn sent(&self, form: u32) -> bool {
        self.flown_stream.unwrap_or_else(flown_stream) || !self.flown.contains_key(&form) || self.flown_held.contains(&form)
    }

    /// The held actors the games are sent (`sent`).
    pub fn sent_forms(&self) -> Vec<u32> {
        self.puppets.keys().copied().filter(|&f| self.sent(f)).collect()
    }

    pub fn set_handed(&mut self, forms: Vec<u32>) {
        self.on |= !forms.is_empty();
        self.handed = forms;
    }

    /// (r840, `SK_SEAT_HOLDS_BODY`) The seats the server holds now (main.rs `held_seats`), each step: their NPCs are the server's puppets
    /// near the party (`wanted`'s last clause). Not a player's own body (a quest alias's package seats the player too). Off: none.
    pub fn set_seated(&mut self, held: &BTreeMap<u32, u32>) {
        self.seated.clear();
        if self.seat_holds_body.unwrap_or_else(seat_holds_body) {
            self.seated.extend(held.iter().filter(|(&n, &s)| n != crate::papyrus::model::PLAYER_REF && s != 0).map(|(&n, &s)| (n, s)));
            self.on |= !self.seated.is_empty();
        }
    }

    /// (r850, `SK_SCENE_HOLDS_BODY`, default on; 0: off) The actors the server's scenes hold now (simhost `held_by_scenes`), each step.
    /// While one is held no region takes it (interiors.rs `drive`), so its body is a puppet here, whatever its quest's stage: before, the
    /// scopes alone decided (MQ101 from 240), and Helgen's villagers, its carts' soldiers and the headsman had no driver at all.
    pub fn set_scene_held(&mut self, held: &std::collections::BTreeSet<u32>) {
        self.scene_held.clear();
        if scene_holds_body_on() {
            self.scene_held.extend(held.iter().copied().filter(|&n| n != crate::papyrus::model::PLAYER_REF)); // (r850, 12-18)
            self.on |= !self.scene_held.is_empty();
        }
    }

    /// The restraint quests (`RESTRAINT_QUESTS`, server `--story-restraint`); any turns the step on even with no scope.
    pub fn set_restraint_quests(&mut self, quests: Vec<u32>) {
        self.on |= !quests.is_empty();
        self.restraint_quests = quests;
        self.keep_raised = !raised_let_go(); // (a Default-built StoryActors (no --story-actors) reads the switch here)
    }

    /// (r625) The restraints a restore found standing (`Story::restored_restraints`: a done stage's fragment restrained the actor and no
    /// later one let it go): held as the live SetRestrained would hold them. Nothing with no restraint quests. The log lines.
    pub fn restore_restraints(&mut self, actors: &[u32], now: f64) -> Vec<String> {
        if self.restraint_quests.is_empty() {
            return Vec::new();
        }
        let mut log = Vec::new();
        for &a in actors {
            if a != 0 && a != 0x14 && !self.restrained.contains_key(&a) {
                self.restrained.insert(a, now);
                self.raised.remove(&a);
                log.push(format!("story actors: {a:08X} restrained by the story (a restored stage's fragment: it still stands): the server's puppet while a restraint quest's alias holds it"));
            }
        }
        log
    }

    /// The story's engine commands as they go out (main.rs `story_outcome`, legreplay `outcome`): a restraint of an actor starts its
    /// hold, its end lets it go (`restraint_call`). Works with the scopes off (`on`); does nothing with no restraint quests.
    pub fn note_call(&mut self, native: &str, target: u32, args: &[crate::net::CmdArg], now: f64) -> Option<String> {
        let on = restraint_call(native, args)?;
        if target == 0 || target == 0x14 || self.restraint_quests.is_empty() {
            return None;
        }
        if on {
            (!self.restrained.contains_key(&target)).then(|| {
                self.restrained.insert(target, now);
                self.raised.remove(&target); // (restrained again: the hold is the restraint's once more)
                format!("story actors: {target:08X} restrained by the story: no game's AI runs it while so (the server's puppet while a restraint quest's alias holds it)")
            })
        } else {
            self.restrained.remove(&target).map(|_| {
                self.raised.insert(target);
                format!("story actors: {target:08X} let go of by the story (SetRestrained false): its hold ends")
            })
        }
    }

    /// A raised actor (`raised`) no scene's taking keeps (`raised_let_go`), unless it stays held as a turned dragon (`raised_held`, r742).
    fn raised_out(&self, form: u32) -> bool {
        self.raised.contains(&form) && !self.keep_raised && !self.raised_held.contains(&form)
    }

    /// The story holds `form` restrained (its commands then go to every game, not its owner alone: main.rs).
    pub fn story_restrained(&self, form: u32) -> bool {
        self.restrained.contains_key(&form)
    }

    /// A game's report of a stage that only these actors' own alias scripts set (story.rs `alias_event_setters`) is refused from every
    /// game, its owner's included, while the server holds each of them: no game ran that actor's events (round 82).
    pub fn refuses_alias_report(&self, actors: &[u32]) -> bool {
        !actors.is_empty() && actors.iter().all(|a| self.holds(*a))
    }

    /// A restrained actor's hold goes on: the story's restraint stands and a restraint quest's alias holds it.
    fn restraint_holds(&self, st: &Story, f: u32) -> bool {
        self.restrained.contains_key(&f) && self.restraint_quests.iter().any(|&q| st.alias_holders(q).iter().any(|h| h.1 == f))
    }

    pub fn forms(&self) -> Vec<u32> {
        self.puppets.keys().copied().collect()
    }

    /// Where every game is shown a held actor (`stream`): its puppet, or (r1158) short of it while it walks the rest of its walk.
    pub fn pose_of(&self, form: u32) -> Option<(u32, [f32; 3])> {
        self.puppets.get(&form).map(|p| (p.space, self.shown.get(&form).map_or(p.pos, |s| s.pos)))
    }

    /// (r1015) Which way a held actor's puppet faces (radians); None: not held.
    pub fn yaw_of(&self, form: u32) -> Option<f32> {
        self.puppets.get(&form).map(|p| self.shown.get(&form).map_or(p.yaw, |s| s.yaw))
    }

    /// The furniture a held actor's puppet is in, as the stream tells every game (`stream`'s furniture field; 0: none, or not held).
    pub fn furn_at(&self, form: u32) -> u32 {
        self.puppets.get(&form).map_or(0, |p| p.furn)
    }

    /// Every held actor where the server's body is (`pose_of` is what the games are shown): (form, space, position) (the story's trigger volumes test them, storytrig.rs `npc_pose`).
    pub fn bodies(&self) -> Vec<(u32, u32, [f32; 3])> {
        self.puppets.iter().map(|(&f, p)| (f, p.space, p.pos)).collect()
    }

    /// (build 420, `SK_SERVER_FOE_SKIPS_FLOWN`, default on; 0: off, as builds 414-419) The held actors the server's own detection may
    /// start a fight for (serverfoes.rs): `bodies` without the flyers the server flies now (`flown`). The server's fights have no
    /// flight: a flyer's fight is the server's only once it is down (fights.rs `story_combat`'s pending take, flyers.rs's landing),
    /// never by sight while it flies. r613 turned the server's detection on by default without this: MQ206 120's flying Alduin
    /// 0004424B was taken at once (`fights: 0004424B was placed 4656 above the ground (a flight placement; the server's fights have no
    /// flight): on the ground under it`, `starts its fight (the server's detection of #1 (serverfoes.rs))`), 500 s before
    /// Dragonrend grounds him at 180 (tests/mq206_vision.rs, red from builds 414-417 until this).
    pub fn foe_bodies(&self) -> Vec<(u32, u32, [f32; 3])> {
        let skip = self.foe_skips_flown.unwrap_or_else(foe_skips_flown);
        self.puppets.iter().filter(|(f, _)| !(skip && self.flight_pose(**f).is_some() && !self.between_down.contains(*f))).map(|(&f, p)| (f, p.space, p.pos)).collect()
    }

    /// The batches every game draws: per space, (form, position, yaw, flags, furniture) as simhost `encode_npc_batch` takes them.
    pub fn stream(&self) -> BTreeMap<u32, Vec<(u32, [f32; 3], f32, u8, u32)>> {
        let mut m: BTreeMap<u32, Vec<_>> = BTreeMap::new();
        for (&f, p) in self.puppets.iter().filter(|(f, _)| self.sent(**f)) {
            let (pos, yaw) = self.shown.get(&f).map_or((p.pos, p.yaw), |s| (s.pos, s.yaw)); // (r1158)
            m.entry(p.space).or_default().push((f, pos, yaw, 0u8, p.furn));
        }
        m
    }

    /// (r982) (actor, seat) for each ledger seat a scene walked its actor away from since the last call: the server's own `furn` fact of it is
    /// to be retracted (main.rs), or the ledger says "in the web" for ever while the puppet's stream says it stands.
    pub fn take_seats_left(&mut self) -> Vec<(u32, u32)> {
        std::mem::take(&mut self.seats_left)
    }

    /// (r1166) (its space, its row as `stream`'s) of each actor a scene's walk stood up less than `STANDS_AWAY_SECS` ago, still in that space: for
    /// the games in another one.
    pub fn stood_away(&self, now: f64) -> Vec<(u32, (u32, [f32; 3], f32, u8, u32))> {
        self.stood
            .iter()
            .filter(|(f, s)| now < s.2 && self.sent(**f))
            .filter_map(|(&f, s)| self.puppets.get(&f).filter(|p| p.space == s.1 && p.furn == 0).map(|p| (p.space, (f, p.pos, p.yaw, 0u8, 0u32))))
            .collect()
    }

    /// The held set changed (an actor taken or let go): true once per change.
    pub fn take_changed(&mut self) -> bool {
        if !std::mem::take(&mut self.changed) {
            return false;
        }
        let now = self.sent_forms();
        if now == self.told {
            return false;
        }
        self.told = now;
        true
    }

    /// The actors the scopes cover now (stage in range, an actor of a running quest's alias, alive, placed, within NEAR of a player in
    /// its space, not another driver's): (form, (quest, alias)), at most MAX.
    pub fn wanted(&self, st: &Story, w: &World) -> Vec<(u32, (u32, i32))> {
        let mut out: Vec<(u32, (u32, i32))> = Vec::new();
        let near = |space: u32, pos: [f32; 3]| w.party.iter().any(|&(ps, pp)| ps == space && d2(pp, pos) <= NEAR);
        // (round 113) a playing scene's cast first, wherever it is; then what a scene took and its quest still holds, near the party
        for (quest, alias, r) in self.cast(st) {
            if out.iter().any(|o| o.0 == r) || (w.taken)(r) || st.is_dead(r) || st.ref_place(r).is_none() && !self.puppets.contains_key(&r) {
                continue;
            }
            out.push((r, (quest, alias)));
            if out.len() >= max_held() {
                return out;
            }
        }
        // (round 307) a flyer the server flies (any writer), wherever it is: its flight is the one pose on every screen
        for &r in self.flown.keys() {
            if out.iter().any(|o| o.0 == r) || (w.taken)(r) || st.is_dead(r) {
                continue;
            }
            let holder = st.running_quests().into_iter().find_map(|q| st.alias_holders(q).into_iter().find(|h| h.1 == r).map(|h| (q, h.0))).unwrap_or((0, -1));
            out.push((r, holder));
            if out.len() >= max_held() {
                return out;
            }
        }
        // (round 151) what a region's sim handed over to the story, wherever it is
        for &r in &self.handed {
            if out.iter().any(|o| o.0 == r) || (w.taken)(r) || st.is_dead(r) || st.ref_place(r).is_none() {
                continue;
            }
            let holder = st.running_quests().into_iter().find_map(|q| st.alias_holders(q).into_iter().find(|h| h.1 == r).map(|h| (q, h.0))).unwrap_or((0, -1));
            out.push((r, holder));
            if out.len() >= max_held() {
                return out;
            }
        }
        for (&r, p) in &self.puppets {
            if out.iter().any(|o| o.0 == r) || !self.scene_kept(st, r) || (w.taken)(r) || st.is_dead(r) || !near(p.space, p.pos) {
                continue;
            }
            out.push((r, p.holder));
            if out.len() >= max_held() {
                return out;
            }
        }
        if !self.on {
            return out;
        }
        for q in scoped_quests(&self.scope, st) {
            for (alias, r) in st.alias_holders(q) {
                if out.iter().any(|o| o.0 == r) || (w.taken)(r) || st.is_dead(r) {
                    continue;
                }
                let Some((space, pos)) = self.puppets.get(&r).map(|p| (p.space, p.pos)).or_else(|| st.ref_place(r)) else { continue };
                if !near(space, pos) {
                    continue;
                }
                // (round 260) an actor the wide scope alone covers: the server's only when a puppet runs its package's procedure
                if self.wide_only(st, q) && !(w.runs)(r).is_none_or(|x| x.is_ok()) {
                    continue;
                }
                out.push((r, (q, alias)));
                if out.len() >= max_held() {
                    return out;
                }
            }
        }
        // (round 82) a restraint quest's alias actor the story holds restrained, near a player or not: it cannot move while so
        for &q in &self.restraint_quests {
            for (alias, r) in st.alias_holders(q) {
                if out.len() < max_held() && self.restrained.contains_key(&r) && !out.iter().any(|o| o.0 == r) && !(w.taken)(r) && !st.is_dead(r) {
                    out.push((r, (q, alias)));
                }
            }
        }
        // (r655, the alias-walk hold) an actor on an alias walk the server runs: the walk's body is the server's. (r659) Last, in the
        // room the other holds leave, and only where a game could claim it: its walk begins or ends within NEAR of a player in that
        // space (a game's loaded grid), or the rule already holds it for this walk (kept wherever the walk goes). r655's first cut took
        // every walker anywhere, before the scopes and the restraints: leg 14's restored campaign had 41 walkers across Skyrim at 1.2 s,
        // past MAX (32), so the trapped Odahviing (the restraint clause, last) was let go and taken again at the yoke by its seat.
        for &(r, from, dest, _) in w.alias_walks {
            if out.len() >= max_held() {
                break;
            }
            if out.iter().any(|o| o.0 == r) || (w.taken)(r) || st.is_dead(r) {
                continue;
            }
            let kept = self.walk_held.contains(&r) && self.puppets.contains_key(&r);
            if !(kept || near(from.0, from.1) || st.ref_place(dest).is_some_and(|(s, p)| near(s, p))) {
                continue;
            }
            let holder = st.running_quests().into_iter().find_map(|q| st.alias_holders(q).into_iter().find(|h| h.1 == r).map(|h| (q, h.0))).unwrap_or((0, -1));
            out.push((r, holder));
        }
        // (r1070, SK_HOLD_LOADED_CELLS) is a held actor there where a member's game may show it? As far as the regions' offer reaches
        let loaded = self.hold_loaded_cells.unwrap_or_else(hold_loaded_cells);
        let away = |space: u32, pos: [f32; 3]| {
            let inside = st.is_interior(space);
            let reach = if loaded { crate::interiors::offer_reach(w.party, space, pos, inside) } else { crate::interiors::alias_reach(w.party, space, pos, inside) };
            reach == crate::interiors::AliasReach::Away
        };
        // (r840, SK_SEAT_HOLDS_BODY) an NPC the server holds a seat for, where a game shows it (an interior loads whole; outside, within
        // NEAR). Last, in the room the other holds leave (MAX)
        for &r in self.seated.keys() {
            if out.len() >= max_held() {
                break;
            }
            if out.iter().any(|o| o.0 == r) || (w.taken)(r) || st.is_dead(r) {
                continue;
            }
            let kept = self.puppets.get(&r);
            let Some((space, pos)) = kept.map(|p| (p.space, p.pos)).or_else(|| st.ref_place(r)) else { continue };
            if away(space, pos) {
                // (SK_SEAT_HOLD_STEADY) one held already, its own place (the seat) out of reach: kept while the story's place for it is in
                // reach, which is the place it was taken by and would be taken by again at once (the same question both times)
                let by_story = kept.is_some() && self.seat_hold_steady.unwrap_or_else(seat_hold_steady) && st.ref_place(r).is_some_and(|(s, p)| !away(s, p));
                if !by_story {
                    continue;
                }
            }
            let holder = kept.map(|p| p.holder).or_else(|| st.running_quests().into_iter().find_map(|q| st.alias_holders(q).into_iter().find(|h| h.1 == r).map(|h| (q, h.0)))).unwrap_or((0, -1));
            out.push((r, holder));
        }
        // (r850, SK_SCENE_HOLDS_BODY) an alias actor a scene the server plays holds (no region takes it while so) and nobody above has
        for &r in &self.scene_held {
            if out.len() >= max_held() {
                break;
            }
            if out.iter().any(|o| o.0 == r) || (w.taken)(r) || st.is_dead(r) || !st.is_enabled(r) {
                continue;
            }
            let kept = self.puppets.get(&r);
            let Some((space, pos)) = kept.map(|p| (p.space, p.pos)).or_else(|| st.ref_place(r)) else { continue };
            if away(space, pos) {
                continue;
            }
            let Some(holder) = kept.map(|p| p.holder).or_else(|| st.running_quests().into_iter().find_map(|q| st.alias_holders(q).into_iter().find(|h| h.1 == r).map(|h| (q, h.0)))) else { continue };
            out.push((r, holder));
        }
        out
    }

    /// (r1190, SK_UNLOADED_BY_BODY) Where each held body on a scene's or an alias's walk is.
    pub fn walk_bodies(&self) -> BTreeMap<u32, (u32, [f32; 3])> {
        self.puppets.iter().filter(|(f, _)| self.scene_walkers.contains(f) || self.alias_walkers.contains(f)).map(|(&f, p)| (f, (p.space, p.pos))).collect()
    }

    /// One step at `now` (seconds): take the actors the scopes cover, let go the rest, and move each puppet toward where the story has
    /// it. Returns the log lines.
    pub fn update(&mut self, st: &Story, w: &World, now: f64) -> Vec<String> {
        let mut log = Vec::new();
        if !self.active() {
            return log;
        }
        let cast: Vec<u32> = self.cast(st).into_iter().map(|c| c.2).collect();
        let dt = self.last.map_or(0.0, |l| (now - l).clamp(0.0, 0.5)) as f32;
        self.last = Some(now);
        let mut want = self.wanted(st, w);
        // (r1009) last, what a flight left and nobody has: no rule above wants it, and no window without a driver
        self.between_held = self.between.keys().copied().filter(|&r| !want.iter().any(|o| o.0 == r) && !(w.taken)(r) && !st.is_dead(r)).collect();
        for &r in &self.between_held {
            let holder = st.running_quests().into_iter().find_map(|q| st.alias_holders(q).into_iter().find(|h| h.1 == r).map(|h| (q, h.0))).unwrap_or((0, -1));
            want.push((r, holder));
        }
        // (r655) the ones the alias-walk hold holds: on such a walk now and wanted (whichever clause wanted it first)
        self.walk_held = w.alias_walks.iter().map(|x| x.0).filter(|f| want.iter().any(|o| o.0 == *f)).collect();
        let wide_qs: Vec<u32> = scoped_quests(&self.scope, st).into_iter().filter(|&q| self.wide_only(st, q)).collect();
        let mut gone: Vec<u32> = Vec::new();
        for (&f, p) in self.puppets.iter_mut() {
            sk_sim::worklog::set_actor(f); // (bench tick-cost: a measure: whose search a span names)
            if want.iter().any(|x| x.0 == f) {
                p.unwanted = None;
                if cast.contains(&f) {
                    self.scene_taken.insert(f); // (a scope's actor a scene now takes too: it stays the server's after the scene)
                }
                continue;
            }
            // at once: another driver has it, it died, or no scope's alias holds it now; else after LET_GO_SECS
            let held = self.on && scoped_quests(&self.scope, st).into_iter().any(|q| st.alias_holders(q).iter().any(|h| h.1 == f) && !(wide_qs.contains(&q) && !(w.runs)(f).is_none_or(|x| x.is_ok())))
                && !p.restrained; // (a restraint's hold ends with the restraint: at once, no LET_GO_SECS)
            // (round 113) a scene's cast, or what a scene took while its quest holds it: let go only after LET_GO_SECS (far from the party)
            // (r742: `raised_out`'s test, inline for the borrow: a turned raised dragon in `raised_held` is kept)
            let held = held || self.seated.contains_key(&f) || self.handed.contains(&f) || self.flown.contains_key(&f) || cast.contains(&f) || (self.scene_taken.contains(&f) && !(self.raised.contains(&f) && !self.keep_raised && !self.raised_held.contains(&f)) && st.alias_holders(p.holder.0).iter().any(|h| h.1 == f));
            let since = *p.unwanted.get_or_insert(now);
            if (w.taken)(f) || st.is_dead(f) || !held || now - since >= LET_GO_SECS {
                gone.push(f);
            }
        }
        for f in gone {
            let p = self.puppets.remove(&f).unwrap();
            self.scene_taken.remove(&f);
            self.scene_walked.remove(&f); // (r821: a later hold starts from its driver's seat again)
            self.walked_refused.remove(&f);
            self.released_total += 1;
            self.changed = true;
            log.push(format!("story actors: {f:08X} let go ({:08X} alias {}: out of the scope, dead, far from the party or another driver's) at ({:.0}, {:.0}, {:.0}) in {:08X}", p.holder.0, p.holder.1, p.pos[0], p.pos[1], p.pos[2], p.space));
        }
        let scene_walks = st.scene_walks();
        for (f, holder) in want {
            if self.puppets.contains_key(&f) {
                // (held already, a scene took it first: the story's restraint still holds it, each pass, in the ledger's furniture)
                let restrained = self.restraint_holds(st, f);
                let p = self.puppets.get_mut(&f).unwrap();
                if restrained != p.restrained {
                    p.restrained = restrained;
                    p.furn = if restrained { (w.furn_of)(f) } else { 0 };
                    if p.furn != 0 {
                        if let Some((sp, pos)) = (w.reported)(f).or_else(|| st.ref_place(p.furn)) {
                            (p.space, p.pos) = (sp, pos); // (in the furniture, as a fresh hold starts it)
                        }
                    }
                    self.changed = true;
                    if restrained {
                        log.push(format!("story actors: {f:08X} held restrained in furniture {:08X} (the story's SetRestrained: no AI in any game until the story lets it go)", p.furn));
                    }
                }
                continue;
            }
            let Some(goal) = self.flight_pose(f).or_else(|| self.walk_goal(st, w.nav, f, &scene_walks, w.alias_walks)) else { continue };
            // (where its game had it, when that is near the story's place: the puppet starts where every screen saw it last)
            let start = (w.reported)(f).filter(|(s, p)| *s == goal.0 && d3(*p, goal.1) < SNAP).unwrap_or(goal);
            // (a restraint's hold: in the furniture the ledger has it in, there; a restrained actor with none is held where it is)
            let restrained = self.restraint_holds(st, f);
            let furn = if restrained { (w.furn_of)(f) } else { 0 };
            let start = match (restrained, furn) {
                (true, s) if s != 0 => (w.reported)(f).or_else(|| st.ref_place(s)).unwrap_or(start),
                _ => start,
            };
            if restrained {
                log.push(format!("story actors: {f:08X} held restrained in furniture {furn:08X} (the story's SetRestrained: no AI in any game until the story lets it go)"));
            }
            self.puppets.insert(f, Puppet { space: start.0, pos: start.1, yaw: 0.0, furn, restrained, route: Vec::new(), route_goal: start.1, route_at: f64::NEG_INFINITY, holder, unwanted: None });
            let by_scene = cast.contains(&f);
            if by_scene {
                self.scene_taken.insert(f);
            }
            self.taken_total += 1;
            self.changed = true;
            log.push(format!(
                "story actors: {f:08X} is the server's ({:08X} alias {}{}): a puppet on every screen at ({:.0}, {:.0}, {:.0}) in {:08X}{}",
                holder.0, holder.1, if by_scene { ", a scene the server plays takes it" } else if self.walk_held.contains(&f) { ", for the alias walk the server runs" } else if self.seated.contains_key(&f) { ", in the seat the server holds for it" } else { "" }, start.1[0], start.1[1], start.1[2], start.0,
                if start == goal { String::new() } else { format!(" (its game's last place, {:.0} units from the story's)", d3(start.1, goal.1)) }
            ));
        }
        let forms: Vec<u32> = self.puppets.keys().copied().collect();
        let placed = self.restrained_placed.unwrap_or_else(restrained_placed);
        // (r651) the scene package rule, the walk-end body and one seat per actor (each its switch)
        let pkg_seat = self.scene_package_seat.unwrap_or_else(scene_package_seat);
        let end_body = self.scene_walk_end_body.unwrap_or_else(scene_walk_end_body);
        let one_seat = self.one_seat_one_actor.unwrap_or_else(one_seat_one_actor);
        let on_scene_pkg: std::collections::BTreeSet<u32> = if pkg_seat { st.scene_package_actors() } else { Default::default() };
        let walkers_now: std::collections::BTreeSet<u32> = scene_walks.iter().map(|w| w.0).collect();
        let walk_ended: std::collections::BTreeSet<u32> = if end_body { self.scene_walkers.difference(&walkers_now).copied().collect() } else { Default::default() };
        // (r821) the held actors a scene walked: after the scene, the ledger's seat only where the story's place agrees
        let walked_seat = self.scene_walked_seat.unwrap_or_else(scene_walked_seat);
        if walked_seat {
            let held: Vec<u32> = walkers_now.iter().copied().filter(|f| self.puppets.contains_key(f)).collect();
            self.scene_walked.extend(held);
        }
        self.scene_walkers = walkers_now;
        let stands_away = self.stands_away.unwrap_or_else(stands_away);
        self.stood.retain(|f, s| self.puppets.contains_key(f) && (now < s.2 || self.scene_walkers.contains(f)));
        let alias_now: std::collections::BTreeSet<u32> = w.alias_walks.iter().map(|x| x.0).collect();
        let alias_ended: std::collections::BTreeSet<u32> = self.alias_walkers.difference(&alias_now).copied().collect();
        self.alias_walkers = alias_now;
        // (r1158) how the walks that ended went: (no navmesh route, where the walk was going): asked before `walk_goal` forgets them
        let ended_ways: BTreeMap<u32, (bool, Option<[f32; 3]>)> = walk_ended.iter().filter_map(|&f| self.walk_routes.get(&f).map(|r| (f, (r.pts.is_empty() && r.legs.is_empty(), r.pts.last().copied())))).collect();
        let end_walks = self.walk_end_walks.unwrap_or_else(walk_end_walks);
        let from_near = self.walk_from_near.unwrap_or_else(walk_from_near);
        let near_ends = self.walk_near_ends.unwrap_or_else(walk_near_ends);
        // (r1032, SK_SEAT_MARKERS) one MARKER, one actor: the story's book says who has one (`Story::seat_marker`); r651's rule is the off case
        let marked = st.seats.on;
        let one_seat = one_seat && !marked;
        self.seat_wants.clear();
        self.seat_off.clear();
        self.walk_lag.clear();
        let wait_keeps = self.walk_wait_keeps_route.unwrap_or_else(walk_wait_keeps_route);
        self.keeps_route.retain(|f| self.puppets.contains_key(f) && (self.scene_walkers.contains(f) || self.alias_walkers.contains(f)));
        // (one seat, one actor) each seat's puppet already in it, the first in form order
        let mut seat_holder: BTreeMap<u32, u32> = BTreeMap::new();
        if one_seat {
            for (&f, p) in &self.puppets {
                if p.furn != 0 {
                    seat_holder.entry(p.furn).or_insert(f);
                }
            }
        }
        for f in forms {
            sk_sim::worklog::set_actor(f); // (bench tick-cost: a measure)
            let by_flight = self.flight_pose(f).is_some();
            let Some(goal) = self.flight_pose(f).or_else(|| self.walk_goal(st, w.nav, f, &scene_walks, w.alias_walks)) else { continue };
            let interior = st.is_interior(goal.0);
            let p = self.puppets.get_mut(&f).unwrap();
            if p.restrained {
                // (restrained: no AI moves it in any game, so none here either; build 420, `restrained_placed`: the story still places
                // it, and the ledger's furniture is its furniture)
                if placed {
                    let led = (w.furn_of)(f);
                    let led = if seat_stands(st.ref_place(led).map(|x| x.0), goal.0) { led } else { 0 };
                    if led != p.furn {
                        p.furn = led;
                        if let Some((sp, at)) = st.ref_place(led).filter(|_| led != 0) {
                            (p.space, p.pos) = (sp, at);
                            p.route.clear();
                        }
                        self.changed = true;
                        log.push(match led {
                            0 => format!("story actors: {f:08X} restrained, out of its furniture (the ledger has it in none now): held where it is"),
                            _ => format!("story actors: {f:08X} restrained in furniture {led:08X} now (the ledger's, set after its hold began): held there at ({:.0}, {:.0}, {:.0}) in {:08X}", p.pos[0], p.pos[1], p.pos[2], p.space),
                        });
                    } else if p.furn == 0 && (p.space != goal.0 || d3(p.pos, goal.1) > SNAP) {
                        log.push(format!(
                            "story actors: {f:08X} restrained, placed {:.0} units on at ({:.0}, {:.0}, {:.0}) in {:08X} (a MoveTo: a restraint stops its AI, not the story's placement)",
                            if p.space == goal.0 { d3(p.pos, goal.1) } else { f32::INFINITY }, goal.1[0], goal.1[1], goal.1[2], goal.0
                        ));
                        (p.space, p.pos) = goal;
                        p.route.clear();
                        self.jumps += 1;
                        self.changed = true;
                    }
                }
                continue;
            }
            // (round 260, `SK_PUPPET_SEATS`) the seat the server holds for it (its package's Sit / Sleep, forcegreet's seat hold): in the
            // furniture on every screen, the NPC batch's furniture field (as a region NPC's sit is told); not on a walk
            // (r742) none for a raised dragon the server keeps after its scene (`raised_held`): the furniture the ledger has it in was its
            // restraint's (the mound the raise took it out of), and the kept puppet sat back in it once the scene's package let it go
            let seat = if puppet_seats() && !scene_walks.iter().chain(w.alias_walks).any(|x| x.0 == f) && !self.raised_held.contains(&f) { (w.furn_of)(f) } else { 0 };
            // (r1166) a scene's walk has him out of the ledger's seat, in its space: said once per seat and walk
            if stands_away && self.scene_walkers.contains(&f) {
                let led = (w.furn_of)(f);
                if let Some((sp, at)) = st.ref_place(led).filter(|x| led != 0 && x.0 == goal.0 && x.0 == p.space && self.stood.get(&f).map(|s| s.0) != Some(led)) {
                    self.stood.insert(f, (led, sp, now + STANDS_AWAY_SECS));
                    let unseen = !in_reach(w, interior, sp, at);
                    if unseen {
                        self.seats_left.push((f, led));
                    }
                    log.push(format!("story actors: {f:08X}: a scene walks it from its seat {led:08X}: the games in another space than {sp:08X} are told it stands{} (SK_STANDS_AWAY)", if unseen { ", the ledger too" } else { "" }));
                }
            }
            // (mq-run round 357) a seat in another space than the story has the actor in is a stale hold, not its seat: Hadvar's
            // ledger 000654E6 (Helgen's street, the sim's `furn` fact of the execution, never retracted once the story took him)
            // put his puppet back out on the street after every MoveTo in the keep, so no game had its guide past MQ101 300
            let seat = if seat_stands(st.ref_place(seat).map(|x| x.0), goal.0) { seat } else { 0 };
            // (r651, `scene_package_seat`) on a scene's package: the ledger's seat only where the story has the actor (its scene sat it)
            let seat = if seat != 0 && on_scene_pkg.contains(&f) && !seat_agrees(st.ref_place(seat), st.ref_place(f)) {
                if p.furn == seat {
                    log.push(format!("story actors: {f:08X} on a scene's package: the scene has it at ({:.0}, {:.0}, {:.0}), not in the ledger's seat {seat:08X}", goal.1[0], goal.1[1], goal.1[2]));
                }
                self.seat_off.insert(f);
                0
            } else {
                seat
            };
            // (r821, `scene_walked_seat`) after its scene too, for an actor a scene walked: the ledger's seat only where the story's
            // place for it agrees (Arvel 00039655, walked from his web 00046E90 to 0003CC04, was sat back in the web once the scene stopped)
            let seat = if seat != 0 && walked_seat && self.scene_walked.contains(&f) && !on_scene_pkg.contains(&f) && !seat_agrees(st.ref_place(seat), st.ref_place(f)) {
                if self.walked_refused.insert(f, seat) != Some(seat) {
                    self.seats_left.push((f, seat));
                    log.push(format!("story actors: {f:08X}: a scene walked it from its ledger seat {seat:08X}; the story has it at ({:.0}, {:.0}, {:.0}), not there: it stands (SK_SCENE_WALKED_SEAT)", goal.1[0], goal.1[1], goal.1[2]));
                }
                self.seat_off.insert(f);
                0
            } else {
                seat
            };
            // (r1032) it sits only on a marker of its own; with none it stands, and asks again after this pass (`settle_seats`)
            let seat = if marked && seat != 0 {
                self.seat_wants.insert(f, seat);
                if st.seats.book.seat_of(f).is_some_and(|s| s.0 == seat) { seat } else { 0 }
            } else {
                seat
            };
            // (r651, `one_seat_one_actor`) a seat another puppet holds is not this one's
            let seat = match seat_holder.get(&seat).copied() {
                Some(o) if one_seat && seat != 0 && o != f => {
                    if self.seat_refused.insert(f, seat) != Some(seat) {
                        log.push(format!("story actors: {f:08X} stands: the ledger's seat {seat:08X} is {o:08X}'s (one seat, one actor)"));
                    }
                    0
                }
                _ => seat,
            };
            if seat != 0 {
                self.seat_refused.remove(&f);
            }
            if one_seat {
                if p.furn != 0 && p.furn != seat && seat_holder.get(&p.furn) == Some(&f) {
                    seat_holder.remove(&p.furn);
                }
                if seat != 0 {
                    seat_holder.insert(seat, f);
                }
            }
            if seat != p.furn {
                p.furn = seat;
                if let Some((sp, sp_pos)) = st.ref_place(seat).filter(|_| seat != 0) {
                    (p.space, p.pos) = (sp, sp_pos);
                    p.route.clear();
                }
                self.changed = true;
                log.push(format!("story actors: {f:08X} {} (the seat the server holds)", if seat != 0 { format!("sits in {seat:08X}") } else { "stands up".into() }));
            }
            if p.furn != 0 {
                continue; // (seated: the furniture holds it)
            }
            // (r651, `scene_walk_end_body`) a scene walk the story ended this pass: the body is at its end now, as the story has it
            if walk_ended.contains(&f) && !by_flight && p.space == goal.0 && d3(p.pos, goal.1) > ARRIVE && d3(p.pos, goal.1) <= SNAP {
                // (r1158) the games are shown it walk the rest, where one may show it and the rest is short (`walk_end_walks`)
                let (at, yaw) = self.shown.get(&f).filter(|s| s.space == p.space).map_or((p.pos, p.yaw), |s| (s.pos, s.yaw));
                let rest = match end_walks {
                    true => walk_rest(w, interior, goal.0, at, goal.1, ended_ways.get(&f).copied(), near_ends),
                    false => Err(String::new()),
                };
                match rest {
                    Ok((route, len, pace)) => {
                        log.push(format!("story actors: {f:08X} at the end of its scene walk: walks the last {len:.0} units to ({:.0}, {:.0}, {:.0}) in the games ({:.1} s at {pace:.0} a second; the story has it there)", goal.1[0], goal.1[1], goal.1[2], len / pace));
                        self.shown.insert(f, Shown { space: goal.0, pos: at, yaw, pace, since: now, after: goal.1, route, route_goal: goal.1 });
                    }
                    Err(why) => {
                        log.push(format!("story actors: {f:08X} at the end of its scene walk: placed {:.0} units on at ({:.0}, {:.0}, {:.0}) (the walk's clock ended it{}{why})", d3(at, goal.1), goal.1[0], goal.1[1], goal.1[2], if why.is_empty() { "" } else { "; " }));
                        self.shown.remove(&f);
                    }
                }
                p.pos = goal.1;
                p.route.clear();
                continue;
            }
            // (round 299) a flyer the server flies: its pose is the flight's this frame (flyers.rs `Held`), facing the way it flies
            if by_flight {
                let (dx, dy) = (goal.1[0] - p.pos[0], goal.1[1] - p.pos[1]);
                if p.space == goal.0 && dx * dx + dy * dy > 1.0 {
                    p.yaw = dx.atan2(dy);
                }
                (p.space, p.pos) = goal;
                p.route.clear();
                continue;
            }
            if p.space != goal.0 || d3(p.pos, goal.1) > SNAP {
                let far = if p.space == goal.0 { d3(p.pos, goal.1) } else { f32::INFINITY };
                // (r1158) a walk's end is said as one however far (FD000194's 5,778 units at MQ104's tower read as a load door)
                if p.space == goal.0 && walk_ended.contains(&f) {
                    log.push(format!("story actors: {f:08X} at the end of its scene walk: placed {far:.0} units on at ({:.0}, {:.0}, {:.0}) (the walk's clock ended it; {})", goal.1[0], goal.1[1], goal.1[2], end_why(ended_ways.get(&f).copied(), goal.1).unwrap_or(if st.model().walk_trip { "the party's trip moved its walk on" } else { "too far to walk" })));
                } else {
                    let why = if p.space != goal.0 { "a load door or a MoveTo" }
                        else if alias_ended.contains(&f) { "the end of its alias walk, or a MoveTo that ended it" }
                        else if self.scene_walkers.contains(&f) || self.alias_walkers.contains(&f) { if st.model().walk_trip { "the party's trip moved its walk on" } else { "its walk's clock is that far ahead of its body" } }
                        else { "a load door or a MoveTo" };
                    // (r1158) whether anybody could see it
                    let seen = if in_reach(w, st.is_interior(p.space), p.space, p.pos) || in_reach(w, interior, goal.0, goal.1) { "" } else { "; no player where a game could show it" };
                    log.push(format!("story actors: {f:08X} jumps {far:.0} units to ({:.0}, {:.0}, {:.0}) in {:08X} ({why}{seen})", goal.1[0], goal.1[1], goal.1[2], goal.0));
                }
                p.space = goal.0;
                p.pos = goal.1;
                p.route.clear();
                self.jumps += 1;
                continue;
            }
            let dist = d3(p.pos, goal.1);
            if dist <= ARRIVE {
                p.route.clear();
                continue;
            }
            // (r1190, SK_WALK_WAIT_KEEPS_ROUTE) its walk's clock waits for it: one new route, kept until it has caught up
            let m = st.model();
            let waits = wait_keeps && {
                let ended = |ws: &[(u32, (u32, [f32; 3]), u32, f32)]| ws.iter().find(|x| x.0 == f).map(|x| x.3 >= 0.999);
                let ended = ended(&scene_walks).filter(|_| m.walk_arrives).or_else(|| ended(w.alias_walks).filter(|_| m.alias_walk_arrives));
                ended.is_some_and(|e| m.walk_waits(f, e).is_some())
            };
            let begins = waits && self.keeps_route.insert(f);
            if !waits && dist <= CAUGHT_UP {
                self.keeps_route.remove(&f);
            }
            let kept = !begins && self.keeps_route.contains(&f) && p.route.last().is_some_and(|l| d3(*l, goal.1) <= ROUTE_MOVED); // (else lost: its walk's point is elsewhere)
            if kept {
                if p.route.last().is_some_and(|l| d3(*l, goal.1) > ARRIVE) {
                    p.route.push(goal.1);
                }
                (p.route_at, p.route_goal) = (now, goal.1);
            } else if begins || p.route.is_empty() || d3(p.route_goal, goal.1) > ROUTE_MOVED || now - p.route_at >= ROUTE_SECS {
                p.route_at = now;
                p.route_goal = goal.1;
                let (world, cell) = if interior { (0, goal.0) } else { (goal.0, 0) };
                // (r1158) a scene's walker still off the navmesh: by the nearest triangle, not straight at its walk's point
                let near = |n: &Navmeshes| (from_near && cell == 0 && self.scene_walkers.contains(&f)).then(|| way_from_near(n, world, p.pos, goal.1)).flatten()
                    // (only on a walk that has an end off it: a body a step off the navmesh in the middle of any other walk may have a wall
                    // between it and the nearest place)
                    .or_else(|| (near_ends && self.scene_walkers.contains(&f) && self.walk_routes.get(&f).is_some_and(|r| r.near)).then(|| way_near_ends(n, world, cell, p.pos, goal.1)).flatten());
                p.route = match w.nav.and_then(|n| n.route(world, cell, p.pos, goal.1, 64.0, 4000).or_else(|| near(n))) {
                    Some(r) if r.len() > 1 => r.into_iter().skip(1).collect(),
                    _ => {
                        self.off_mesh += 1;
                        vec![goal.1]
                    }
                };
                // (the route's end is on the navmesh; the goal itself may stand off it: the last leg goes to the goal)
                if p.route.last().is_some_and(|l| d3(*l, goal.1) > ARRIVE) {
                    p.route.push(goal.1);
                }
            }
            let speed = (dist * CATCH_UP).clamp(LEAST, TOP);
            walk_along(&mut p.pos, &mut p.yaw, &mut p.route, speed * dt);
            // (r1158, SK_WALK_ARRIVES) its walk waits for it: on a route, where a member's game may show it
            let routed = self.walk_routes.get(&f).is_some_and(|r| !r.pts.is_empty() || !r.legs.is_empty());
            if routed && (self.scene_walkers.contains(&f) || self.alias_walkers.contains(&f)) && (in_reach(w, interior, p.space, p.pos) || in_reach(w, interior, p.space, goal.1)) {
                self.walk_lag.insert(f, d3(p.pos, goal.1));
            }
        }
        self.show_rests(st, w, now, dt, &mut log);
        log.append(&mut self.near_notes);
        log
    }

    /// (r1158) Each shown body on toward its server's one, `pace` units a second faster than that one moves on; there, or no longer to be
    /// shown so (seated, held, flown, in another space, out of every game's reach, `SHOWN_SECS` over): the games have the server's body again.
    fn show_rests(&mut self, st: &Story, w: &World, now: f64, dt: f32, log: &mut Vec<String>) {
        let forms: Vec<u32> = self.shown.keys().copied().collect();
        for f in forms {
            let mut s = self.shown.remove(&f).unwrap();
            let Some(p) = self.puppets.get(&f) else { continue };
            if s.space != p.space || p.furn != 0 || p.restrained || self.flight_pose(f).is_some() || d3(s.pos, p.pos) > SNAP {
                continue;
            }
            let interior = st.is_interior(p.space);
            if !in_reach(w, interior, p.space, s.pos) && !in_reach(w, interior, p.space, p.pos) {
                continue;
            }
            if now - s.since > SHOWN_SECS {
                log.push(format!("story actors: {f:08X} after its scene walk: placed {:.0} units on at ({:.0}, {:.0}, {:.0}) (it moved on before the games had it there)", d3(s.pos, p.pos), p.pos[0], p.pos[1], p.pos[2]));
                continue;
            }
            if s.since < now {
                let went = if dt > 0.0 { d3(s.after, p.pos) / dt } else { 0.0 };
                if s.route.is_empty() || d3(s.route_goal, p.pos) > ROUTE_MOVED {
                    let (world, cell) = if interior { (0, p.space) } else { (p.space, 0) };
                    s.route = w.nav.and_then(|n| n.route(world, cell, s.pos, p.pos, 64.0, 4000)).filter(|r| r.len() > 1).map(|r| r.into_iter().skip(1).collect()).unwrap_or_default();
                    s.route.push(p.pos);
                    s.route_goal = p.pos;
                }
                walk_along(&mut s.pos, &mut s.yaw, &mut s.route, (s.pace + went).min(SHOWN_TOP.max(s.pace)) * dt);
            }
            s.after = p.pos;
            if d3(s.pos, p.pos) > ARRIVE {
                self.shown.insert(f, s);
            }
        }
    }

    pub fn summary(&self) -> String {
        format!(
            "story actors: {} held now [{}]; {} taken, {} let go, {} jumps, {} routes off the navmesh",
            self.puppets.len(),
            self.puppets.keys().take(12).map(|f| format!("{f:08X}")).collect::<Vec<_>>().join(" "),
            self.taken_total,
            self.released_total,
            self.jumps,
            self.off_mesh
        )
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn a_story_ref_the_fight_drives_is_the_fights_not_a_puppet() {
        let spawns = BTreeMap::from([(0xFE00_0001u32, 0xFD00_0006u32), (0xFE00_0002, 0xFD00_0007)]);
        let fought = super::fought_refs(&spawns, &|n| n == 0xFE00_0001);
        assert_eq!(fought.into_iter().collect::<Vec<_>>(), vec![0xFD00_0006], "only the reference whose body the fight drives now");
        assert!(super::fought_refs(&spawns, &|_| false).is_empty(), "a fight that let go: the story's again");
    }

    /// (mq-run round 258) `*:FROM` is every running quest from that stage (`SK_STORY_ACTORS_WIDE=1` adds `*:0` to the default); a named
    /// quest covers only itself.
    #[test]
    fn round258_a_star_scope_covers_every_running_quest() {
        let (s, bad) = parse_scope("MQ101:240,*:0,000E66FC:0", |q| (q == "MQ101").then_some(0x3372B));
        assert!(bad.is_empty(), "{bad:?}");
        assert_eq!(s[1], Scope { quest: ANY, from: 0, to: u16::MAX });
        assert!(s[1].covers(0x1234, 0) && s[1].covers(0xE66FC, 10));
        assert!(s[0].covers(0x3372B, 240) && !s[0].covers(0x3372B, 230) && !s[0].covers(0x1234, 300));
        let (_, bad) = parse_scope("00000000:0", |_| None);
        assert_eq!(bad, vec!["00000000:0".to_string()], "a form id 0 is not a quest (only `*` is every quest)");
    }

    /// (r651) A ledger seat is where a scene has its actor only when the story's place for the actor is on it: High Hrothgar's
    /// 001094F7 (-157, -1701) is not Arngeir's mark 000C4384 (-143, -1456) of MQ105OutroScene; a SitTarget's arrival is.
    #[test]
    fn r651_a_seat_agrees_with_the_scene_only_where_the_story_has_the_actor() {
        const HH: u32 = 0x0008_7764;
        let seat = Some((HH, [-156.9, -1701.1, -989.7]));
        assert!(!seat_agrees(seat, Some((HH, [-142.7, -1456.0, -992.0]))), "on his mark, 245 from the seat: not in it");
        assert!(seat_agrees(seat, Some((HH, [-156.9, -1701.1, -989.7]))), "the scene sat him there (Model::arrive on the seat)");
        assert!(!seat_agrees(seat, Some((0x3C, [-156.9, -1701.1, -989.7]))), "another space");
        assert!(!seat_agrees(seat, None), "an actor the story does not place");
        assert!(seat_agrees(None, Some((HH, [0.0; 3]))), "a seat the catalogue does not place (as seat_stands)");
    }

    #[test]
    fn away_places_go_to_the_games_in_another_space_only() {
        use super::away_places_payload as pay;
        const INN: u32 = 0x000133C6;
        const TAMRIEL: u32 = 0x0000003C;
        let places = [(0x13485, INN, [-693.4, 800.6, 0.0]), (0x13478, INN, [10.0, 20.0, 30.0]), (0x2BF9F, TAMRIEL, [142654.0, 2601.0, -9896.0])];
        // a game at Kynesgrove (Tamriel) is told the inn's two, not the one in its own space (that one has the batch)
        assert_eq!(pay(TAMRIEL, &places).as_deref(), Some("00013485:000133C6:-693:801:0 00013478:000133C6:10:20:30"));
        // a game in the inn is told the exterior one
        assert_eq!(pay(INN, &places).as_deref(), Some("0002BF9F:0000003C:142654:2601:-9896"));
        // a game whose space is not known yet, or with nothing elsewhere: none
        assert_eq!(pay(0, &places), None);
        assert_eq!(pay(INN, &places[..2]), None);
        // a form two drivers list is told by the first (the sim's before the story actors', main.rs), even when that one is in our space
        let dup = [(0x13485, INN, [1.0, 2.0, 3.0]), (0x13485, TAMRIEL, [4.0, 5.0, 6.0])];
        assert_eq!(pay(TAMRIEL, &dup).as_deref(), Some("00013485:000133C6:1:2:3"));
        assert_eq!(pay(INN, &dup), None);
    }

    use super::*;

    #[test]
    fn a_scope_reads_quest_and_stages() {
        let ids = |s: &str| (s == "MQ101").then_some(0x3372B);
        let (s, bad) = parse_scope("MQ101:240, 0003372C:10-20, junk, MQ999:5", ids);
        assert_eq!(s, vec![Scope { quest: 0x3372B, from: 240, to: u16::MAX }, Scope { quest: 0x3372C, from: 10, to: 20 }]);
        assert_eq!(bad, vec!["junk".to_string(), "MQ999:5".to_string()]);
    }

    /// (mq-run round 256) the default scope holds Riften's gate guards; `SK_GATE_GUARDS_PUPPET=0` leaves them to the games. Real
    /// catalogue: DialogueRiftenGateGuards at 10 (leg 08's), the party at the north gate: the north guard 000E66FB is the server's
    /// puppet, standing where the story has him (near his post 000E66F3, not 2600 away), so every game shows him there and the Talk
    /// reach measures him there (talk.rs reach_of). Old code (MQ101:240 alone): no server path held him.
    #[test]
    fn round256_rifts_gate_guards_are_the_servers_puppets() {
        std::env::set_var("SK_GATE_GUARDS_PUPPET", "0");
        let off = default_scope();
        std::env::remove_var("SK_GATE_GUARDS_PUPPET");
        assert_eq!(off, DEFAULT_SCOPE, "off: MQ101's stretch alone");
        let on = default_scope();
        let (s, bad) = parse_scope(&on, |s| (s == "MQ101").then_some(0x3372B));
        assert!(bad.is_empty(), "{bad:?}");
        assert!(s.contains(&Scope { quest: 0x000E_66FC, from: 0, to: u16::MAX }), "the gate guards' quest from its start: {s:?}");
        let Some(dir) = std::env::var("SK_CATALOG").ok() else { return };
        let Ok(mut st) = Story::load(std::path::Path::new(&dir)) else { return };
        const DRGG: u32 = 0x000E_66FC;
        const NORTH: u32 = 0x000E_66FB;
        const SEAT: u32 = 0x000E_66F3;
        st.set_stage(DRGG, 10, 1.0);
        let (space, seat) = st.ref_place(SEAT).expect("the north guard's seat is placed");
        let party = vec![(space, [seat[0] - 40.0, seat[1] + 20.0, seat[2]])];
        let no = |_: u32| false;
        let none = |_: u32| None;
        let w = World { party: &party, taken: &no, reported: &none, alias_walks: &[], nav: None, furn_of: &|_| 0, runs: &|_| None };
        let mut old = StoryActors::new(true, parse_scope(DEFAULT_SCOPE, |s| (s == "MQ101").then_some(0x3372B)).0);
        old.update(&st, &w, 0.0);
        assert!(!old.holds(NORTH), "the old scope: the games' engines run him");
        let mut a = StoryActors::new(true, s);
        let log = a.update(&st, &w, 0.0);
        assert!(a.holds(NORTH), "the north gate guard is the server's puppet: {log:?} (aliases {:?})", st.alias_actors().iter().filter(|x| x.0 == NORTH).collect::<Vec<_>>());
        let (ps, p) = a.pose_of(NORTH).expect("a place");
        assert_eq!(ps, space, "in Tamriel");
        let d = ((p[0] - seat[0]).powi(2) + (p[1] - seat[1]).powi(2)).sqrt();
        assert!(d < 500.0, "at his post on every screen ({d:.0} from the seat 000E66F3), within a Talk's reach of the party");
    }

    /// (r647) A ForceGreet is a puppet's only with its seat held (the ForceGreetFromSitting tree's Sit; the server greets); the
    /// switch off: never, as before.
    #[test]
    fn r647_a_forcegreet_with_its_seat_held_is_a_puppets() {
        let fg = Ok::<String, String>("ForceGreet".into());
        set_puppet_greet_seats(Some(true));
        let (held, free) = (puppet_runs(&fg, true), puppet_runs(&fg, false));
        set_puppet_greet_seats(Some(false));
        let off = puppet_runs(&fg, true);
        set_puppet_greet_seats(None);
        assert!(held.is_ok(), "seat held: the server's puppet");
        assert!(free.unwrap_err().contains("ForceGreet"), "no seat held: its game's, the procedure named");
        assert!(off.unwrap_err().contains("ForceGreet"), "off: its game's, as before");
    }

    /// (mq-run round 260) What a puppet runs: Travel, Escort, Wait, a held seat's Sit / Sleep; not Sandbox, Follow, Patrol, UseIdleMarker,
    /// nor an undecidable package.
    #[test]
    fn round260_a_puppet_runs_only_the_procedures_it_has() {
        let ok = |p: &str| Ok::<String, String>(p.into());
        for p in ["Travel", "Escort", "Wait"] {
            assert!(puppet_runs(&ok(p), false).is_ok(), "{p}");
        }
        assert!(puppet_runs(&ok("Sit"), true).is_ok() && puppet_runs(&ok("Sleep"), true).is_ok(), "a held seat");
        assert!(puppet_runs(&ok("Sit"), false).unwrap_err().contains("no seat"), "no seat held: not a puppet's");
        for p in ["Sandbox", "Follow", "Patrol", "UseIdleMarker", "Eat"] {
            assert!(puppet_runs(&ok(p), true).unwrap_err().contains(p), "{p} is named as the missing capability");
        }
        assert!(puppet_runs(&Err("GetInFaction".into()), false).unwrap_err().contains("cannot be decided"));
    }

    #[test]
    fn round264_the_world_index_is_built_once_and_the_story_facts_are_handed_over() {
        let Some(dir) = std::env::var("SK_CATALOG").ok() else { return };
        let Ok(mut st) = Story::load(std::path::Path::new(&dir)) else { return };
        const DRGG: u32 = 0x000E_66FC;
        const NORTH: u32 = 0x000E_66FB;
        st.set_stage(DRGG, 10, 1.0);
        let read = |n: &str| std::fs::read_to_string(std::path::Path::new(&dir).join(n)).ok().map(std::rc::Rc::new);
        let actors: Vec<u32> = st.alias_actors().into_iter().map(|a| a.0).collect();
        assert!(actors.len() >= 2, "DRGG's aliases hold actors");
        // the index (default): one world.txt pass whatever actors come, round 260's rebuild: one per new set
        let mut procs = Procedures::new(read("packages.txt"), read("world.txt"));
        for &a in &actors {
            procs.of(&st, a, DRGG, 10);
        }
        assert_eq!(procs.builds, 1, "one index for every actor");
        let p = procs.cached(NORTH).cloned().expect("asked");
        assert!(p.is_ok(), "the north guard's procedure decided from the data: {p:?}");
        // the story's facts reach the conditions: GetStageDone reads the story's done set (DRGG 10 set above)
        let r = procs.region.as_ref().expect("built");
        assert!(r.world_data_ref().stages_done.as_ref().is_some_and(|d| d.get(&DRGG).is_some_and(|s| s.contains(&10))), "the done stages handed over");
        assert!(r.world_data_ref().vm_vars.is_some(), "the script variables handed over");
        std::env::set_var("SK_PROC_INDEX", "0");
        let mut old = Procedures::new(read("packages.txt"), read("world.txt"));
        old.of(&st, actors[0], DRGG, 10);
        let p_old = old.of(&st, NORTH, DRGG, 10);
        std::env::remove_var("SK_PROC_INDEX");
        assert!(old.builds >= 1 && p_old.is_some(), "off: round 260's per-set build");
    }

    /// (round 527) Real catalogue: an alias actor whose package the server can decide is decided at its FIRST hand-over decision.
    /// Before, the hand-over read only `cached`, filled by the census (replay) or the wide scope (live) after the decision, so at first
    /// sight it was "its procedure not asked yet" and a game's engine ran it for that pass (live: every pass, for an alias actor the
    /// wide scope does not take).
    #[test]
    fn round527_a_decidable_alias_actor_is_decided_at_first_sight() {
        let Some(dir) = std::env::var("SK_CATALOG").ok() else { return };
        let Ok(mut st) = Story::load(std::path::Path::new(&dir)) else { return };
        const DRGG: u32 = 0x000E_66FC;
        const NORTH: u32 = 0x000E_66FB;
        st.set_stage(DRGG, 10, 1.0);
        let read = |n: &str| std::fs::read_to_string(std::path::Path::new(&dir).join(n)).ok().map(std::rc::Rc::new);
        let mut procs = Procedures::new(read("packages.txt"), read("world.txt"));
        assert!(procs.cached(NORTH).is_none(), "first sight: nothing asked before");
        let p = procs.for_handover(&st, NORTH);
        assert!(p.is_ok(), "decided at the first hand-over decision, not 'not asked yet': {p:?}");
        assert_eq!(procs.cached(NORTH).cloned(), Some(p), "and cached for the census and the wide scope");
        // an actor no running quest's alias holds is not decided here (the resident offers decide those)
        assert!(procs.for_handover(&st, 0x0000_0014).is_err());
    }

    /// (mq-run round 260) Real catalogue: Riften's north gate guard under the wide scope alone (`*:0`): the server's only where a puppet
    /// runs his package's procedure (`runs`); `SK_STORY_ACTORS_CAPABLE=0` takes him whatever it is (round 258). With his seat held he is
    /// shown in it (the NPC batch's furniture field); `SK_PUPPET_SEATS=0`: standing. His procedure from the data (`Procedures`).
    #[test]
    fn round260_the_wide_scope_takes_an_actor_by_its_procedure_and_seats_it() {
        let Some(dir) = std::env::var("SK_CATALOG").ok() else { return };
        let Ok(mut st) = Story::load(std::path::Path::new(&dir)) else { return };
        const DRGG: u32 = 0x000E_66FC;
        const NORTH: u32 = 0x000E_66FB;
        const SEAT: u32 = 0x000E_66F3;
        st.set_stage(DRGG, 10, 1.0);
        let (space, seat) = st.ref_place(SEAT).expect("the north guard's seat is placed");
        let party = vec![(space, [seat[0] - 40.0, seat[1] + 20.0, seat[2]])];
        let (no, none) = (|_: u32| false, |_: u32| None);
        let wide = || StoryActors::new(true, parse_scope("*:0", |_| None).0);
        let sandbox = |_: u32| Some(puppet_runs(&Ok("Sandbox".into()), false));
        let w = World { party: &party, taken: &no, reported: &none, alias_walks: &[], nav: None, furn_of: &|_| 0, runs: &sandbox };
        let mut a = wide();
        a.update(&st, &w, 0.0);
        assert!(!a.holds(NORTH), "a procedure no puppet runs: his games' engines' (the census names it)");
        assert!(a.wide_candidates(&st, &party).iter().any(|c| c.0 == NORTH), "a wide candidate all the same");
        std::env::set_var("SK_STORY_ACTORS_CAPABLE", "0");
        let mut off = wide();
        off.update(&st, &w, 0.0);
        std::env::remove_var("SK_STORY_ACTORS_CAPABLE");
        assert!(off.holds(NORTH), "the rule off: the wide scope takes him (round 258)");
        let sit = |_: u32| Some(puppet_runs(&Ok("Sit".into()), true));
        let held = |f: u32| if f == NORTH { SEAT } else { 0 };
        let w = World { party: &party, taken: &no, reported: &none, alias_walks: &[], nav: None, furn_of: &held, runs: &sit };
        let mut a = wide();
        a.update(&st, &w, 0.0);
        st.settle_seats(&a.seat_wants, &a.seat_off); // (r1032: as main.rs after each pass: his marker of the seat)
        let log = a.update(&st, &w, 0.1);
        assert!(a.holds(NORTH), "Sit with his seat held: the server's puppet");
        assert_eq!(a.puppets[&NORTH].furn, SEAT, "shown in the seat the server holds: {log:?}");
        assert_eq!(a.pose_of(NORTH).unwrap().1, seat, "at the seat");
        // (round 357) a seat held in another space (leg 0's stale hold: Hadvar in Helgen Keep, his ledger 000654E6 out on the street;
        // here the guard on Riften's street and a chair in the keep, 0001C050): not sat in, and the puppet stays where the story has it
        const LEDGER: u32 = 0x0001_C050;
        let (ledger_space, _) = st.ref_place(LEDGER).expect("the keep's chair is placed");
        assert_ne!(ledger_space, space);
        assert!(!seat_stands(Some(ledger_space), space) && seat_stands(Some(space), space) && seat_stands(None, space));
        let stale = |f: u32| if f == NORTH { LEDGER } else { 0 };
        let w2 = World { party: &party, taken: &no, reported: &none, alias_walks: &[], nav: None, furn_of: &stale, runs: &sit };
        let mut a = wide();
        a.update(&st, &w2, 0.0);
        let log = a.update(&st, &w2, 0.1);
        assert!(a.holds(NORTH));
        assert_eq!(a.puppets[&NORTH].furn, 0, "a seat in another space is not his seat: {log:?}");
        assert_eq!(a.pose_of(NORTH).unwrap().0, space, "he stays in the story's space, not in the keep");
        std::env::set_var("SK_PUPPET_SEATS", "0");
        let mut a = wide();
        a.update(&st, &w, 0.0);
        a.update(&st, &w, 0.1);
        std::env::remove_var("SK_PUPPET_SEATS");
        assert_eq!(a.puppets[&NORTH].furn, 0, "seats off: standing at his place");
        // his package's procedure from the data (the server's selection over his alias stack and own list)
        let read = |n: &str| std::fs::read_to_string(std::path::Path::new(&dir).join(n)).ok().map(std::rc::Rc::new);
        let mut procs = Procedures::new(read("packages.txt"), read("world.txt"));
        let p = procs.of(&st, NORTH, DRGG, 10).expect("package data");
        println!("round 260: 000E66FB at DialogueRiftenGateGuards 10: {p:?}");
        assert!(p.is_ok(), "decided from the data: {p:?}");
    }

    /// Real catalogue (SK_CATALOG): MQ101 at 240 on Hadvar's path, the party beside Hadvar: he is the server's (a puppet on every
    /// screen), walks to where the story moves him at the catch-up pace and arrives; another driver's actor is never taken; far from
    /// the party (or taken by a fight) he is let go. Old code: no server path held an alias actor (the host's engine ran him).
    #[test]
    fn mq101_hadvar_is_the_servers_puppet_in_the_keep_stretch() {
        let Some(dir) = std::env::var("SK_CATALOG").ok() else { return };
        let Ok(mut st) = Story::load(std::path::Path::new(&dir)) else { return };
        const MQ101: u32 = 0x0003_372B;
        const HADVAR: u32 = 0x0002_BFA2;
        st.set_stage(MQ101, 10, 1.0);
        let mut a = StoryActors::new(true, parse_scope(DEFAULT_SCOPE, |s| (s == "MQ101").then_some(MQ101)).0);
        let (space, at) = st.ref_place(HADVAR).expect("Hadvar is placed");
        let party = vec![(space, [at[0] + 300.0, at[1], at[2]])];
        let no = |_: u32| false;
        let none = |_: u32| None;
        let w = World { party: &party, taken: &no, reported: &none, alias_walks: &[], nav: None, furn_of: &|_| 0, runs: &|_| None };
        a.update(&st, &w, 0.0);
        assert!(!a.holds(HADVAR), "MQ101 10 is before the scope (240): the games' engines still run him (stage {:?})", st.stage_of(MQ101));
        st.set_stage(MQ101, 210, 3.0); // (Hadvar's path: its fragments go on to 250)
        let log = a.update(&st, &w, 0.1);
        assert!(a.holds(HADVAR), "in the scope Hadvar is the server's (stage {:?}): {log:?}", st.stage_of(MQ101));
        assert!(a.take_changed(), "every game is told the new puppet list");
        assert!(!a.take_changed(), "once");
        assert!(a.stream().values().flatten().any(|n| n.0 == HADVAR), "his place is streamed");
        // the story moves him 600 units on (a walk's end, a MoveTo): the puppet walks there, it does not jump
        let (gs, gp) = st.ref_place(HADVAR).unwrap();
        let goal = [gp[0] + 600.0, gp[1], gp[2]];
        assert!(st.model_mut().place_in(HADVAR, gs, goal));
        let before = a.pose_of(HADVAR).unwrap().1;
        a.update(&st, &w, 0.2);
        let one = a.pose_of(HADVAR).unwrap().1;
        assert!(d3(one, before) > 0.0 && d3(one, before) <= TOP * 0.1 + 0.01, "one step at most the top speed: {before:?} -> {one:?}");
        for k in 3..80 {
            a.update(&st, &w, k as f64 * 0.1);
        }
        assert!(d3(a.pose_of(HADVAR).unwrap().1, goal) <= ARRIVE + 0.01, "he arrived: {:?} vs {goal:?}", a.pose_of(HADVAR));
        assert_eq!(a.jumps, 0);
        // a fight takes him: let go at once
        let fight = |f: u32| f == HADVAR;
        let w2 = World { party: &party, taken: &fight, reported: &none, alias_walks: &[], nav: None, furn_of: &|_| 0, runs: &|_| None };
        a.update(&st, &w2, 9.0);
        assert!(!a.holds(HADVAR) && a.take_changed(), "another driver's actor is let go and the games told");
        // far from the party: not held
        let far = vec![(space, [at[0] + 50_000.0, at[1], at[2]])];
        let w3 = World { party: &far, taken: &no, reported: &none, alias_walks: &[], nav: None, furn_of: &|_| 0, runs: &|_| None };
        a.update(&st, &w, 9.5);
        assert!(a.holds(HADVAR), "taken again beside the party");
        a.update(&st, &w3, 10.0);
        assert!(a.holds(HADVAR), "a party member away for a moment (a load door): still held");
        a.update(&st, &w3, 10.0 + LET_GO_SECS);
        assert!(!a.holds(HADVAR), "away LET_GO_SECS: let go");
    }

    /// (mq-run round 307, round 302's gap) Every flyer the server flies is a puppet streamed at its flight's pose, whichever writer flies
    /// it: a Patrol's pose from its flight, Aloft's / a scene flight grab's / Held's from the story's place. Real catalogue (SK_CATALOG):
    /// Odahviing 00045921 (MQ301's trap) far from any party member, no scope and no scene rule: held, streamed at each frame's pose (no
    /// navmesh walk, no jump), and let go once no writer flies him. Old code: only Held's flyers were `flown`; a scene flight's Odahviing
    /// was never held unless the scene cast him, and then walked on the navmesh toward his flight.
    #[test]
    fn round307_every_flyer_the_server_flies_is_streamed_at_its_flight_pose() {
        use crate::flyers::FlyState;
        const FLY: f32 = crate::flyers::FLY_SPEED;
        // the writers: a Patrol (1), Aloft (2), a scene's flight grab (3), Held (4), a flyer with no place (5)
        let states: BTreeMap<u32, FlyState> = (1..=5).map(|a| (a, FlyState { state: 2, target: None })).collect();
        let held = std::collections::BTreeSet::from([4u32]);
        let patrol = [(1u32, 0x3Cu32, [10.0f32, 20.0, 3000.0])];
        let place = |a: u32| (a != 5).then_some((0x3Cu32, [a as f32 * 100.0, 0.0, 2000.0]));
        let poses = flown_poses(&states, &held, &patrol, place);
        assert_eq!(poses.keys().copied().collect::<Vec<_>>(), vec![1, 2, 3, 4], "every writer's flyer with a pose");
        assert_eq!(poses[&1], (0x3C, [10.0, 20.0, 3000.0]), "a Patrol's pose is its flight's");
        assert_eq!(poses[&2], (0x3C, [200.0, 0.0, 2000.0]), "the others' is the story's place (Model::fly_to)");
        let Some(dir) = std::env::var("SK_CATALOG").ok() else { return };
        let Ok(st) = Story::load(std::path::Path::new(&dir)) else { return };
        const ODAHVIING: u32 = 0x0004_5921;
        let mut a = StoryActors::new(false, Vec::new());
        assert!(!a.active(), "no scope, no scene rule, nothing flown: no work");
        let party = vec![(0x3Cu32, [0.0f32, 0.0, 0.0])]; // (far from him: a flight is held wherever it is)
        let no = |_: u32| false;
        let none = |_: u32| None;
        let w = World { party: &party, taken: &no, reported: &none, alias_walks: &[], nav: None, furn_of: &|_| 0, runs: &|_| None };
        let mut at = [29000.0f32, 3000.0, 2500.0];
        for k in 0..45 {
            a.set_flown(BTreeMap::from([(ODAHVIING, (0x3C, at))]), &Default::default());
            let log = a.update(&st, &w, k as f64 / 15.0);
            assert!(a.holds(ODAHVIING), "frame {k}: the server's flight holds him: {log:?}");
            let streamed: Vec<_> = a.stream().values().flatten().filter(|n| n.0 == ODAHVIING).map(|n| n.1).collect();
            assert_eq!(streamed, vec![at], "frame {k}: one pose line, the flight's");
            at = [at[0] - FLY / 15.0, at[1], at[2]];
        }
        assert_eq!(a.jumps, 0, "a flight is streamed as is, never a jump");
        assert!(a.take_changed(), "every game was told he is the server's puppet");
        // another driver (a fight) takes him: let go at once
        let fight = |f: u32| f == ODAHVIING;
        let w2 = World { party: &party, taken: &fight, reported: &none, alias_walks: &[], nav: None, furn_of: &|_| 0, runs: &|_| None };
        a.update(&st, &w2, 3.1);
        assert!(!a.holds(ODAHVIING));
        // flown again, then no writer flies him: let go after LET_GO_SECS
        a.set_flown(BTreeMap::from([(ODAHVIING, (0x3C, at))]), &Default::default());
        a.update(&st, &w, 3.2);
        assert!(a.holds(ODAHVIING));
        a.set_flown(BTreeMap::new(), &Default::default());
        a.update(&st, &w, 3.3);
        a.update(&st, &w, 3.3 + LET_GO_SECS);
        assert!(!a.holds(ODAHVIING), "no writer flies him: the games' again");
    }
}

/// (r850) `SK_SCENE_HOLDS_BODY` (default on; 0: off): an actor a scene the server plays holds is the server's body (`StoryActors::set_scene_held`).
pub fn scene_holds_body_on() -> bool {
    SCENE_HOLDS_BODY_HERE.with(|c| c.get()).unwrap_or_else(|| std::env::var("SK_SCENE_HOLDS_BODY").map_or(true, |v| v != "0"))
}
thread_local! {
    static SCENE_HOLDS_BODY_HERE: std::cell::Cell<Option<bool>> = const { std::cell::Cell::new(None) };
}
/// (r857) Tests: `SK_SCENE_HOLDS_BODY` on this thread (None: the environment's), so a switch-off half proves its own switch.
pub fn set_scene_holds_body_here(v: Option<bool>) {
    SCENE_HOLDS_BODY_HERE.with(|c| c.set(v));

    /// (r1158) A walk's end far from its body names what it comes of: no route, or cut short (000198BA of leg 00: his way was at (16522,
    /// -79058), the story had him 1,437 units off, at (17131, -80349) on the line between the walk's ends).
    #[test]
    fn a_walks_end_names_its_cause() {
        let end = [17131.0, -80349.0, 8352.0];
        assert!(end_why(Some((true, None)), end).unwrap().starts_with("no navmesh route"));
        assert!(end_why(Some((false, Some([15494.0, -81263.0, 8203.0]))), end).unwrap().starts_with("cut short"));
        assert_eq!(end_why(Some((false, Some(end))), end), None);
        assert_eq!(end_why(None, end), None);
    }
}
