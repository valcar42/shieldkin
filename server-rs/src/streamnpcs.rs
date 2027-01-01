//! The streamed spaces' NPCs are the server's (gym/stream-npcs; gated `--stream-npcs`, off with `--no-stream-npcs`). The server is the
//! bottled game: the placed actors of the exterior cells the world stream has loaded (worldstream.rs) are simulated in a region per space,
//! the same `simhost::Region` the inn runs (the engine's package selection, the decompiled procedures and Travel, the sim's physics over the
//! streamed cells' collision), and every game shows them as puppets (`shieldkin.npc server`, kNpcBatch with the space, the state pipeline's
//! facts for their seat, hand, life and target).
//!
//! **Who is driven.** An actor of a loaded cell whose package the server can decide from its data (simhost `choose_alias`, its own cell's
//! conditions), and not:
//! - a foe of the players (fights.rs `hostile`): their fights are fights.rs's normal path (a game's engine sees it turn on a player, the fight
//!   is the server's from then on); a driven NPC a player strikes is handed to fights.rs at once (`take`, main.rs `on_hit`);
//! - an actor a running quest's alias holds (the story's scenes and aliases drive it: story.rs), nor one a fight already has.
//!
//! The rest stay their games' engines' (`legacy`, with why), as in the inn.
//!
//! **Cells come and go.** A cell that unloads parks the driven NPCs standing in it with their full state; when a cell loads, the NPCs parked
//! there and its placed actors not yet known are adopted (`adopt_budget` a update, at most `max_npcs` a space: bounded work for the Realm). A
//! space's region gets the stream's collision each time its world is rebuilt, and the sim-joined players in the space join it (their poses are
//! its `Place` inputs). A space nobody holds cells of is dropped (its NPCs parked).
//!
//! **No prediction outside yet.** The games follow these regions through the NPCs' batches and facts; the sim protocol (`ok`/`snap`/`relay`,
//! the predictor) stays the inn's. A game cannot predict in an exterior until its plugin builds the CellWorld from the cells it baked (the
//! `cells` digests match, world-stream.md): until then a predictor there would only follow, so the region's relays are not sent.
//!
//! **Scale (design).** One region per worldspace with every loaded cell's NPCs: fine for co-op's 3 players and a town of bots. For the Realm's
//! hundreds of bots spread over Tamriel the region (its sim state and its collision world) should be one per *cluster* of players (the loaded
//! squares that touch), each with its own tick: work proportional to the clusters' NPCs, and a cell rebuild touching only its cluster.
use crate::fights;
use crate::simhost::{Out, Region};
use crate::worldstream::{Actor, Said, WorldStream};
use sk_sim::cellbank::CellKey;
use sk_sim::state::{Entity, Kind, Vec3};
use sk_sim::stream::Space;
use sk_sim::worlddata::WorldData;
use std::collections::{BTreeMap, BTreeSet};
use std::rc::Rc;

#[derive(Clone, Debug)]
pub struct Cfg {
    pub on: bool,
    /// actors adopted per stream update (each runs the package selection)
    pub adopt_budget: usize,
    /// driven NPCs per space at most
    pub max_npcs: usize,
    /// (r792, 12-17) `SK_CROSS_WORLD_NPCS` (`cross_world_on`): an actor placed in another worldspace whose current package has its place in
    /// a loading cell of this exterior is asked there (by the schedule's rule) and adopted at that place
    pub cross_world: bool,
    /// (r1084) `SK_PARKED_NOT_LOST` (`parked_not_lost_on`)
    pub parked_not_lost: bool,
    /// (r1122) `SK_KEPT_BY_SCHEDULE` (`kept_by_schedule_on`)
    pub kept_by_schedule: bool,
    /// (r1099, doorway.rs) `SK_DOOR_FACTS_FIRST`, `SK_DOOR_GOAL`, `SK_DOOR_WAITS`
    pub door_facts: bool,
    pub door_goal: bool,
    /// (r1121) `SK_READOPT_PLACED_ELSEWHERE` (`readopt_placed_elsewhere_on`)
    pub readopt_elsewhere: bool,
    pub door_waits: bool,
    /// (r1099, doorway.rs) `SK_DOOR_FOUND`
    pub door_found: bool,
}

impl Default for Cfg {
    fn default() -> Cfg {
        Cfg { on: true, adopt_budget: 8, max_npcs: 96, cross_world: cross_world_on(), parked_not_lost: parked_not_lost_on(), readopt_elsewhere: readopt_placed_elsewhere_on(), kept_by_schedule: kept_by_schedule_on(), door_facts: crate::doorway::facts_first_on(), door_goal: crate::doorway::goal_on(), door_waits: crate::doorway::waits_on(), door_found: crate::doorway::found_on() }
    }
}

/// The form a schedule's space goes by here: an interior's cell, an exterior's worldspace.
fn space_form(s: crate::schedule::Space) -> u32 {
    match s {
        crate::schedule::Space::Interior(c) => c,
        crate::schedule::Space::Exterior(w) => w,
    }
}

/// (r1084, 12-27) `SK_PARKED_NOT_LOST` (default on; 0: off, as before): an exterior actor its region parked is always somewhere the server
/// knows, and driven wherever a game may show it. Three parts:
/// - its place is where its region left it (`parked_place`), not the story's record of its home, which a region's walk does not move: a
///   game's report of it is judged by that place (main.rs `keep_reported`, `tick_kept`);
/// - one the story moves (MoveTo) while parked is parked there, and one whose cell is loaded is queued for its region at the next pass
///   (`wake_parked`): before, only the LOAD of the cell it was parked in asked for it;
/// - one waiting in the queue whose cell goes is parked while another loaded cell is its placed one: before, it was dropped, and nothing
///   asked for it until that placed cell loaded again.
/// Origin: build 472's stall-mq105-10-travel. The ambient creature 00105A25 (home (12566, -43059), cell (3, -11)) had walked in its Sandbox
/// into the next cell; the party's seven-cell square moved off that cell (`+0 -7 cells`), the region parked it, and #3's report was judged by the home,
/// in a cell still loaded: `no-game-run: KEPT 00105A25 ... at (12566, -43059, 332) ... (parked: its cell unloaded)`, a body standing
/// frozen at a place it was not, with no driver for as long as the party was near its home.
pub fn parked_not_lost_on() -> bool {
    std::env::var("SK_PARKED_NOT_LOST").map_or(true, |v| v.trim() != "0") // (r1084, 12-27) default on; 0: off
}

/// (r1122, 12-29) `SK_KEPT_BY_SCHEDULE` (default on; 0: off, as before): an NPC of no quest that a game shows where the data places it,
/// while the server's schedule has it in another space, is where the schedule has it: the games are told that place, and no body is held
/// at the placed one (main.rs `keep_reported`, `tick_kept`; by `scheduled_away`). While no player is in that space the schedule is his driver
/// (`schedule_take`: his package and place asked again as game time passes), until that space's region takes him. Origin: leg 01 whole on g3 (batch-1229-0756/1eb2e9a3).
/// The guards 000D0FF7-9 are placed in Whiterun's 0001A26F and posted by their links (0010E2BB, 000D1006, 000D1007) in Dragonsreach's
/// 00080C6A. A game reported them before the city had a region, so they were kept where placed; the region then asked the schedule, which
/// had them elsewhere, and took none of them. The bodies stood in the city with no driver for 90.9 s, to the leg's end.
pub fn kept_by_schedule_on() -> bool {
    std::env::var("SK_KEPT_BY_SCHEDULE").map_or(true, |v| v.trim() != "0") // (r1122, 12-29) default on; 0: off
}

/// (r792, 12-17) `SK_CROSS_WORLD_NPCS` (on by default since batch 449; =0 off): the streamed exteriors' regions run the NPCs placed in ANOTHER worldspace whose
/// own package brings them into the party's (the engine's low-process rule, docs/re/AI.md 22 / 22.1, as schedule.rs implements it: the
/// current package of the actor's list -- the engine's selection on the server's stages and facts --, its place the package's location
/// point, there already when the package has been current since before the session). Whiterun's gate guard 000DC9E4 is a temporary
/// reference of WhiterunWorld's cell (6,0); his WhiterunGateGuardForcegreet 000D198B (GetStage 000D1984 == 0) waits at its NPC Wait
/// Location 000D1986, outside the gate in Tamriel. Every game's engine had him there (the saves at MQ103 90: (19138,-7147,-3584), 000D1986's
/// spot; the gym's census: "an exterior actor the region has not adopted (placed in another worldspace)" [00078780 00078782 000DC9E4
/// 000DC9E5]); the server never loaded him for a party outside the gate (a region asks only the actors placed in its cells unless
/// `SK_SCHEDULE` moves every actor), so in the sim nobody greeted and the gate stayed locked (r787's leg 01 at MQ102A 52). On: the
/// schedule is built for these actors only (`SK_SCHEDULE` off: every other actor is adopted where placed, as before); a loading cell asks
/// the actors placed in another worldspace that the schedule's `by_cell` puts there, each queued at its spot (or filed elsewhere, or
/// unplaced, as the schedule's verdicts are); the region adopts it by its usual rule. Off (=0; the default until batch 449): as before.
/// STAYS OFF in batch 448 (12-17): with it on, leg 05's drill stall-mq105-10-travel never started in the gym (batch-1217-1011 and alone in
/// batch-1217-1223, build 447 + S2: FIXTURE NOT SHOWN): the server adopted Whiterun's gate guard 000DC9E4 and his WhiterunGateGuardForcegreet
/// fired for a player at the drill's start outside the gate (`forcegreet: 000DC9E4 greets player #2`), a Dialogue Menu open at the setup.
/// (r814) The greet was the engine's: those drills ran from the gym's default checkpoint m8ck-cave (MQ102A 30, just out of Helgen, the
/// party never in Whiterun; GYM-run.md of batch-1217-1011, -1223 and -1539), not from leg 5's start (mqrun-04-mq104, 000D1984 10 in its
/// ledger). The engine ends DialogueWhiterunGuardGateStop at 10 on the party's first entry into the city (the inner gate 0001B1F3's
/// DefaultCityEndGateSceneScript OnCellLoad, which the server runs too: tests/forcegreet.rs r814_*) or by the guard's Note line; until
/// then he stops anyone at the gate. The same greet came with this off through the reported NPCs' greets (travel-map-riverwood,
/// batch-1217-1539). The gate drills now start from a checkpoint past 10 (their start_ck; test_scene_lint.py rule 33). Its sim proof
/// stands (r802's leg 01 start, the guard adopted and greeting).
/// ON BY DEFAULT since batch 449 (=0 off): dev/r814 (283f4b62, the gate drills from their start_ck, SK_CROSS_WORLD_NPCS=1; batch-1217-1707,
/// -1721, -1744): nav-whiterun-exit, stall-mq105-10-travel and travel-far-ivarstead PASS, the guard streamed with no greet at any setup;
/// travel-map-riverwood FAILed on the pilots, not the server: two bots carried the scene before's door (Whiterun's inner gate) into its
/// start ("stray door: we came into W3C through 0001B1F3 with no door goal") and asked trips back, a second and a third party trip.
pub fn cross_world_on() -> bool {
    std::env::var("SK_CROSS_WORLD_NPCS").map_or(true, |v| v != "0") // (on by default since batch 449, =0 off: the doc lines above)
}

/// (r792) `SK_CROSS_WORLD_NPCS`'s spot (`cross_only`: the schedule for the cross-world actors alone): the schedule's, when its package has
/// a Location (the place the package's location point gives); a place only its target gives (a Sit or a Sleep on furniture: SitTarget
/// 000A9277's) is refused, the actor left where placed. The evidence (r792's out/reports/r792/ess_ref.py on the checkpoints' saves): of the
/// seven WhiterunWorld-placed guards whose current package points into Tamriel, the four whose package has a Location -- 000DC9E4
/// (WhiterunGateGuardForcegreet: 08 near 000D1986), 000DC9E5 (WhiterunGateGuard2Travel to 000D8F0A), 00078780 and 00078782
/// (CWPatrolAndGuardWhileHoldContested: near their linked reference) -- are where that Location is in every save at MQ103 90 and MQ104 46,
/// and the gym's census has exactly these four game-run in Tamriel; the three on a SitTarget (000E0D78, 000E0D79 on 000F50D5; 00037087 on
/// its linked reference) have change forms in the same saves and never moved. None of the seven is persistent (Skyrim.esm's ACHR flags 0,
/// no master overrides them): which engine path brings the four out is OPEN (not decompiled); this is the rule the saves show.
pub fn cross_world_spot(s: &crate::schedule::Schedules, cross_only: bool, sp: Result<crate::schedule::Spot, String>) -> Result<crate::schedule::Spot, String> {
    let sp = sp?;
    if cross_only && crate::schedule::location_of(&s.packages, &s.atlas, sp.pkg).is_none() {
        return Err(format!("package {:08X} places it by its target only (a Sit or Sleep on furniture): an actor placed in another worldspace stays placed (r792: the saves)", sp.pkg));
    }
    Ok(sp)
}

/// (r792) Is `form` placed (world.txt) in an exterior of another worldspace than `w` (`SK_CROSS_WORLD_NPCS`'s class)?
pub fn placed_in_other_world(atlas: &crate::schedule::Atlas, form: u32, w: u32) -> bool {
    matches!(atlas.place_of_ref(form), Some((crate::schedule::Space::Exterior(w2), _, _)) if w2 != w)
}

/// (r854) `SK_STREAM_DOORS` (default on; 0: off, as before): the streamed exteriors' actors go through load doors. Their region's navmesh
/// reaches through the doors on the way to a package's place in another space (`Interiors::ways_window`), an actor at a door is taken
/// through it (`leave_through`, the interiors' `cross`) and goes on in the region of the other side -- an interior's, another worldspace's
/// -- or, with no player there, is kept on the server's list (`away`) and moved by his schedule until a player is where he is. Off: such
/// an actor stood with "the path failed", and one who left an interior for an exterior was no region's.
pub fn stream_doors_on() -> bool {
    std::env::var("SK_STREAM_DOORS").map_or(true, |v| v != "0")
}

/// (r854) An actor who went through a load door into a space with no region or whose cell is not loaded: where the server has him, and the
/// package that took him there. He is in no region and no queue while he is here.
#[derive(Clone, Debug)]
struct Away {
    at: crate::interiors::Through,
}

/// The data every exterior region reads: packages.txt and the world facts of every exterior actor (built once).
pub struct Shared {
    pub packages: Option<Rc<String>>,
    pub world_data: WorldData,
    pub starts: Starts,
}

/// (r576, SK_PATROL_LINKED_START) The references of the routes of `actors`' own Patrol packages (AI.md 17.4: the start, then each node's
/// default link): a named start (PTDA type 0) or the actor's own link by the package's keyword (type 3). Kept in the exterior regions'
/// world facts so `patrol_spec` can place and classify every node: before, a route's markers were no actor's, no package's Location,
/// and not in a region's cells (`parse_with` keeps positions and links of kept references only), so no exterior Patrol could be run.
/// (r850, SK_PATROL_LEAF_INPUTS) By each Patrol leaf's own inputs in whatever tree (the towns' guards), and with them every other reference
/// the packages go by (a SingleRef, a Location near a reference, each the named one or the actor's linked one: a guard's posts).
fn package_place_refs(world_txt: &str, pk: &sk_sim::packages::Packages, actors: &[Actor]) -> BTreeSet<u32> {
    let hex = |s: &str| u32::from_str_radix(s, 16).ok();
    let mut links: BTreeMap<(u32, u32), u32> = BTreeMap::new();
    for l in world_txt.lines() {
        let Some(r) = l.strip_prefix("R ").filter(|r| r.contains(':')) else { continue };
        let mut t = r.split(' ');
        let Some(f) = t.next().and_then(hex) else { continue };
        let mut seen = BTreeSet::new();
        for (k, v) in t.filter_map(|v| v.split_once(':')).filter_map(|(k, l)| Some((hex(k)?, hex(l)?))) {
            if seen.insert(k) {
                links.insert((f, k), v);
            }
        }
    }
    let mut out = BTreeSet::new();
    for a in actors {
        for pkg in pk.selectable(a.base) {
            let linked = |k: i32, x: u32| match k {
                0 => Some(x),
                3 if crate::interiors::patrol_linked_start_on() => links.get(&(a.form, x)).copied(),
                _ => None,
            };
            let mut starts: Vec<(u32, bool)> = Vec::new();
            if crate::interiors::patrol_leaf_inputs_on() {
                starts.extend(pk.patrol_leaves(pkg).into_iter().filter_map(|l| Some((linked(l.start.0, l.start.1)?, l.repeat))));
                for (_, ty, val) in pk.by_form.get(&pkg).into_iter().flat_map(|p| p.inputs.iter()) {
                    let mut v = val.splitn(2, '=').nth(1).unwrap_or("").split(',');
                    let (Some(Ok(k)), Some(x)) = (v.next().map(|k| k.parse::<i32>()), v.next().and_then(hex)) else { continue };
                    out.extend(match (ty.as_str(), k) {
                        ("SingleRef", 0 | 3) => linked(k, x),
                        ("Location", 6) => links.get(&(a.form, x)).copied(),
                        _ => None,
                    });
                }
            }
            if starts.is_empty() {
                starts.extend(match (pk.patrol_inputs(pkg), pk.patrol_linked_inputs(pkg)) {
                    (Some((s, _, rep)), _) => Some((s, rep)),
                    (None, Some((kw, _, rep))) => linked(3, kw).map(|s| (s, rep)),
                    _ => None,
                });
            }
            for (s, rep) in starts {
                out.extend(sk_sim::ai::patrol::build(s, &|r| links.get(&(r, 0)).copied(), rep).nodes);
            }
        }
    }
    out.remove(&0);
    out
}

/// (r849) Where the references stand that packages name as a Location or a target, by space (an interior cell, a worldspace): world.txt's
/// R lines. A region whose cell export lacks a marker, or an exterior's alias region (the index has no positions), takes its own from here.
fn package_places(world_txt: &str, packages: &str) -> BTreeMap<u32, Vec<(u32, Vec3, f32)>> {
    let hex = |s: &str| u32::from_str_radix(s, 16).ok();
    let mut named: BTreeSet<u32> = BTreeSet::new();
    for l in packages.lines() {
        for w in l.split(' ') {
            // `loc=<type>,<value>,<radius>`, `target=`, an input's `loc=` / `tgt=`
            if let Some((_, v)) = w.split_once('=').filter(|(k, _)| matches!(*k, "loc" | "tgt" | "target")) {
                named.extend(v.split(',').nth(1).and_then(hex).filter(|f| *f != 0));
            }
        }
    }
    let mut space: BTreeMap<u32, u32> = BTreeMap::new();
    for l in world_txt.lines() {
        let Some(r) = l.strip_prefix("C ") else { continue };
        let w: Vec<&str> = r.split(' ').collect();
        if let (Some(c), Some(world), Some(&inside)) = (w.first().and_then(|v| hex(v)), w.get(2).and_then(|v| hex(v)), w.get(3)) {
            space.insert(c, if inside == "0" { world } else { c });
        }
    }
    let mut out: BTreeMap<u32, Vec<(u32, Vec3, f32)>> = BTreeMap::new();
    for l in world_txt.lines() {
        let Some(r) = l.strip_prefix("R ") else { continue };
        let w: Vec<&str> = r.split(' ').collect();
        let (Some(f), Some(c)) = (w.first().and_then(|v| hex(v)).filter(|f| named.contains(f)), w.get(2).and_then(|v| hex(v))) else { continue };
        let p: Vec<f32> = w.iter().skip(3).take(6).filter_map(|v| v.parse().ok()).collect();
        if let (Some(&s), 6) = (space.get(&c).filter(|s| **s != 0), p.len()) {
            out.entry(s).or_default().push((f, Vec3::new(p[0], p[1], p[2]), p[5]));
        }
    }
    out
}

/// (r849) Every exterior's furniture and idle markers by the grid cell they stand in: what a Sandbox picks from (an interior's region reads
/// its own cell's, `Region::from_world`). A disabled reference is not known here (world.txt has no flag): as an interior's.
fn exterior_objects(world_txt: &str, wd: &WorldData) -> BTreeMap<(u32, i16, i16), Vec<(u32, sk_sim::brain::Object)>> {
    use sk_sim::brain::{ObjKind, Object};
    use sk_sim::worlddata::BaseKind;
    let hex = |s: &str| u32::from_str_radix(s, 16).ok();
    let (mut worlds, mut owners) = (BTreeMap::new(), BTreeMap::new());
    for l in world_txt.lines() {
        if let Some(r) = l.strip_prefix("C ") {
            let w: Vec<&str> = r.split(' ').collect();
            if let (Some(c), Some(world), Some(&"0")) = (w.first().and_then(|v| hex(v)), w.get(2).and_then(|v| hex(v)), w.get(3)) {
                worlds.insert(c, world);
            }
        } else if let Some(r) = l.strip_prefix("OW ") {
            let mut w = r.split(' ');
            if let (Some(f), Some(o)) = (w.next().and_then(hex), w.next().and_then(hex)) {
                owners.insert(f, o);
            }
        }
    }
    let mut out: BTreeMap<(u32, i16, i16), Vec<(u32, Object)>> = BTreeMap::new();
    for l in world_txt.lines() {
        let Some(r) = l.strip_prefix("R ") else { continue };
        let mut w = r.split(' ');
        let (Some(f), Some(b), Some(c)) = (w.next().and_then(hex), w.next().and_then(hex), w.next().and_then(hex)) else { continue };
        let kind = match wd.base_kind.get(&b) {
            Some(BaseKind::Furniture) => {
                let mnam = wd.furn_mnam.get(&b).copied().unwrap_or(0);
                ObjKind::Furniture { mnam, markers: (mnam & 0x00FF_FFFF).count_ones() }
            }
            Some(BaseKind::IdleMarker) => ObjKind::IdleMarker { base: b },
            _ => continue,
        };
        let Some(&world) = worlds.get(&c).filter(|w| **w != 0) else { continue };
        let p: Vec<f32> = w.take(3).filter_map(|v| v.parse().ok()).collect();
        if p.len() == 3 {
            let pos = Vec3::new(p[0], p[1], p[2]);
            let key = (world, (p[0] / 4096.0).floor() as i16, (p[1] / 4096.0).floor() as i16);
            out.entry(key).or_default().push((f, Object { pos, owner: owners.get(&f).copied().unwrap_or(0), kind, keyword: wd.users.keyword(b), asks_item: sk_sim::worlddata::entry_item(b) }));
        }
    }
    out
}

impl Shared {
    /// `build`'s work, for a thread: (packages.txt, the world facts, the site files' index).
    pub fn parts(world_txt: Option<&str>, packages: Option<String>, actors: &[Actor]) -> (Option<String>, WorldData, Starts) {
        let s = Self::build(world_txt, packages.as_deref(), actors);
        let wd = s.world_data;
        // (r1126) said here: only the interiors said it, and the exteriors' data had none on every live server
        let u = &wd.users;
        println!("stream: npcs: {} furniture ask for an interaction keyword{}", u.keywords.len(), if u.known { "" } else { ": none known (no furn_mnam.txt read, or one with no FKV line): an animal may be sent to a furniture it cannot use" });
        (packages, wd, s.starts)
    }

    /// world.txt's facts for these actors: the actors and their bases, the forms their packages' conditions name and their packages' places
    /// (references Travel and the procedures go to), and the player's base.
    pub fn build(world_txt: Option<&str>, packages: Option<&str>, actors: &[Actor]) -> Shared {
        let mnam = crate::interiors::furn_mnam_path().and_then(|p| std::fs::read_to_string(p).ok());
        Self::build_with(world_txt, packages, actors, mnam.as_deref())
    }

    /// `build` with furn_mnam.txt's text (`mnam`) given.
    fn build_with(world_txt: Option<&str>, packages: Option<&str>, actors: &[Actor], mnam: Option<&str>) -> Shared {
        let bases: Vec<u32> = actors.iter().map(|a| a.base).collect::<BTreeSet<_>>().into_iter().collect();
        let mut forms: BTreeSet<u32> = actors.iter().flat_map(|a| [a.form, a.base]).chain([0x7]).collect();
        if let Some(t) = packages {
            let pk = sk_sim::packages::Packages::parse(t, &bases);
            for p in pk.by_form.values() {
                for c in &p.conds {
                    forms.extend([c.p1, c.p2, c.reference].into_iter().filter(|f| *f != 0));
                }
                for (_, ty, val) in &p.inputs {
                    if ty == "Location" || ty == "TargetSelector" {
                        let v: Vec<&str> = val.splitn(2, '=').nth(1).unwrap_or("").split(',').collect();
                        if let Some(x) = v.get(1).and_then(|x| u32::from_str_radix(x, 16).ok()) {
                            forms.insert(x);
                        }
                    }
                }
            }
            for &pkg in pk.by_form.keys() {
                if let Some(((_, value, _), _, _)) = pk.travel_inputs(pkg) {
                    forms.insert(value);
                }
            }
            if crate::interiors::patrol_linked_start_on() || crate::interiors::patrol_leaf_inputs_on() {
                forms.extend(package_place_refs(world_txt.unwrap_or(""), &pk, actors));
            }
        }
        let mut world_data = world_txt.map(|t| WorldData::parse_with(t, &forms, &BTreeSet::new())).unwrap_or_default();
        // (parse_with keeps positions only for a region's own cells: these references' come from their R lines)
        for l in world_txt.unwrap_or("").lines() {
            let Some(r) = l.strip_prefix("R ") else { continue };
            let w: Vec<&str> = r.split(' ').collect();
            let Some(f) = w.first().and_then(|v| u32::from_str_radix(v, 16).ok()).filter(|f| forms.contains(f)) else { continue };
            let p: Vec<f32> = w.iter().skip(3).take(6).filter_map(|v| v.parse().ok()).collect();
            if p.len() >= 3 {
                world_data.ref_pos.insert(f, Vec3::new(p[0], p[1], p[2]));
            }
            if p.len() == 6 {
                world_data.ref_angle.insert(f, p[5]);
            }
        }
        if crate::simhost::sandbox_anywhere_on() {
            if let Some(t) = mnam {
                world_data.add_furn_mnam(t);
            }
            world_data.places = std::sync::Arc::new(package_places(world_txt.unwrap_or(""), packages.unwrap_or("")));
            world_data.ext_objects = std::sync::Arc::new(exterior_objects(world_txt.unwrap_or(""), &world_data));
        }
        Shared { packages: packages.map(|t| Rc::new(t.to_string())), world_data, starts: Starts::installed() }
    }
}

/// Which placed actors are enabled when the game starts (the catalog's site files: `x-<world>-<x0>_<y0>_<x1>_<y1>-refs.json`, each ACHR's
/// `on.start` and `disabled`: an enable parent's state, a Civil War garrison not yet there). An actor whose state no site says is not driven
/// (never a disabled actor shown). A site file is read the first time a cell it covers loads (bounded: a few a update).
#[derive(Default)]
pub struct Starts {
    sites: Vec<(u32, i32, i32, i32, i32, std::path::PathBuf)>,
    /// the catalog's dir (an interior's site file, `i-<cell>-refs.json`)
    dir: Option<std::path::PathBuf>,
    /// actors the saves moved to another cell (--seed-saves): their placed cell, whose site says whether they are on at the start
    pub moved: BTreeMap<u32, CellKey>,
    /// per site file: the ACHRs on at the start, and those off
    read: BTreeMap<std::path::PathBuf, (BTreeSet<u32>, BTreeSet<u32>)>,
}

impl Starts {
    pub fn installed() -> Starts {
        let dir = crate::simhost::find_catalog("assault.txt").and_then(|p| p.parent().map(|d| d.to_path_buf()));
        Self::in_dir(dir.as_deref())
    }

    pub fn in_dir(dir: Option<&std::path::Path>) -> Starts {
        let mut sites = Vec::new();
        // (r603: with SK_CATALOG_EXTRA=1 the catalogue's add-on too, crate::catalog_extra; the catalogue's own file wins)
        for (name, path) in dir.map(crate::catalog_extra::list).into_iter().flatten() {
            let Some(stem) = name.strip_prefix("x-").and_then(|n| n.strip_suffix("-refs.json")) else { continue };
            let Some((w, xy)) = stem.split_once('-') else { continue };
            let n: Vec<i32> = xy.split('_').filter_map(|v| v.parse().ok()).collect();
            if let (Ok(w), 4) = (u32::from_str_radix(w, 16), n.len()) {
                sites.push((w, n[0], n[1], n[2], n[3], path));
            }
        }
        sites.sort_by(|a, b| a.5.cmp(&b.5));
        Starts { sites, dir: dir.map(|d| d.to_path_buf()), moved: BTreeMap::new(), read: BTreeMap::new() }
    }

    /// Is this actor of cell `k` on at the start? None: no site file covering the cell names it.
    pub fn on(&mut self, k: &CellKey, form: u32) -> Option<bool> {
        // (an actor the saves moved: its placed cell's site says; an interior's is its own file)
        let k = &self.moved.get(&form).copied().unwrap_or(*k);
        let covering: Vec<std::path::PathBuf> = if k.is_interior() {
            self.dir.iter().map(|d| crate::catalog_extra::file(d, &format!("i-{:08X}-refs.json", k.x as u32))).filter(|p| p.exists()).collect()
        } else {
            self.sites.iter().filter(|s| s.0 == k.world && s.1.min(s.3) <= k.x && k.x <= s.1.max(s.3) && s.2.min(s.4) <= k.y && k.y <= s.2.max(s.4)).map(|s| s.5.clone()).collect()
        };
        let mut seen = None;
        for p in covering {
            let (on, off) = self.read.entry(p.clone()).or_insert_with(|| read_starts(&p));
            if off.contains(&form) {
                return Some(false);
            }
            if on.contains(&form) {
                seen = Some(true);
            }
        }
        seen
    }
}

fn read_starts(p: &std::path::Path) -> (BTreeSet<u32>, BTreeSet<u32>) {
    use sk_sim::colimport::{parse_json_keys, Json};
    // (r1039) only what is read here is built: a site file is half a megabyte of placements, read on the tick by the first actor of its cells
    let parse_json = |t: &str| parse_json_keys(t, &["refs", "kind", "form", "on", "start", "disabled"]);
    let (mut on, mut off) = (BTreeSet::new(), BTreeSet::new());
    let Ok(j) = std::fs::read_to_string(p).map_err(|e| e.to_string()).and_then(|t| parse_json(&t)) else { return (on, off) };
    for r in j.get("refs").and_then(Json::arr).unwrap_or(&[]) {
        if r.get("kind").and_then(Json::str) != Some("ACHR") {
            continue;
        }
        let Some(f) = r.get("form").and_then(Json::str).and_then(|f| u32::from_str_radix(f, 16).ok()) else { continue };
        let started = !matches!(r.get("on").and_then(|o| o.get("start")), Some(Json::Bool(false)));
        let disabled = matches!(r.get("disabled"), Some(Json::Bool(true)));
        if started && !disabled {
            on.insert(f);
        } else {
            off.insert(f);
        }
    }
    (on, off)
}

/// (r849) How often an actor refused for a fact the server lacked is asked again.
const RETRY: f64 = 10.0;

/// (r900, 12-21) `SK_REASK_ON_PICK` (default on; 0: off): an actor a streamed region refused because the server had not rolled its leveled
/// base yet is asked again the moment the pick lands (`StreamNpcs::picks_landed`, from main.rs after every roll), not at the next RETRY.
/// The roll waits up to leveledpick.rs `LEVEL_WAIT` for a player's level, so a region that adopts its cells' actors first refuses the
/// pick-dependent ones (LvlAnimalForestPredator 0001E7A0's 000EC18A on build 457: "the server has not rolled 000EC18A yet").
pub fn reask_on_pick_on() -> bool {
    std::env::var("SK_REASK_ON_PICK").map_or(true, |v| v.trim() != "0") // (r900, 12-21)
}

/// (r900, 12-21) `SK_RETRY_KEEPS_TIME` (default on; 0: off): a refusal added to a region's waiting re-asks keeps the time already set for
/// them; it no longer puts it RETRY seconds after the latest refusal. Off (r849's), every new late refusal as cells streamed in (or a
/// waiting actor refused again) pushed the re-ask back, so in build 457's probes 000EC18A, rolled at once, was never asked again within
/// the scene: KEPT "with no server driver" in 6 probe scenes.
pub fn retry_keeps_time_on() -> bool {
    std::env::var("SK_RETRY_KEEPS_TIME").map_or(true, |v| v.trim() != "0") // (r900, 12-21)
}

/// (r900, `SK_RETRY_KEEPS_TIME`) When a region's waiting re-asks are due after adding a refusal at `now`: `due` (the time set, if any
/// waited already: `waited`) is kept; a first refusal waits RETRY.
pub fn retry_due(keep: bool, waited: bool, due: f64, now: f64) -> f64 {
    if keep && waited {
        due
    } else {
        now + RETRY
    }
}

/// (r869) Why a streamed exterior's region does not adopt a running quest's alias actor (main.rs' `skip`): the story's.
pub const ALIAS_HELD_WHY: &str = "a running quest's alias holds it (the story's)";
/// (r950) Why no region runs a dead actor. `SK_DEAD_NOT_RUN` (2026-12-22; default ON, `=0` off, as before): the server's own record had the
/// Talos shrine's bodies 000977F8..FC dead (the placed ACHR's Starts Dead flag, starts_dead.txt) and its exterior region adopted them alive
/// and walked them on their packages, in every run of build 458: `local death of a server NPC` on every screen that stood near them.
pub const DEAD_WHY: &str = "dead by the server's own record: a body, nobody runs it";

pub fn dead_not_run_on() -> bool {
    std::env::var("SK_DEAD_NOT_RUN").map_or(true, |v| v != "0") // (r950, 12-22)
}

/// (r869) `SK_ALIAS_END_READOPT` (default on; 0: off): an actor a streamed exterior's region refused because a running quest's alias held
/// it (`ALIAS_HELD_WHY`) and the server holds standing (norun.rs: no driver) is that region's once no running quest's alias holds it (its
/// quest stopped) while its cell is loaded (`StreamNpcs::readopt`, from main.rs `tick_kept`, at the kept place): the engine runs a loaded
/// cell's actor by its own packages then (AI.md 19). Before, the refusal was for good: leg 00 (section-00-mq101-560-30) stopped MQ101
/// at 1000 at the keep's exit, the story let Elenwen 000198BC go, and nothing drove her: held standing in Helgen in the party's loaded
/// cells. Off: as before.
pub fn alias_end_readopt_on() -> bool {
    std::env::var("SK_ALIAS_END_READOPT").map_or(true, |v| v != "0")
}

/// (r1121, 12-29) `SK_READOPT_PLACED_ELSEWHERE` (default on; 0: off, as before): one the server holds standing in a loaded cell of a streamed
/// exterior, that nobody of the server's has, is that exterior's region's, wherever the data places it or another region parked it. Before,
/// `readopt` looked only among the actors placed in this exterior's loaded cells, and only for one its region had refused. Origin: leg 00 on batch-1229-1317, a new game: MQ101 stopped, Helgen's region let Elenwen 000198BC go at
/// (19572, -78687), and nothing took her for the rest of the leg: her editor place is the Embassy's interior 0007C98B. A run from a
/// checkpoint hid it: `--seed-saves` files each actor where the saves have it. And leg 05 on batch-1229-1721: Alfhild 0001A68B was parked in
/// Whiterun's worldspace 0001A26F when the party left it; the story walked her to her farm outside (hour 13.2, 0002C3A5), let her go at its
/// end at (33925, -5925) in 0000003C, and she stood there 14.6 s, "parked: its cell unloaded": `wake_parked` leaves one the story took to
/// another space to that space's driver, and that space's region had never heard of her. From here on she is as one who came out of a load door
/// (`pass`): when her cell goes she is `away` and her schedule takes her home, not parked in Helgen (and not taken in again in the cell
/// that just went, `on_stream`).
pub fn readopt_placed_elsewhere_on() -> bool {
    std::env::var("SK_READOPT_PLACED_ELSEWHERE").map_or(true, |v| v.trim() != "0") // (r1121, 12-29) default on; 0: off
}

/// (r869) Is an actor the region refused for `why` (None: never refused) to be taken again now (`in_alias`: a running quest's alias holds
/// it)? Only a refusal for the alias, once the alias is gone.
pub fn readopt_wanted(why: Option<&str>, in_alias: bool) -> bool {
    // (r950) or for being dead: the caller asks only for the ones held standing, and no dead one is (a script resurrected it since)
    alias_end_readopt_on() && matches!(why, Some(ALIAS_HELD_WHY | DEAD_WHY)) && !in_alias
}

/// (r1061, 12-26) `SK_REGION_ONE_DRIVER` (default on; 0: off, as before): ONE REGION HAS A CHARACTER. A streamed exterior's region never adopts one
/// an alias (or interior) region has. A loading cell is asked once, and whom it brings waits in the streamed region's queue (for the
/// ground, the budget); the alias region was offered the same actor each second and took him from under it, and the queue was never
/// looked at again. Farkas 0001A693 at the giant of C00GiantAttack (batch-1226-0557, region-ext-mq104-irileth-walk): his cell (5,-4) came
/// before the alias region's second and Aela's and Ria's (5,-5) after it, so he alone was adopted twice: `interiors: 0001A693: region`
/// (the quest's Travel 000C97DD, standing by the giant), then `x-0000003C adopted 7 of 8: ... 0001A693` (his own CompanionsShift2Eat13x3,
/// walking home). Both sent his place, and every game drew him at the farm and on the road in turn every 2 s, up to 11,145 units apart.
/// Also the end of it: one the alias region lets go because no running quest's alias holds him now is the streamed region's to ask
/// again (`readopt`), wherever his cell was asked while the alias region had him (he was filed nowhere, and stood there for good).
pub fn one_driver_on() -> bool {
    ONE_DRIVER_HERE.with(|c| c.get()).unwrap_or_else(|| std::env::var("SK_REGION_ONE_DRIVER").map_or(true, |v| v.trim() != "0")) // (r1061, 12-26) default on, =0 off
}

/// (r1061, 12-26) `SK_ALIAS_PACKAGE_FIRST` (default on; 0: off, as before): THE QUEST'S PACKAGE RANKS ABOVE THE SCHEDULE. A streamed region
/// is told no alias packages, so an actor it adopted before his quest's alias had him kept to his own list for as long as his cell was
/// loaded ("stays that region's"). The engine takes the first valid alias package before the actor's own list at every selection
/// (docs/re/AI.md 4.1 step 1, SE 36404). When that selection, on the story's facts, gives an actor of a streamed region a package
/// of his quest's alias, his space's alias region takes him over where he stands, as he stands (place, heading, seat).
pub fn alias_package_first_on() -> bool {
    ALIAS_FIRST_HERE.with(|c| c.get()).unwrap_or_else(|| std::env::var("SK_ALIAS_PACKAGE_FIRST").map_or(true, |v| v.trim() != "0")) // (r1061, 12-26) default on, =0 off
}
thread_local! {
    static ONE_DRIVER_HERE: std::cell::Cell<Option<bool>> = const { std::cell::Cell::new(None) };
    static ALIAS_FIRST_HERE: std::cell::Cell<Option<bool>> = const { std::cell::Cell::new(None) };
}
/// (r1061) Tests: the two switches on this thread (None: the environment's).
pub fn set_one_driver_here(v: Option<bool>) {
    ONE_DRIVER_HERE.with(|c| c.set(v));
}
pub fn set_alias_package_first_here(v: Option<bool>) {
    ALIAS_FIRST_HERE.with(|c| c.set(v));
}

/// (r963) `SK_LATE_ENABLED_ADOPT` (default on; 0: off, as before): an actor the story has disabled when its cell loads (its own Initially
/// Disabled flag, its enable parent's state, a script's Disable) is remembered by the region and asked again the moment the story enables
/// it, wherever the story has it then. Before, a cell's actors were asked once, at its load: Helgen's hares, deer and two civilians
/// (000B8E9D 000B8F2A 000B8EF2 000B8F24, 000D95FB 000D95F5), enabled by the ride's trigger boxes with their cells loaded, had no server
/// driver until the next load and stood in every game (probe-r891-idle-marker, builds 458 and 459). The story's present state also
/// goes before a site file's start state (`off` at the start says nothing about now).
pub fn late_enabled_on() -> bool {
    std::env::var("SK_LATE_ENABLED_ADOPT").map_or(true, |v| v.trim() != "0") // (r963, 12-22) build 459's six undriven Helgen NPCs
}

/// (r963) `SK_REGION_DROPS_DISABLED` (default on; 0: off, as before): a region lets go of an actor the story disables (no game shows it, the
/// engine processes no disabled reference), and with `SK_LATE_ENABLED_ADOPT` takes it again when it is enabled.
pub fn drops_disabled_on() -> bool {
    std::env::var("SK_REGION_DROPS_DISABLED").map_or(true, |v| v.trim() != "0") // (r963, 12-22) the ride disables the same animals again at MQ101 20
}

/// (r1070, 12-26) `SK_AWAY_ALIAS_OVER` (default on; 0: off, as before): one who went through a load door on a quest's package (`Through`'s
/// `stack`) is an ordinary character again once no running quest's alias holds him: his schedule moves him on and the streamed region of
/// his place takes him. Before, the record kept the ended quest's packages: `tick_away` asks no schedule of such a one, and `take_in`
/// offers him to an exterior ALIAS region alone, which is not there with nobody's alias in it, while the cell's own load leaves him out as
/// `away`: beside the party with no driver, "an exterior actor the region has not adopted (the server has it behind a load door)", the
/// class of Gerdur 00013489 in build 469's travel-leave-ustengrav (that run's own order of events is not known: norun.rs
/// `kept_follows_away_on` is the other half). With an alias region there he was taken by it and let go again a second later.
pub fn away_alias_over_on() -> bool {
    std::env::var("SK_AWAY_ALIAS_OVER").map_or(true, |v| v.trim() != "0") // (r1070, 12-26) default on; 0: off
}

/// (r1002, norun.rs `SK_DISABLED_NO_DRIVER`) The alias and interior regions let go of what the story has disabled. Log lines.
fn let_go_disabled(ints: &mut crate::interiors::Interiors, st: &crate::story::Story) -> Vec<String> {
    let gone = ints.release_disabled(&|f| st.ref_enabled(f), &|f| st.ref_place(f));
    gone.into_iter().map(|(f, c, p)| format!("interiors: {f:08X} is disabled by the story: {c:08X}'s region lets it go at ({:.0}, {:.0}, {:.0}) (SK_DISABLED_NO_DRIVER)", p[0], p[1], p[2])).collect()
}

/// (r963) `SK_RETRY_SOON` (default on; 0: off, as before): an actor refused for a fact the server lacked is asked again `RETRY_SOON` later the
/// first time, not RETRY: its first judgement names the facts its conditions read, and the next pass has them (Helgen's 000C96B1, on
/// GetActorValue: 10 s with no driver at the party's first pose). And one refused because its bed's or seat's cell had no navmesh yet (0010595D
/// on the 7,000 steps, at the edge of the loaded cells) is asked again like them: before, never until its own cell loaded again.
pub fn retry_soon_on() -> bool {
    std::env::var("SK_RETRY_SOON").map_or(true, |v| v.trim() != "0") // (r963, 12-22) 000C96B1 undriven for its first 10 s
}
const RETRY_SOON: f64 = 0.5;

/// (r963) An actor a region knows to be disabled in the story: where it stands when it is enabled, unless the story moved it since.
struct Off {
    e: Entity,
    base: u32,
    cell: u32,
    /// the story's place for it when it was filed (None: never asked)
    story_at: Option<(u32, [f32; 3])>,
}

struct SpaceRegion {
    region: Region,
    /// (r963, SK_LATE_ENABLED_ADOPT) the actors the story has disabled, asked again when it enables them
    off: BTreeMap<u32, Off>,
    /// (r849) refused for a missing fact, asked again at `retry_at`
    retry: Vec<(Entity, u32, u32)>,
    retry_at: f64,
    /// (r963, SK_RETRY_SOON) who had its early second asking
    soon: BTreeSet<u32>,
    started: f64,
    /// actors waiting to be adopted (cells that came in), in cell order
    queue: Vec<(Entity, u32, u32)>,
    /// (r795, 12-17, SK_CROSS_WORLD_NPCS) the story's facts were handed to this region once at least (`on_stream`)
    has_facts: bool,
    /// (r927, SK_ADOPT_ON_GROUND) the cells whose ground is in the region's world: the loaded ones when it was last put in
    ground: BTreeSet<CellKey>,
}

pub struct StreamNpcs {
    pub cfg: Cfg,
    shared: Option<Shared>,
    /// the shared data still being built (a thread at startup: world.txt is 90 MB; the server listens meanwhile)
    pending: Option<std::thread::JoinHandle<(Option<String>, WorldData, Starts)>>,
    regions: BTreeMap<u32, SpaceRegion>,
    /// (r855) the predators' prey, seen by their Guards (space, hunter, prey): the fights take the pair (main.rs)
    /// (r871, SK_EXT_ACTIVATE) what the exteriors' actors' Activate procedures activated (actor, target, count): main.rs gives them to
    /// the story like the interiors' (before r871 an exterior's were never taken: the lever stayed as it was)
    pub activations: Vec<(u32, u32, i32)>,
    /// (r1028) simhost.rs `seats_loaded` of its regions (actor, furniture)
    pub seats_loaded: Vec<(u32, u32)>,
    pub hunts: Vec<(u32, u32, u32)>,
    /// (r903, 12-21, `SK_SIM_HOLD_STREAMED`, default on, =0 off; main.rs: the server's `--sim-hold` set) the NPCs a streamed exterior's
    /// region holds in their placed pose whatever their package (simhost `Region::hold`). `--sim-hold` reached the inn's region only:
    /// riften-guard-assault-server-fight and probe-r882-crime-server-facts name `--sim-hold 10DE2A` (a Riften tower guard in Tamriel)
    /// and he walked his patrol all the same (`sim: 0010DE2A on GuardRiftenExteriorTowerRoving ...: its procedure tree runs`,
    /// batch-1221-1314/98047307: 2,040 units from the host at the scene's start, the host's four swings met air, `ref_fighting` False
    /// in every game; build 457's probes failed the same check).
    pub hold: BTreeSet<u32>,
    /// driven NPCs whose cell went away: (entity, base, cell, worldspace)
    parked: BTreeMap<u32, (Entity, u32, u32, u32)>,
    /// (r1084) the story's place for each parked one when it was parked (`story_places`): another one since is a move
    parked_story: BTreeMap<u32, (u32, [f32; 3])>,
    /// actors a fight took: not adopted again unless the fight hands one back calm (`give_back`)
    taken: BTreeSet<u32>,
    /// (r637) a taken actor's (base, placed cell, worldspace) from its region, for `give_back`
    taken_from: BTreeMap<u32, (u32, u32, u32)>,
    /// the driven set changed since the last `take_changed` (tell every game the puppets again)
    changed: bool,
    /// (r963) the story's place now for each disabled actor (`off_forms`), from main.rs before each `on_stream`: a script may move one and
    /// then enable it. One not in it is adopted where the data places it.
    pub story_places: BTreeMap<u32, (u32, [f32; 3])>,
    /// the driven set the games were last told
    told: Vec<u32>,
    pub adopted: u64,
    /// --seed-saves: the actors the saves moved to another cell (Starts::moved), given to the shared data when it is built
    moved: BTreeMap<u32, CellKey>,
    /// (mq-run round 261, `SK_SCHEDULE`) the whole world's schedule (schedule.rs), and its thread while it is built
    sched: Option<crate::schedule::Schedules>,
    sched_job: Option<std::thread::JoinHandle<Option<crate::schedule::Schedules>>>,
    /// (r792, `SK_CROSS_WORLD_NPCS` without `SK_SCHEDULE`) the schedule decides only the actors placed in another worldspace than the
    /// loading cell's (`placed_in_other_world`); every other actor is adopted where placed, as with the schedule off
    sched_cross_only: bool,
    /// (round 261) the schedule's verdict on each actor a loading cell asked about that it did not adopt by it: actor -> (why, its class)
    pub scheduled: BTreeMap<u32, (String, Sched)>,
    /// (r1122, `kept_by_schedule_on`) where the schedule has each `Sched::Elsewhere` actor it has in another space than it is placed in
    elsewhere_at: BTreeMap<u32, (u32, [f32; 3])>,
    /// (r1122, `kept_by_schedule_on`) those of them the schedule runs for the party: a game showed one, and it is in a space with no player
    sched_run: BTreeSet<u32>,
    /// (round 261) actors adopted where the schedule has them now (not at their placed spot)
    pub by_schedule: u64,
    /// (round 267) the time-based re-ask: the game hour the last pass started, and the pass's actors still to ask (`REASK_BUDGET` a call)
    reask_at: Option<f32>,
    reask_left: Vec<u32>,
    /// (round 267) spots computed by the re-ask (its measured cost: `reask_us` microseconds in all)
    pub reasked: u64,
    pub reask_us: u64,
    /// (round 267) actors whose straight-line fallback (no navmesh path on a leg) the log has said (once each)
    noted: BTreeSet<u32>,
    /// (round 267) the world clock's game hour (`set_hour`, `advance`): a new region starts at it, so its first asks are at the right hour
    hour: Option<f64>,
    /// (r792, `SK_CROSS_WORLD_NPCS`) when the exterior regions were last handed the story's facts (`on_stream`'s clock; at most once a second)
    facts_at: Option<f64>,
    /// (mq-run round 278, `SK_INTERIOR_REGIONS`) the loaded interiors' regions (interiors.rs): built off the tick thread when a player
    /// enters, dropped when the last one leaves; their NPCs reach the games by this file's path (driven forms, batches, facts)
    pub interiors: Option<crate::interiors::Interiors>,
    /// (r854) who the schedule has in a party member's interior but whose placed cell's site file has off at the start (a town's second
    /// garrison): the server holds him in, as the engine does; with why
    pub held_off: BTreeMap<u32, String>,
    /// (r854, `SK_STREAM_DOORS`) who is on the far side of a load door with no player there (`Away`)
    away: BTreeMap<u32, Away>,
    /// (r1070) this server's `SK_AWAY_ALIAS_OVER` (None: the process's env), per instance for the tests
    pub away_alias_over: Option<bool>,
    /// (r854) the actors these doors took out of the space they are placed in: the schedule moves them when no region has them
    roaming: BTreeMap<u32, u32>,
    /// (coordinator, 12-25, class AT; norun.rs `SK_REGION_LET_GO_WALKS`) the actors an exterior alias region let go in the last
    /// `tick_interiors` (no longer a running quest's alias near the party): main.rs offers them to the story's own walks in that pass
    alias_let_go: Vec<u32>,
    /// (r1061, SK_ALIAS_PACKAGE_FIRST) whom his alias region refused to take over, and on which package: not asked again for that one
    not_over: BTreeMap<u32, u32>,
    /// (r854) each streamed region's navmesh window now: its loaded cells, and the ways out of it
    windows: BTreeMap<u32, (BTreeSet<(u32, i32, i32)>, BTreeSet<u32>)>,
    /// (r854) the actors' ways the windows were made for: (actor, the places)
    ways: BTreeMap<u32, Vec<(u32, Vec<(u32, [f32; 3])>)>>,
    /// (r854) when `away` was last gone over (`on_stream`'s clock)
    away_at: Option<f64>,
    /// (r854) the exterior cells loaded at the last pass (who comes to one of them comes by the door)
    were_loaded: BTreeSet<(u32, i32, i32)>,
    /// (r1099, SK_DOOR_GOAL) who went through a load door: the package that took him, and the place it was taking him to
    goals: BTreeMap<u32, (u32, (u32, [f32; 3]))>,
    /// (r1099, SK_DOOR_WAITS) who waits at a load door the far side's region refused him at: when he is asked again
    door_asks: BTreeMap<(u32, u32), f64>,
    /// (r1099, SK_DOOR_FOUND) who is `away` where a player's game has the place loaded, looked at already
    seen_away: BTreeSet<u32>,
    /// (r1099) the last refusal at a door said of each
    door_said: BTreeMap<u32, String>,
}

/// (mq-run round 267) The time-based re-ask of the actors the schedule had elsewhere: a walker whose spot moves into a loaded cell as game
/// time passes, with no cell load, is adopted there. A pass over every such actor starts at most once a game minute (3 real seconds at
/// timescale 20: a walker moves 240 units), and each `on_stream` asks at most `REASK_BUDGET` of the pass (bounded work per tick).
pub const REASK_MINUTES: f32 = 1.0;
pub const REASK_BUDGET: usize = 16;

/// (mq-run round 267) What `on_stream` reads of the world stream (the streamer's loaded cells and placed actors): `WorldStream`, and the
/// adoption tests' fake.
pub trait StreamView {
    fn actors_of(&self, k: &CellKey) -> &[Actor];
    fn loaded(&self, space: Space) -> Vec<CellKey>;
    fn build_world(&self, space: Space) -> Option<sk_sim::phys::CellWorld>;
    fn players_in(&self, space: Space) -> Vec<u16>;
    /// (r1121) an actor by its form with the cell it is filed in, loaded or not
    fn placed_actor(&self, _form: u32) -> Option<(CellKey, Actor)> {
        None
    }
    /// (r927) a new world of the space's loaded cells is being built on a thread: until it is in, the cells that came have no ground
    fn building(&self, _space: Space) -> bool {
        false
    }
    /// (r993) cells of the space are still to come: the build of its world begins when all are in
    fn loading(&self, _space: Space) -> bool {
        false
    }
    /// (r964) the hinged doors of the space's loaded cells
    fn doors_in(&self, _space: Space) -> Vec<sk_sim::cellbank::DoorEntry> {
        Vec::new()
    }
    /// (r970, SK_SERVER_GATES) The placed references with collision of a space's loaded cells.
    fn placed_in(&self, _space: Space) -> Vec<u32> {
        Vec::new()
    }
}

impl StreamView for WorldStream {
    fn actors_of(&self, k: &CellKey) -> &[Actor] {
        WorldStream::actors_of(self, k)
    }
    fn loaded(&self, space: Space) -> Vec<CellKey> {
        WorldStream::loaded(self, space)
    }
    fn build_world(&self, space: Space) -> Option<sk_sim::phys::CellWorld> {
        WorldStream::build_world(self, space)
    }
    fn players_in(&self, space: Space) -> Vec<u16> {
        WorldStream::players_in(self, space)
    }
    fn placed_actor(&self, form: u32) -> Option<(CellKey, Actor)> {
        WorldStream::placed_actor(self, form)
    }
    fn building(&self, space: Space) -> bool {
        WorldStream::building(self, space)
    }
    fn loading(&self, space: Space) -> bool {
        WorldStream::loading(self, space)
    }
    fn doors_in(&self, space: Space) -> Vec<sk_sim::cellbank::DoorEntry> {
        self.bank().map_or(Vec::new(), |b| WorldStream::loaded(self, space).iter().filter_map(|k| b.get(k)).flat_map(|c| c.doors.clone()).collect())
    }
    fn placed_in(&self, space: Space) -> Vec<u32> {
        self.bank().map_or(Vec::new(), |b| crate::regiongates::placed_in(WorldStream::loaded(self, space).iter().filter_map(|k| b.get(k)).collect::<Vec<_>>().iter().map(|c| &**c)))
    }
}

/// (r927, `SK_ADOPT_ON_GROUND`, default on; 0: as before) A streamed exterior's region takes an actor once the ground of its cell is in.
/// Origin: Riverwood's gate guard 0001B743. The space's world is built on a thread (SK_BACKGROUND_BUILDS), but the actors of the cells
/// that came were adopted and stepped at once, over no ground: they crossed the land at the height they started at, and when the ground
/// came in one that was under it by then stood there for good (the guard, under his walkway, 1,400 s). The engine gives an actor its
/// character controller in an attached cell, with the cell's collision.
pub fn adopt_on_ground_on() -> bool {
    match ADOPT_ON_GROUND.load(std::sync::atomic::Ordering::Relaxed) {
        1 => false,
        2 => true,
        _ => std::env::var("SK_ADOPT_ON_GROUND").map_or(true, |v| v != "0"),
    }
}
static ADOPT_ON_GROUND: std::sync::atomic::AtomicU8 = std::sync::atomic::AtomicU8::new(0);
/// (r927) Tests: `SK_ADOPT_ON_GROUND` for this process (None: the environment's).
pub fn set_adopt_on_ground(v: Option<bool>) {
    ADOPT_ON_GROUND.store(match v { None => 0, Some(false) => 1, Some(true) => 2 }, std::sync::atomic::Ordering::Relaxed);
}

/// (r993, 12-24, `SK_ADOPT_AFTER_LOAD`, default on; 0: off, as before) `SK_ADOPT_ON_GROUND`'s rule holds while the cells are still coming in too, not
/// only while the build of their world runs: that build begins once every cell is in, and on a machine under load (three a pass, 98 for a
/// party in two places) that took many seconds in which the actors were taken and stepped over no ground. Origin: the wisps 00108FD3 and
/// 00108FD5 flew level into the hillside and were held there for good when the ground came ("no ground under its next step").
pub fn adopt_after_load_on() -> bool {
    ADOPT_AFTER_LOAD_HERE.with(|c| c.get()).unwrap_or_else(|| std::env::var("SK_ADOPT_AFTER_LOAD").map_or(true, |v| v != "0")) // (r993, 12-24) default on, =0 off
}
thread_local! {
    static ADOPT_AFTER_LOAD_HERE: std::cell::Cell<Option<bool>> = const { std::cell::Cell::new(None) };
}
/// (r993) Tests: `SK_ADOPT_AFTER_LOAD` on this thread (None: the environment's).
pub fn set_adopt_after_load_here(v: Option<bool>) {
    ADOPT_AFTER_LOAD_HERE.with(|c| c.set(v));
}

/// (r927) The first `n` of the queue that may be taken now, out of it, the queue's order kept in both: with a build running, only
/// those whose cell is in the world the region has (`ground`); with none, any.
fn take_grounded(queue: &mut Vec<(Entity, u32, u32)>, n: usize, building: bool, world: u32, ground: &BTreeSet<CellKey>) -> Vec<(Entity, u32, u32)> {
    let mut batch = Vec::new();
    queue.retain(|q| {
        let ready = !building || ground.contains(&CellKey::at(world, [q.0.pos.x, q.0.pos.y, q.0.pos.z]));
        let take = ready && batch.len() < n;
        if take {
            batch.push(q.clone());
        }
        !take
    });
    batch
}

/// (mq-run round 261) What the schedule said of an actor a loading cell asked about.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Sched {
    /// it has the actor in another space or an unloaded cell now: not adopted here
    Elsewhere,
    /// it could not place the actor (the why says what is OPEN): a placed actor is adopted at its placed spot, as before
    Unplaced,
}

/// Why an actor is not driven (main.rs: fights' and the story's).
pub type Skip<'a> = &'a dyn Fn(u32, u32) -> Option<String>;

/// (mq-run round 258, `SK_ENABLE_FROM_DATA`, default on; 0: off, as before) an exterior actor no site file names is decided by the game's
/// data as the server's story has it (`on_stream`'s `enabled`), not left to the games' engines. In-game census before (batch-1203-0025,
/// -0234, -0343): the largest class of game-run NPCs, 20-28 a census line on average in Whiterun, Kynesgrove and Riften, every one of
/// the 204 seen decided by the data (201 not Initially Disabled, 72 with an enable parent).
pub fn enable_from_data() -> bool {
    std::env::var("SK_ENABLE_FROM_DATA").map_or(true, |v| v != "0")
}

/// (r634, `SK_REGION_FOES`, default on; "0" off: as before) A foe of the players by its base is adopted by its streamed exterior's region
/// like any placed actor: the region runs its packages (a bandit's sandbox at his camp, a wolf's wander, an ambusher's wait) while no
/// fight has it, and its fight stays fights.rs's (main.rs `tick_server_foes`: the server's detection of a player starts it, the region
/// lets it go, `take`). Before r634 the region refused every such actor ("a foe of the players: its fights are fights.rs's"), and nobody
/// on the server moved it out of a fight: each was the reporting game's engine's (`npc own:` in the gym, build 413: 63, 59 and 163
/// turns in legs 05, 04 and 09, the largest class of game-run NPCs). That refusal dates from before the server detected players itself
/// (r609/r613): a foe's fight began only when a game's engine reported combat, so the engine had to run it.
pub const REGION_FOES: &str = "SK_REGION_FOES";

/// (r637) SK_REGION_TAKES_BACK (default ON; "0" = off): a foe an exterior region had goes back to it when his fight hands him back calm
/// (`give_back`), not to the next game that reports him.
pub fn region_takes_back_on() -> bool {
    std::env::var("SK_REGION_TAKES_BACK").map_or(true, |v| v != "0")
}

pub fn region_foes_on() -> bool {
    std::env::var(REGION_FOES).map_or(true, |v| v != "0")
}

/// (r637) SK_REGION_HOLD (default ON; "0" = off): a game's first claim of an actor in a streamed exterior whose region the server is about
/// to bring up (the reporter stands in that worldspace, the stream covers it, the server's exterior NPCs are on, no region yet) is held,
/// not granted, for at most `REGION_HOLD_S` from the space's first held claim. Leg 04 (batch-1211-1137/bd30cd47-1): after the fresh-server
/// restart all 18 "no server region in its space" hand-overs came before `a region for x-0000003C` (the games' first batches beat the
/// stream's first cell load), and each made a game the actor's owner (three of them then the fights' by "its owner's engine has it
/// fighting").
pub fn region_hold_on() -> bool {
    std::env::var("SK_REGION_HOLD").map_or(true, |v| v != "0")
}

/// (r637) How long first claims in a streamed exterior wait for its region (seconds of the server's running time). A server rule, not the
/// engine's: leg 04's region came within the server's first second of running time; 20 s covers a loaded machine's slow first load. Past
/// it the claims are granted as before (and said).
pub const REGION_HOLD_S: f64 = 20.0;

/// (r637) Hold this first claim (`hold_first_claim`'s verdict)?
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RegionHold {
    /// not a case for the hold: the usual claim rules
    No,
    /// held: no game owns it; its region is coming
    Hold,
    /// held for `REGION_HOLD_S` and still no region: granted as before
    Expired,
}

/// (r637) `first_claim`: no game owns the actor yet. `streamed_exterior`: the batch's space is a worldspace the stream covers and the
/// reporter stands in it. `region_on`: the server's exterior NPCs are on (streamnpcs `active`). `has_region`: the space's region exists.
/// `held_since`: when this space's first claim was first held.
pub fn hold_first_claim(on: bool, first_claim: bool, streamed_exterior: bool, region_on: bool, has_region: bool, held_since: Option<f64>, now: f64) -> RegionHold {
    if !on || !first_claim || !streamed_exterior || !region_on || has_region {
        return RegionHold::No;
    }
    match held_since {
        Some(t) if now - t >= REGION_HOLD_S => RegionHold::Expired,
        _ => RegionHold::Hold,
    }
}

/// (r634) The exterior regions' refusal by the fights' rule (main.rs' `skip`, before the story's alias rule): one a fight drives now is
/// the fight's; a foe of the players by its base is refused only with `region_foes` off (the old rule).
pub fn fight_skip(fight_has: bool, hostile_base: bool, region_foes: bool) -> Option<&'static str> {
    if fight_has {
        Some("a fight has it (fights.rs)")
    } else if hostile_base && !region_foes {
        Some("a foe of the players: its fights are fights.rs's")
    } else {
        None
    }
}

/// Whether a streamed cell's actor is on (`on_stream`).
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Start {
    /// adopted (its package decided by the server)
    On,
    /// its site file has it off at the start: never shown by the server
    OffAtStart,
    /// (round 258) no site file names it and the server's story has it disabled now: not adopted, asked again at the cell's next load
    OffNow,
    /// nobody says: left to the games' engines (the census's "no site file says whether it is enabled at the start")
    Unknown,
}

/// The site file first; with none, (mq-run round 258, `from_data`) the game's data as the server's story has it now (the engine's rule:
/// a reference is enabled unless its record is Initially Disabled, its enable parent's state says otherwise (XESP, flag 0x1 the
/// opposite), or a script disabled it).
pub fn start_of(site: Option<bool>, data: Option<bool>, from_data: bool) -> Start {
    match (site, data) {
        (Some(true), _) => Start::On,
        (Some(false), _) => Start::OffAtStart,
        (None, Some(true)) if from_data => Start::On,
        (None, Some(false)) if from_data => Start::OffNow,
        (None, _) => Start::Unknown,
    }
}

/// (mq-run round 267) The adoption decision's borrowed state (`on_stream`'s cell loads and its time-based re-ask share `ask_one`).
struct Asking<'a, 'b> {
    parked: &'a BTreeMap<u32, (Entity, u32, u32, u32)>,
    taken: &'a BTreeSet<u32>,
    /// (r854) who an interior's region has, or who is away behind a load door
    inside: &'a BTreeSet<u32>,
    scheduled: &'a mut BTreeMap<u32, (String, Sched)>,
    elsewhere_at: &'a mut BTreeMap<u32, (u32, [f32; 3])>,
    noted: &'a mut BTreeSet<u32>,
    sched_log: &'a mut (usize, usize, Vec<String>),
    log: &'a mut Vec<String>,
    /// (r963) SK_LATE_ENABLED_ADOPT, and the story's places
    late: bool,
    places: &'a BTreeMap<u32, (u32, [f32; 3])>,
    enabled: &'b dyn Fn(u32) -> Option<bool>,
}

impl Asking<'_, '_> {
    /// (r1122) Where the schedule has an actor it has elsewhere (a place it knows; one with none is not recorded).
    fn elsewhere(&mut self, form: u32, sp: &crate::schedule::Spot) {
        match sp.pos {
            Some(p) => self.elsewhere_at.insert(form, (space_form(sp.space), p)),
            None => self.elsewhere_at.remove(&form),
        };
    }

    /// Driven, queued, parked, taken by a fight or filed as the games' already: never asked twice (one actor, one place).
    fn known(&self, r: &SpaceRegion, form: u32) -> bool {
        r.region.driven(form) || r.off.contains_key(&form) || r.queue.iter().any(|q| q.0.form == form) || self.parked.contains_key(&form) || self.taken.contains(&form) || self.inside.contains(&form) || r.region.legacy.contains_key(&form)
    }
}

/// One actor asked by a loading cell `k` of worldspace `w` (or by the re-ask): with the schedule's `spot`, one it has in a loaded cell of
/// the space is queued at its spot, one it has elsewhere is not (filed), one it cannot place is queued where placed if placed in `k`.
#[allow(clippy::too_many_arguments)]
fn ask_one(c: &mut Asking, a: &mut Actor, spot: Option<Result<crate::schedule::Spot, String>>, placed_here: bool, w: u32, k: &CellKey, loaded: &[CellKey], r: &mut SpaceRegion, shared: &mut Shared) {
    // (r854) whether he is on at the start is his placed cell's site file's, wherever the schedule has him (the second garrison of a town,
    // off in its site files, stays off at the posts of the first)
    let home = if placed_here || !crate::streamnpcs::stream_doors_on() { *k } else { shared.world_data.cell_world.get(&a.cell).map_or(*k, |&pw| CellKey::at(pw, a.pos)) };
    if let Some(spot) = spot {
        // the server's schedule decides where it is now (schedule.rs: the engine's low-process rule)
        match spot {
            Ok(sp) if sp.space == crate::schedule::Space::Exterior(w) && sp.pos.is_some_and(|p| loaded.contains(&CellKey::at(w, p))) => {
                // (round 263) adopted at its spot whichever loaded cell asked (once: `known`), not only from the spot's own cell
                let p = sp.pos.unwrap();
                if (a.pos, a.cell) != (p, sp.cell) {
                    c.sched_log.0 += 1;
                }
                (a.pos, a.cell) = (p, if sp.cell != 0 { sp.cell } else { a.cell });
                c.scheduled.remove(&a.form);
                // (round 267) a leg with no navmesh path was walked as the straight line: said once per actor
                if let Some(n) = sp.note.as_ref().filter(|_| c.noted.insert(a.form)) {
                    c.log.push(format!("stream: npcs: {:08X} placed by the schedule (package {:08X}): {n}", a.form, sp.pkg));
                }
            }
            Ok(sp) => {
                if placed_here || c.scheduled.get(&a.form).is_none_or(|x| x.1 != Sched::Elsewhere) {
                    c.sched_log.1 += 1;
                }
                c.elsewhere(a.form, &sp);
                c.scheduled.insert(a.form, (format!("{} by {:08X}{}", sp.space.name(), sp.pkg, if sp.arrived { "" } else { " (on the way)" }), Sched::Elsewhere));
                return;
            }
            Err(why) => {
                if c.sched_log.2.len() < 6 && !c.scheduled.contains_key(&a.form) {
                    c.sched_log.2.push(format!("{:08X}: {}", a.form, why.chars().take(90).collect::<String>()));
                }
                c.scheduled.insert(a.form, (why, Sched::Unplaced));
                if !placed_here {
                    return;
                }
            }
        }
    }
    let data = (c.enabled)(a.form);
    if c.late && data == Some(false) {
        // (r963) the story has it disabled now: remembered, asked again when the story enables it (`on_stream`)
        let e = Entity::new(a.form, Kind::Npc, a.form, Vec3::new(a.pos[0], a.pos[1], a.pos[2]), a.yaw);
        r.off.insert(a.form, Off { e, base: a.base, cell: a.cell, story_at: c.places.get(&a.form).copied() });
        return;
    }
    // (r963) and when the story has it enabled, the site file's start state is history
    let site = if c.late && data == Some(true) { None } else { shared.starts.on(&home, a.form) };
    match start_of(site, data, enable_from_data()) {
        Start::On => {}
        Start::OffAtStart => {
            r.region.legacy.insert(a.form, "disabled at the start (an enable parent, a garrison not there yet): never shown by the server".into());
            return;
        }
        Start::OffNow => return,
        Start::Unknown => {
            r.region.legacy.insert(a.form, "no site file says whether it is enabled at the start: left to the games".into());
            return;
        }
    }
    r.queue.push((Entity::new(a.form, Kind::Npc, a.form, Vec3::new(a.pos[0], a.pos[1], a.pos[2]), a.yaw), a.base, a.cell));
}

/// (r1061, `alias_package_first_on`) The streamed region that drives `f` gives him to his space's alias region when the engine's selection
/// takes a package of his quest's alias (told to that region by `hand_story` in this pass) and that region runs it. The log line.
fn hand_over(regions: &mut BTreeMap<u32, SpaceRegion>, ints: &mut crate::interiors::Interiors, not_over: &mut BTreeMap<u32, u32>, f: u32, base: u32) -> Option<String> {
    let (&w, r) = regions.iter_mut().find(|(_, r)| r.region.driven(f))?;
    let to = ints.regions.get_mut(&w).filter(|to| to.driven_npcs().len() < crate::interiors::MAX_ACTORS)?;
    let stack = to.alias_packages.get(&f).filter(|s| !s.is_empty())?.clone();
    let (pkg, name) = to.procedure_of(f, base, w, &stack).ok().filter(|x| stack.contains(&x.0))?;
    if not_over.get(&f) == Some(&pkg) {
        return None;
    }
    let was = r.region.package_now(f).unwrap_or(0);
    let (e, base, cell) = r.region.release(f)?;
    let at = e.pos;
    match ints.take_over(&e, base, w, &Ok(name)) {
        crate::interiors::Driver::Region(_) => {
            not_over.remove(&f);
            Some(format!("interiors: {f:08X}: region (his quest's package {pkg:08X} ranks above his own {was:08X}: from the streamed region where he stood, ({:.0}, {:.0}, {:.0}); SK_ALIAS_PACKAGE_FIRST)", at.x, at.y, at.z))
        }
        d => {
            not_over.insert(f, pkg);
            r.queue.push((e, base, cell));
            Some(format!("interiors: {f:08X}: his quest's package {pkg:08X} ranks above his own {was:08X}, and his alias region does not take him: {d:?}: the streamed region keeps him"))
        }
    }
}

impl StreamNpcs {
    /// (r900, `SK_REASK_ON_PICK`) The server's picks of `refs` landed (rolled or found in the ledger): a region that refused one of them
    /// for its unrolled pick asks again at its next update. Returns how many waited.
    pub fn picks_landed(&mut self, refs: &[u32]) -> usize {
        if refs.is_empty() || !reask_on_pick_on() {
            return 0;
        }
        let landed: BTreeSet<u32> = refs.iter().copied().collect();
        let mut n = 0;
        for r in self.regions.values_mut() {
            let k = r.retry.iter().filter(|e| landed.contains(&e.0.form)).count();
            if k > 0 {
                n += k;
                r.retry_at = f64::NEG_INFINITY;
            }
        }
        n
    }

    pub fn new(cfg: Cfg, shared: Option<Shared>) -> StreamNpcs {
        StreamNpcs { seen_away: BTreeSet::new(), goals: BTreeMap::new(), door_asks: BTreeMap::new(), door_said: BTreeMap::new(), cfg, shared, pending: None, regions: BTreeMap::new(), activations: Vec::new(), seats_loaded: Vec::new(), hold: BTreeSet::new(), hunts: Vec::new(), parked: BTreeMap::new(), parked_story: BTreeMap::new(), taken: BTreeSet::new(), taken_from: BTreeMap::new(), changed: false, story_places: BTreeMap::new(), told: Vec::new(), adopted: 0, moved: BTreeMap::new(), sched: None, sched_job: None, sched_cross_only: false, scheduled: BTreeMap::new(), elsewhere_at: BTreeMap::new(), sched_run: BTreeSet::new(), by_schedule: 0, reask_at: None, reask_left: Vec::new(), reasked: 0, reask_us: 0, noted: BTreeSet::new(), hour: None, facts_at: None, interiors: None, held_off: BTreeMap::new(), away: BTreeMap::new(), roaming: BTreeMap::new(), alias_let_go: Vec::new(), away_alias_over: None, not_over: BTreeMap::new(), windows: BTreeMap::new(), ways: BTreeMap::new(), away_at: None, were_loaded: BTreeSet::new() }
    }

    /// The shared data built on a thread (`Shared::parts`); until it is done nothing is driven (the games keep their NPCs).
    pub fn building(cfg: Cfg, job: std::thread::JoinHandle<(Option<String>, WorldData, Starts)>) -> StreamNpcs {
        let cross = cfg.cross_world;
        let mut n = StreamNpcs::new(cfg, None);
        n.pending = Some(job);
        if crate::schedule::on() || cross {
            // (r792) with SK_CROSS_WORLD_NPCS alone the schedule decides only the actors placed in another worldspace
            n.sched_cross_only = !crate::schedule::on();
            n.sched_job = Some(std::thread::spawn(crate::schedule::Schedules::installed));
        }
        n
    }

    /// (round 267) The world clock's game hour before `on_stream` (main.rs: the sim's), so a region made by this update starts at it.
    pub fn set_hour(&mut self, hour: Option<f64>) {
        self.hour = hour.or(self.hour);
    }

    /// (round 261) The schedule to use (tests; the server builds the installed one on a thread).
    pub fn set_schedules(&mut self, s: crate::schedule::Schedules) {
        self.sched = Some(s);
        self.sched_cross_only = false;
    }

    /// (r792) The schedule for `SK_CROSS_WORLD_NPCS` alone (tests; the server's `building` with the switch on and `SK_SCHEDULE` off): it
    /// decides only the actors placed in another worldspace than the loading cell's.
    pub fn set_cross_world_schedules(&mut self, s: crate::schedule::Schedules) {
        self.sched = Some(s);
        self.sched_cross_only = true;
    }

    /// Take the built data when its thread is done. True when it just arrived.
    fn collect(&mut self) -> bool {
        if !self.pending.as_ref().is_some_and(|j| crate::journal::ready("stream-npcs", || j.is_finished())) {
            return false;
        }
        match self.pending.take().unwrap().join() {
            Ok((packages, world_data, mut starts)) => {
                starts.moved = self.moved.clone();
                self.shared = Some(Shared { packages: packages.map(Rc::new), world_data, starts });
                true
            }
            Err(_) => false,
        }
    }

    /// --seed-saves: the actors the saves moved to another cell (WorldStream::seed_actors), each with its placed cell.
    pub fn seed_moved(&mut self, moved: &[(u32, CellKey)]) {
        self.moved = moved.iter().copied().collect();
        if let Some(s) = self.shared.as_mut() {
            s.starts.moved = self.moved.clone();
        }
    }

    /// (mq-run round 278) The loaded interiors' step (main.rs, once a second): a region for each interior a player is in (built off the
    /// tick thread), and each story-alias actor near the party decided -- a hold, the region, or its game (`Interiors::drive`, the rule
    /// `interiors::region_takes_alias`). `near`: (actor, base, the story's place, held, its procedure). Log lines.
    /// `story`: (round 526) the story whose facts the regions' package conditions read (`Interiors::hand_story`).
    pub fn tick_interiors(&mut self, party_spaces: &[u32], stages: &BTreeMap<u32, u16>, clock: bool, near: Vec<(u32, u32, Option<(u32, [f32; 3])>, bool, Result<String, String>)>, story: Option<&crate::story::Story>) -> Vec<String> {
        let hour = self.hour;
        self.alias_let_go.clear(); // (class AT: this pass's alone)
        let Some(ints) = self.interiors.as_mut() else { return Vec::new() };
        if let Some(s) = self.shared.as_ref().filter(|_| ints.ext_objects.is_empty()) {
            ints.ext_objects = s.world_data.ext_objects.clone(); // (r849)
            ints.places = s.world_data.places.clone();
        }
        let before = ints.driven_forms();
        let g = crate::runclock::span("interiors_sync"); // (r807: the parts of a stalled pass)
        let mut log = ints.sync(party_spaces, stages, clock, hour);
        drop(g);
        if stream_doors_on() {
            // (r854) a region that ended had actors who are not its cell's own: they are away there (its residents are offered again)
            for &f in before.iter().filter(|&&f| ints.driver(f).is_none()) {
                let (Some(&base), Some((space, pos))) = (self.roaming.get(&f), ints.released_place(f)) else { continue };
                let at = crate::interiors::Through { form: f, base, pkg: 0, space, pos, yaw: 0.0, stack: Vec::new(), refs: Vec::new() };
                self.away.insert(f, Away { at });
            }
            if let Some(st) = story {
                ints.hand_locks(st);
            }
        }
        // (r1070, SK_AWAY_ALIAS_OVER) who went through a door on a quest's package, and no running quest's alias holds him now
        if let Some(st) = story.filter(|_| self.away_alias_over.unwrap_or_else(away_alias_over_on)) {
            for (f, a) in self.away.iter_mut().filter(|(f, a)| !a.at.stack.is_empty() && !st.in_alias(**f)) {
                (a.at.stack, a.at.pkg) = (Vec::new(), 0);
                log.push(format!("stream: npcs: {f:08X}: behind a load door on a quest's package, and no running quest's alias holds him now: his own schedule and the streamed region have him (SK_AWAY_ALIAS_OVER)"));
            }
        }
        let g = crate::runclock::span("interiors_hand_story");
        let mut near = near;
        if let Some(st) = story.filter(|_| crate::norun::disabled_no_driver_on()) {
            near.retain(|n| st.ref_enabled(n.0)); // (r1002, SK_DISABLED_NO_DRIVER)
            log.extend(let_go_disabled(ints, st));
        }
        if let (true, Some(st), Some(s)) = (stream_doors_on(), story, self.sched.as_ref().filter(|_| self.cfg.cross_world)) {
            // (r854) who stands in this interior by his schedule though placed outside (Dragonsreach's guards): offered as its residents
            // are, unless any region, queue or list of the server has him already
            let h = hour.unwrap_or(10.0) as f32;
            let cells: Vec<u32> = ints.regions.keys().copied().filter(|&c| ints.is_interior(c)).collect();
            for c in cells {
                for &f in s.by_interior.get(&c).into_iter().flatten() {
                    let known = ints.driver(f).is_some() || self.away.contains_key(&f) || self.parked.contains_key(&f) || self.taken.contains(&f) || near.iter().any(|n| n.0 == f);
                    let home = s.atlas.place_of_ref(f).and_then(|(sp, p, _)| match sp {
                        crate::schedule::Space::Exterior(pw) => Some(CellKey::at(pw, p)),
                        _ => None,
                    });
                    let off = home.zip(self.shared.as_mut()).is_some_and(|(h, sh)| sh.starts.on(&h, f) == Some(false));
                    if off {
                        self.held_off.entry(f).or_insert_with(|| format!("disabled at the start (its placed cell's site file): not sent to its post in {c:08X}"));
                    }
                    if known || off || self.regions.values().any(|r| r.region.driven(f) || r.queue.iter().any(|q| q.0.form == f)) || st.in_alias(f) || st.is_dead(f) || !st.ref_enabled(f) {
                        continue;
                    }
                    let facts = sk_sim::worlddata::StoryFacts { vm_vars: st.vm_vars(&s.wants_of(f)), stages_done: st.stages_done(), talked: None, completed: Some(st.completed_quests()) };
                    let spot = cross_world_spot(s, self.sched_cross_only, s.spot_with(f, stages, Some(&facts), h));
                    let Ok((sp, p)) = spot.and_then(|sp| sp.pos.map(|p| (sp, p)).ok_or_else(String::new)) else { continue };
                    if sp.space != crate::schedule::Space::Interior(c) {
                        continue;
                    }
                    let base = s.atlas.actors.get(&f).copied().unwrap_or(0);
                    let Some(proc) = ints.regions.get_mut(&c).map(|r| r.procedure_of(f, base, c, &[]).map(|x| x.1)) else { continue };
                    ints.note_crossed(f, c, p);
                    self.roaming.insert(f, base);
                    near.push((f, base, Some((c, p)), false, proc));
                }
            }
        }
        if let Some(st) = story {
            let offered: Vec<(u32, Option<(u32, [f32; 3])>)> = near.iter().map(|n| (n.0, n.2)).collect();
            ints.hand_story(st, &offered);
        }
        drop(g);
        let _g = crate::runclock::span("interiors_drive");
        // (r628) an exterior alias region lets go of the actors not offered now; an actor a streamed exterior's region already drives
        // (adopted before its quest ran) stays that region's (the server's either way; the story's take-back is main.rs')
        let offered: BTreeSet<u32> = near.iter().map(|n| n.0).collect();
        for (f, c, _) in ints.release_unoffered_exterior(&offered) {
            log.push(format!("interiors: {f:08X}: let go by exterior {c:08X}'s alias region (no longer a running quest's alias near the party)"));
            self.alias_let_go.push(f); // (class AT: main.rs offers it to the story's walks in this pass)
            // (r1061, SK_REGION_ONE_DRIVER) no quest has him now: the streamed region asks him again once he is held standing (`readopt`)
            if let Some(r) = self.regions.get_mut(&c).filter(|r| one_driver_on() && story.is_some_and(|st| !st.running_quests().into_iter().any(|q| st.alias_holders(q).iter().any(|h| h.1 == f))) && !r.region.driven(f)) {
                r.region.legacy.entry(f).or_insert_with(|| ALIAS_HELD_WHY.into());
            }
        }
        if alias_package_first_on() {
            for (f, base, _, held, _) in &near {
                if let Some(l) = (!*held && !self.hold.contains(f)).then(|| hand_over(&mut self.regions, ints, &mut self.not_over, *f, *base)).flatten() {
                    log.push(l);
                    self.changed = true;
                }
            }
        }
        let streamed: BTreeSet<u32> = self.regions.values().flat_map(|r| r.region.driven_npcs()).collect();
        for (f, base, place, held, proc) in near {
            if self.taken.contains(&f) || streamed.contains(&f) || self.parked.contains_key(&f) && self.roaming.contains_key(&f) {
                continue;
            }
            let was = ints.driver(f);
            let d = ints.drive(f, base, place, held, &proc);
            let now = ints.driver(f);
            if now.is_some() {
                self.away.remove(&f); // (r854) one writer
                if one_driver_on() {
                    // (r1061) and nothing of a streamed region's is left to adopt him again
                    self.parked.remove(&f);
                    for r in self.regions.values_mut() {
                        r.queue.retain(|q| q.0.form != f);
                        r.retry.retain(|q| q.0.form != f);
                    }
                }
            }
            // (round 369) a refusal that changes no driver is said too, once a reason: a game-run NPC's cause is in the log
            let refused = match &d { crate::interiors::Driver::Nobody(why) => Some(why.as_str()), _ => None };
            if ints.refusal_news(f, refused) || was != now {
                log.push(format!("interiors: {f:08X}: {}", match &d { crate::interiors::Driver::Nobody(why) => format!("no driver: {why}"), d => d.class().to_string() }));
            }
        }
        if ints.driven_forms() != before {
            self.changed = true;
        }
        ints.handed_back.clear(); // (r1090: this pass was theirs; one it refused is the kept list's from here)
        log
    }

    /// (r1002, norun.rs `SK_DISABLED_NO_DRIVER`) The story just disabled something: the alias and interior regions let it go now, not at
    /// their next once-a-second pass (the streamed regions' own actors: `on_stream`, r963). Log lines.
    pub fn story_disabled(&mut self, st: &crate::story::Story) -> Vec<String> {
        let Some(ints) = self.interiors.as_mut().filter(|_| crate::norun::disabled_no_driver_on()) else { return Vec::new() };
        let log = let_go_disabled(ints, st);
        self.changed |= !log.is_empty();
        log
    }

    /// (round 278) The census: why an interior's actor is not the server's (its region is being built, the cap, none).
    pub fn interior_why(&self, space: u32) -> Option<&'static str> {
        let i = self.interiors.as_ref()?;
        if !i.is_interior(space) {
            return None;
        }
        Some(if i.regions.contains_key(&space) { "its interior's region has not taken it (the hand-over's rule)" } else if i.is_building(space) { "its interior's region is being built" } else { "no region for its interior (the cap, or no player there)" })
    }

    pub fn active(&self) -> bool {
        self.cfg.on && (self.shared.is_some() || self.pending.is_some() || self.interiors.is_some())
    }

    pub fn describe(&self) -> String {
        match (&self.shared, self.cfg.on) {
            (_, false) => "off (--no-stream-npcs)".into(),
            (None, true) if self.pending.is_some() => "on: building the exteriors' data (a thread); nothing is driven until it is done".into(),
            (None, true) => "on, but no world stream or world data: nothing driven".into(),
            (Some(s), true) => format!(
                "on: the streamed exteriors' NPCs run in a region per space ({} packages, {} world facts' references); {} adopted per update, at most {} a space",
                if s.packages.is_some() { "with" } else { "no" },
                s.world_data.ref_pos.len(),
                self.cfg.adopt_budget,
                self.cfg.max_npcs
            ),
        }
    }

    pub fn driven(&self, form: u32) -> bool {
        self.exterior_driven(form) || self.interior_driven(form)
    }

    /// (r1004) simhost `Region::package_flags_now` in whichever region has `form`.
    pub fn package_flags_now(&self, form: u32) -> Option<u16> {
        self.regions.values().find_map(|r| r.region.package_flags_now(form)).or_else(|| self.interiors.as_ref()?.package_flags_now(form))
    }

    /// (r849) What the server has `form` doing, in whichever region drives it: its space, its place, the words, whether it is something.
    pub fn doing(&self, form: u32) -> Option<(u32, ([f32; 3], String, bool))> {
        self.regions.iter().find_map(|(&w, r)| Some((w, r.region.doing(form)?))).or_else(|| self.interiors.as_ref()?.doing(form))
    }

    /// (r989, tests) Who holds `seat`'s markers in the region that drives `form`.
    pub fn seat_users(&self, form: u32, seat: u32) -> Vec<u32> {
        let streamed = self.regions.values().map(|r| &r.region).find(|r| r.driven(form));
        let inside = || self.interiors.as_ref().and_then(|i| i.regions.values().find(|r| r.driven(form)));
        streamed.or_else(inside).map_or(Vec::new(), |r| r.marker_users(seat))
    }

    /// (r989, tests) What `form`'s Sandbox may do and where it looks, in whichever region drives it (`Region::sandbox_state`).
    pub fn sandbox_state(&self, form: u32) -> Option<(u32, sk_sim::ai::sandbox::Location, Vec<u32>, bool)> {
        self.regions.values().find_map(|r| r.region.sandbox_state(form)).or_else(|| self.interiors.as_ref()?.regions.values().find_map(|r| r.sandbox_state(form)))
    }

    /// (r927) The marker a patrolling NPC of a streamed exterior or an interior is at or walking to, and whether it has stopped there (tests).
    pub fn patrol_node(&self, form: u32) -> Option<(u32, bool)> {
        self.regions.values().find_map(|r| r.region.patrol_node(form)).or_else(|| self.interiors.as_ref()?.regions.values().find_map(|r| r.patrol_node(form)))
    }

    /// (r945) The path a patrolling NPC is walking, for a diagnosis (tests).
    pub fn patrol_walk(&self, form: u32) -> Option<String> {
        self.regions.values().find_map(|r| r.region.patrol_walk(form)).or_else(|| self.interiors.as_ref()?.regions.values().find_map(|r| r.patrol_walk(form)))
    }

    /// (r607) A streamed exterior's region drives it.
    pub fn exterior_driven(&self, form: u32) -> bool {
        self.regions.values().any(|r| r.region.driven(form))
    }

    /// (r607) An interior region drives it.
    pub fn interior_driven(&self, form: u32) -> bool {
        self.interiors.as_ref().is_some_and(|i| i.driver(form).is_some())
    }

    /// (mq-run round 258) Why an actor a game reports in exterior `world` is neither driven nor filed as its games' (`legacy`): the census's
    /// "an exterior actor the region has not adopted", split by cause. `placed`: the bank cell world.txt (or the seed saves) places it in.
    /// It is kept, standing where the server has it (norun.rs), and no game may run it: this is the reason the kept line gives.
    pub fn unadopted_why(&self, form: u32, world: u32, placed: Option<CellKey>, loaded: &[CellKey]) -> &'static str {
        if self.parked.contains_key(&form) {
            return "parked: its cell unloaded";
        }
        if self.taken.contains(&form) {
            return "a fight took it";
        }
        if self.away.contains_key(&form) {
            return "the server has it behind a load door";
        }
        if self.regions.get(&world).is_some_and(|r| r.queue.iter().any(|q| q.0.form == form)) {
            return "queued: the space's cap or the adoption budget";
        }
        if self.regions.get(&world).is_some_and(|r| r.off.contains_key(&form)) {
            return "the server's story has it disabled, or in another space";
        }
        // (round 261) the schedule's verdict when it was asked: a game showing an actor the schedule has elsewhere is a desync to chase
        match self.scheduled.get(&form).map(|s| s.1) {
            Some(Sched::Elsewhere) => return "the server's schedule has it elsewhere now (a game's engine walked it here)",
            Some(Sched::Unplaced) => return "the server could not place it by schedule",
            None => {}
        }
        match placed {
            None => "not a placed actor (a spawned or leveled one)",
            Some(k) if k.is_interior() => "placed in an interior: the engine's own AI (its schedule) brought it out",
            Some(k) if k.world != world => "placed in another worldspace",
            Some(k) if !loaded.contains(&k) => "its placed cell is not loaded by the stream",
            Some(_) => "its placed cell is loaded, not adopted yet",
        }
    }

    /// (r634) The census's class (`npc own:`, `npc census:`; main.rs `npc_run_class`) of an actor a game reports in exterior `world`,
    /// which has a region, that the server does not drive: filed as its games' with the region's reason, or not adopted (`unadopted_why`).
    pub fn exterior_class(&self, form: u32, world: u32, placed: Option<CellKey>, loaded: &[CellKey]) -> String {
        match self.regions.get(&world).and_then(|r| r.region.legacy.get(&form)) {
            Some(r) => format!("the region: {}", r.chars().take(70).collect::<String>()),
            None => format!("an exterior actor the region has not adopted ({})", self.unadopted_why(form, world, placed, loaded)),
        }
    }

    /// Every driven NPC (the puppets every game is told).
    /// (r865) Whether `form` waits in a region's adoption queue (`give_back` queues the ride's NPCs there when the ride is over; the
    /// region adopts them on its next pass). Parked ones (their cells not loaded) are not queued.
    pub fn queued(&self, form: u32) -> bool {
        self.regions.values().any(|r| r.queue.iter().any(|(e, _, _)| e.form == form))
    }

    /// (r963) The actors the streamed regions know the story to have disabled, and those they drive (one may be disabled next): whose
    /// places main.rs hands over (`story_places`). (r1084) And the parked ones: the story may move one.
    pub fn off_forms(&self) -> Vec<u32> {
        let parked = self.parked.keys().copied().filter(|_| self.cfg.parked_not_lost);
        self.regions.values().flat_map(|r| r.off.keys().copied().chain(r.region.driven_npcs())).chain(parked).collect()
    }

    /// (r1084, `parked_not_lost_on`) Where the server has an actor its region parked: where the region left it, unless the story has moved
    /// it since (`story`: its place there now). None: not parked, moved out by the story, or the switch off.
    pub fn parked_place(&self, form: u32, story: Option<(u32, [f32; 3])>) -> Option<(u32, [f32; 3])> {
        let (e, _, _, w) = self.parked.get(&form).filter(|_| self.cfg.parked_not_lost)?;
        let moved = self.parked_story.get(&form).is_some_and(|was| story.is_some_and(|now| now != *was));
        (!moved).then_some((*w, [e.pos.x, e.pos.y, e.pos.z]))
    }

    /// (r1122, `kept_by_schedule_on`) Where the schedule has an actor that its placed space's region was asked for and did not take because
    /// the schedule has it in another space. `moved`: the story moved it from where the data places it (story.rs `story_has_moved`): not the
    /// schedule's to place. None: adopted or queued since, in the same space, no known place, or the switch off.
    pub fn scheduled_away(&self, form: u32, moved: bool) -> Option<(u32, [f32; 3])> {
        if moved || !self.cfg.kept_by_schedule || self.scheduled.get(&form).is_none_or(|s| s.1 != Sched::Elsewhere) || self.driven(form) || self.queued(form) {
            return None;
        }
        let (at, home) = (*self.elsewhere_at.get(&form)?, self.sched.as_ref()?.atlas.place_of_ref(form)?.0);
        (at.0 != space_form(home)).then_some(at)
    }

    /// (r1122) The schedule is `form`'s driver from now: the engine's low-process rule (schedule.rs `spot_with`) for one in a space no player
    /// is in. `on_stream` asks it again every `REASK_MINUTES` of game time for the package and place he has then. Only one it has placed.
    pub fn schedule_take(&mut self, form: u32) {
        if self.elsewhere_at.contains_key(&form) {
            self.sched_run.insert(form);
        }
    }

    /// (r1122) Whom the schedule runs.
    pub fn schedule_forms(&self) -> Vec<u32> {
        self.sched_run.iter().copied().collect()
    }

    /// (r1122) Where the schedule has one it runs now.
    pub fn schedule_place(&self, form: u32) -> Option<(u32, [f32; 3])> {
        self.sched_run.contains(&form).then(|| self.elsewhere_at.get(&form).copied()).flatten()
    }

    /// (r1122) The schedule lets `form` go: a region has him, a player is there, or he is not the schedule's any more.
    pub fn schedule_leaves(&mut self, form: u32) {
        self.sched_run.remove(&form);
    }

    /// (r1084, `parked_not_lost_on`) Parked ones the story moved are parked there; one whose cell is loaded is queued for its region. One
    /// the region may not have now (`skip`: a fight's, a held alias's, a dead one) stays parked.
    /// A cell that comes in this update asks for its own parked ones (`on_stream`, "cells that came").
    fn wake_parked(&mut self, said: &Said, ws: &dyn StreamView, skip: Skip, log: &mut Vec<String>) {
        let inside: BTreeSet<u32> = self.away.keys().copied().chain(self.interiors.iter().flat_map(|i| i.driven_forms())).collect();
        self.parked_story.retain(|f, _| self.parked.contains_key(f));
        let mut wake = Vec::new();
        let loaded: BTreeMap<u32, BTreeSet<CellKey>> = self.regions.keys().map(|&w| (w, ws.loaded(Space::Exterior(w)).into_iter().filter(|k| !said.came.iter().any(|c| c.1 == *k)).collect())).collect();
        for (&f, p) in self.parked.iter_mut() {
            if let Some(&now) = self.story_places.get(&f) {
                let was = *self.parked_story.entry(f).or_insert(now);
                if was != now {
                    if now.0 != p.3 {
                        continue; // (in another space: that space's driver's; `parked_place` no longer answers for it)
                    }
                    p.0.pos = Vec3::new(now.1[0], now.1[1], now.1[2]);
                    self.parked_story.insert(f, now);
                    log.push(format!("stream: npcs: {f:08X} is parked, and the story moved it to ({:.0}, {:.0}, {:.0}): parked there (SK_PARKED_NOT_LOST)", now.1[0], now.1[1], now.1[2]));
                }
            }
            let k = CellKey::at(p.3, [p.0.pos.x, p.0.pos.y, p.0.pos.z]);
            if loaded.get(&p.3).is_some_and(|l| l.contains(&k)) && !self.taken.contains(&f) && !inside.contains(&f) && skip(f, p.1).is_none() {
                wake.push(f);
            }
        }
        for f in wake {
            let (e, base, cell, w) = self.parked.remove(&f).unwrap();
            self.parked_story.remove(&f);
            if let Some(r) = self.regions.get_mut(&w).filter(|r| !r.region.driven(f) && !r.queue.iter().any(|q| q.0.form == f)) {
                log.push(format!("stream: npcs: {f:08X} was parked and its cell is loaded: queued for its region (SK_PARKED_NOT_LOST)"));
                r.region.legacy.remove(&f);
                r.queue.push((e, base, cell));
            }
        }
    }

    /// (coordinator, 12-25, class AT) The actors an exterior alias region let go in the last `tick_interiors`.
    pub fn alias_let_go(&self) -> &[u32] {
        &self.alias_let_go
    }

    pub fn driven_forms(&self) -> Vec<u32> {
        let mut v: Vec<u32> = self.regions.values().flat_map(|r| r.region.driven_npcs()).collect();
        v.extend(self.interiors.iter().flat_map(|i| i.driven_forms()));
        v.sort_unstable();
        v
    }

    /// (r1061, onewriter.rs) The driven NPCs by the part that has them: the streamed exteriors' regions, and the interiors' (the alias
    /// regions among them). A form in both is streamed twice.
    pub fn driven_by_part(&self) -> (Vec<u32>, Vec<u32>) {
        (self.regions.values().flat_map(|r| r.region.driven_npcs()).collect(), self.interiors.iter().flat_map(|i| i.driven_forms()).collect())
    }

    /// Every driven NPC where it is: (form, worldspace, position) (the story's trigger volumes test them: storytrig.rs `npc_pose`).
    pub fn positions(&self) -> Vec<(u32, u32, [f32; 3])> {
        let mut v: Vec<_> = self.regions.iter().flat_map(|(&w, r)| r.region.driven_positions().into_iter().map(move |(f, p)| (f, w, p))).collect();
        v.extend(self.interiors.iter().flat_map(|i| i.positions()));
        v
    }

    /// (r634) The streamed exteriors' driven NPCs where they are: (form, worldspace, position) (main.rs `tick_server_foes`: a foe among
    /// them starts its fight on the server's detection).
    pub fn exterior_positions(&self) -> Vec<(u32, u32, [f32; 3])> {
        self.regions.iter().flat_map(|(&w, r)| r.region.driven_positions().into_iter().map(move |(f, p)| (f, w, p))).collect()
    }

    /// (r893) The streamed exteriors' driven NPCs' poses: (form, base, worldspace, position, heading) (detect.rs: the server's detection
    /// of each player outdoors).
    pub fn exterior_poses(&self) -> Vec<(u32, u32, u32, [f32; 3], f32)> {
        self.regions.iter().flat_map(|(&w, r)| r.region.driven_poses().into_iter().map(move |(f, b, p, y)| (f, b, w, p, y))).collect()
    }

    /// Where a driven NPC is: (worldspace, position).
    pub fn pos_of(&self, form: u32) -> Option<(u32, [f32; 3])> {
        let at = |r: &crate::simhost::Region| {
            if crate::detect::place_lookups_on() { r.driven_position(form) } else { r.driven_positions().into_iter().find(|(f, _)| *f == form).map(|(_, p)| p) }
        };
        self.regions.iter().find_map(|(&w, r)| at(&r.region).map(|p| (w, p))).or_else(|| self.interiors.as_ref()?.place_of(form))
    }

    /// (r792, `SK_CROSS_WORLD_NPCS`) The driven NPCs of the streamed exteriors' regions that are placed in another worldspace (the class
    /// the switch adopts), where their region has them: (form, worldspace, position). main.rs makes the story's place for each the
    /// region's (one writer, as r757's escort) and reads their own package lists for forced greets (forcegreet.rs `base_greeters`).
    /// Empty with the switch off or no schedule yet.
    pub fn cross_world_driven(&self) -> Vec<(u32, u32, [f32; 3])> {
        let Some(s) = self.sched.as_ref().filter(|_| self.cfg.cross_world) else { return Vec::new() };
        self.regions
            .iter()
            .flat_map(|(&w, r)| r.region.driven_positions().into_iter().filter(move |(f, _)| placed_in_other_world(&s.atlas, *f, w)).map(move |(f, p)| (f, w, p)))
            .collect()
    }

    /// The driven set changed (an adoption, a release): true once.
    pub fn take_changed(&mut self) -> bool {
        // only a different set is news: every `shieldkin.npc server` makes each game re-take all its puppets (the inn's too), so a
        // resend with nothing new (a region that came and went empty, a scene's load passing through a worldspace) must not happen
        if !std::mem::take(&mut self.changed) {
            return false;
        }
        let now = self.driven_forms();
        if now == self.told {
            return false;
        }
        self.told = now;
        true
    }

    /// (r869, `SK_ALIAS_END_READOPT`) The streamed region of worldspace `space` takes `form` again at `pos` / `yaw` (where the server held it)
    /// when it refused it as a running quest's alias and no alias holds it now (`in_alias` false), and its cell is loaded: queued for
    /// adoption (its own packages chosen there). True: queued.
    pub fn readopt(&mut self, ws: &dyn StreamView, form: u32, space: u32, pos: [f32; 3], yaw: f32, in_alias: bool) -> bool {
        let Some(why) = self.regions.get(&space).map(|r| r.region.legacy.get(&form).cloned()) else { return false };
        if self.regions[&space].region.driven(form) || self.regions[&space].queue.iter().any(|q| q.0.form == form) {
            return false;
        }
        let refused = readopt_wanted(why.as_deref(), in_alias);
        let loaded = ws.loaded(Space::Exterior(space));
        let here = loaded.iter().find_map(|k| ws.actors_of(k).iter().find(|a| a.form == form).copied());
        let (base, cell) = match here.filter(|_| refused) {
            Some(a) => (a.base, a.cell),
            // (r1121, SK_READOPT_PLACED_ELSEWHERE) held in a loaded cell of this space, and another space's by the data, or parked there: no
            // cell of this space ever asks for him. One this space's region refused for another reason is that reason's (its retry)
            None => {
                let nobody = |n: &Self| !in_alias && n.unclaimed(form);
                if !self.cfg.readopt_elsewhere || !loaded.contains(&CellKey::at(space, pos)) || !(refused || why.is_none() && nobody(self)) {
                    return false;
                }
                let base = match self.parked.get(&form) {
                    Some(p) if p.3 != space => p.1,
                    Some(_) => return false, // (parked in this space: `wake_parked`)
                    None => match ws.placed_actor(form) {
                        Some((k, a)) if refused || k.is_interior() || k.world != space => a.base,
                        _ => return false,
                    },
                };
                self.parked.remove(&form);
                self.parked_story.remove(&form);
                self.scheduled.remove(&form);
                self.roaming.insert(form, base);
                if let Some(i) = self.interiors.as_mut() {
                    i.note_crossed(form, space, pos);
                }
                (base, space)
            }
        };
        let Some(r) = self.regions.get_mut(&space) else { return false };
        r.region.legacy.remove(&form);
        r.queue.push((Entity::new(form, Kind::Npc, form, Vec3::new(pos[0], pos[1], pos[2]), yaw), base, cell));
        true
    }

    /// (r1121) No region, queue, fight, door or story switch of the server's has `form` (a parked one has nobody either).
    fn unclaimed(&self, form: u32) -> bool {
        let streamed = self.regions.values().any(|r| r.region.driven(form) || r.off.contains_key(&form) || r.queue.iter().chain(&r.retry).any(|q| q.0.form == form));
        !streamed && !self.taken.contains(&form) && !self.away.contains_key(&form) && self.interiors.as_ref().is_none_or(|i| i.driver(form).is_none())
    }

    /// A fight takes a driven NPC (a player's blow: fights.rs runs it from now): out of its region, never adopted again. (worldspace, position, base).
    pub fn take(&mut self, form: u32) -> Option<(u32, [f32; 3], u32)> {
        for (&w, r) in self.regions.iter_mut() {
            if let Some((e, base, cell)) = r.region.release(form) {
                self.taken.insert(form);
                self.taken_from.insert(form, (base, cell, w));
                self.changed = true;
                return Some((w, [e.pos.x, e.pos.y, e.pos.z], base));
            }
        }
        // (round 278) an interior region's: let go (the region may take it again once the fight is over: the hand-over's rule)
        let ints = self.interiors.as_mut()?;
        let (c, p) = ints.take(form)?;
        self.changed = true;
        Some((c, p, 0))
    }

    /// (bench irileth-walk-end) An interior or alias region lets go of an actor the story moved (interiors.rs `let_go_moved`).
    pub fn let_go_moved(&mut self, form: u32) -> bool {
        let gone = self.interiors.as_mut().is_some_and(|i| i.let_go_moved(form));
        self.changed |= gone;
        gone
    }

    /// (r637, `SK_REGION_TAKES_BACK`) A fight handed `form` back calm (fights.rs `Out::Calm`) at `pos` in `space`: an actor an exterior
    /// region had before the fight (`take`) is that region's again, queued for adoption where the fight left him (his package chosen
    /// there, as at any adoption), or parked there when the space has no region or his cell is not loaded now (adopted when it loads).
    /// Returns the worldspace he went back to; None: not an exterior region's (an interior's resident is offered again by its own rule,
    /// interiors.rs `resident_offers`), or the switch is off (the old rule: the next game that reports him runs him).
    pub fn give_back(&mut self, form: u32, space: u32, pos: [f32; 3], yaw: f32, loaded: &[CellKey]) -> Option<u32> {
        if !region_takes_back_on() || space != self.taken_from.get(&form)?.2 {
            return None;
        }
        let (base, cell, w) = self.taken_from.remove(&form)?;
        self.taken.remove(&form);
        let e = Entity::new(form, Kind::Npc, form, Vec3::new(pos[0], pos[1], pos[2]), yaw);
        match self.regions.get_mut(&w) {
            Some(r) if loaded.contains(&CellKey::at(w, pos)) => r.queue.push((e, base, cell)),
            _ => {
                self.parked.insert(form, (e, base, cell, w));
            }
        }
        self.changed = true;
        Some(w)
    }

    /// After a world-stream update: regions for the exterior spaces with cells, their collision, NPCs parked with cells that went and adopted
    /// (bounded) with cells that came, the space's players joined. Returns the log lines.
    ///
    /// `enabled`: (mq-run round 258) whether the server's story has the actor enabled now (story.rs `ref_enabled`: the plugin's Initially
    /// Disabled flag, its enable parent's state (XESP), and every script's Enable / Disable since), or None when the story does not know
    /// (no story, an old catalogue without D lines). It decides an actor no site file names (`enable_from_data`).
    pub fn on_stream(&mut self, said: &Said, ws: &dyn StreamView, now: f64, stages: &BTreeMap<u32, u16>, clock: bool, skip: Skip, enabled: &dyn Fn(u32) -> Option<bool>, facts: &dyn Fn(&[(u32, String)]) -> Option<sk_sim::worlddata::StoryFacts>) -> Vec<String> {
        let mut log = Vec::new();
        if !self.cfg.on {
            return log;
        }
        if self.collect() {
            log.push(format!("stream: npcs: {}", self.describe()));
        }
        if self.sched_job.as_ref().is_some_and(|j| crate::journal::ready("stream-schedules", || j.is_finished())) {
            self.sched = self.sched_job.take().and_then(|j| j.join().ok()).flatten();
            let which = if self.sched_cross_only { "SK_CROSS_WORLD_NPCS: for the actors placed in another worldspace only" } else { "SK_SCHEDULE" };
            log.push(match self.sched.as_ref() {
                Some(s) => format!("stream: npcs: the schedule ({which}): {} placed actors, {} exterior cells a package places someone in", s.atlas.actors.len(), s.by_cell.len()),
                None => "stream: npcs: the schedule: no catalogue (world.txt, packages.txt): actors adopted where placed".into(),
            });
        }
        if self.cfg.parked_not_lost {
            self.wake_parked(said, ws, skip, &mut log); // (r1084)
        }
        // (round 267) Some only when `SK_SCHEDULE` built it (`building`) or a test set it; (r792) or `SK_CROSS_WORLD_NPCS`, which asks it
        // only of the actors placed in another worldspace than the loading cell's (`decides`)
        let sched = self.sched.as_ref();
        let cross_only = self.sched_cross_only;
        let decides = |s: &crate::schedule::Schedules, f: u32, w: u32| !cross_only || placed_in_other_world(&s.atlas, f, w) || s.leaf_placed.contains(&f);
        let mut sched_log: (usize, usize, Vec<String>) = (0, 0, Vec::new());
        let doors = stream_doors_on() && self.interiors.as_ref().is_some_and(|i| i.nav_store().is_some());
        let inside: BTreeSet<u32> = if doors { self.away.keys().copied().chain(self.interiors.iter().flat_map(|i| i.driven_forms())).collect() } else { BTreeSet::new() };
        let Some(shared) = self.shared.as_mut() else { return log };
        // (r963) both answers need the story's present state; without it (`enabled` None) the site files decide, as before
        let late = late_enabled_on() && enable_from_data();
        // cells that went: their driven NPCs parked
        for (space, k) in &said.went {
            let Space::Exterior(w) = *space else { continue };
            let Some(r) = self.regions.get_mut(&w) else { continue };
            let here: Vec<u32> = r.region.driven_positions().into_iter().filter(|(_, p)| CellKey::at(w, *p) == *k).map(|(f, _)| f).collect();
            for f in here {
                let pkg = r.region.package_now(f).unwrap_or(0);
                if let Some((e, base, cell)) = r.region.release(f) {
                    if doors && self.roaming.contains_key(&f) {
                        let at = crate::interiors::Through { form: f, base, pkg, space: w, pos: [e.pos.x, e.pos.y, e.pos.z], yaw: e.yaw, stack: Vec::new(), refs: Vec::new() };
                        self.away.insert(f, Away { at });
                    } else {
                        self.parked.insert(f, (e, base, cell, w));
                    }
                    self.changed = true;
                }
            }
            // (r1084) one its placed cell, still loaded, would never ask for again is parked, not dropped
            let mut waiting: Vec<(Entity, u32, u32)> = Vec::new();
            r.queue.retain(|q| {
                let goes = CellKey::at(w, [q.0.pos.x, q.0.pos.y, q.0.pos.z]) == *k;
                if goes && self.cfg.parked_not_lost {
                    waiting.push(q.clone());
                }
                !goes
            });
            if !waiting.is_empty() {
                let loaded = ws.loaded(*space);
                waiting.retain(|q| loaded.iter().any(|l| l != k && ws.actors_of(l).iter().any(|a| a.form == q.0.form)));
                self.parked.extend(waiting.into_iter().map(|(e, base, cell)| (e.form, (e, base, cell, w))));
            }
        }
        // cells that came: a region for the space, and its candidates queued
        for (space, k, _) in &said.came {
            let Space::Exterior(w) = *space else { continue };
            let r = self.regions.entry(w).or_insert_with(|| {
                log.push(format!("stream: npcs: a region for {} (the server runs its NPCs)", crate::worldstream::space_name(*space)));
                let mut region = Region::for_space(w, shared.packages.clone(), shared.world_data.clone(), stages, clock);
                if doors {
                    region.place_other_spaces();
                }
                region.hour = self.hour; // (round 267) the world clock's, not the session's start hour
                region.hold = self.hold.clone(); // (r903, SK_SIM_HOLD_STREAMED) the server's --sim-hold fixture holds here too
                SpaceRegion { region, started: now, queue: Vec::new(), has_facts: false, retry: Vec::new(), retry_at: 0.0, ground: BTreeSet::new(), off: BTreeMap::new(), soon: BTreeSet::new() }
            });
            let parked: Vec<u32> = self.parked.iter().filter(|(_, p)| p.3 == w && CellKey::at(w, [p.0.pos.x, p.0.pos.y, p.0.pos.z]) == *k).map(|(&f, _)| f).collect();
            for f in parked {
                let (e, base, cell, _) = self.parked.remove(&f).unwrap();
                r.queue.push((e, base, cell));
            }
            // (round 261) the cell's placed actors, and with the schedule, every actor one of whose packages has its place here
            // (r792: with SK_CROSS_WORLD_NPCS alone, every such actor placed in another worldspace)
            let mut asked: Vec<Actor> = ws.actors_of(k).to_vec();
            if let Some(s) = sched {
                for &f in s.by_cell.get(k).into_iter().flatten() {
                    if !asked.iter().any(|a| a.form == f) && decides(s, f, w) {
                        let (cell, pos) = s.atlas.refs.get(&f).copied().unwrap_or((0, [0.0; 3]));
                        asked.push(Actor { form: f, base: s.atlas.actors.get(&f).copied().unwrap_or(0), pos, yaw: 0.0, cell });
                    }
                }
            }
            // (round 263) every actor the schedule had elsewhere is asked again at each load (a walker's spot moves on)
            if sched.is_some() {
                for (&f, _) in self.scheduled.iter().filter(|x| x.1 .1 == Sched::Elsewhere) {
                    // (r792) never one the schedule does not decide here (with SK_CROSS_WORLD_NPCS alone: one placed in this worldspace,
                    // which its own cell's load adopts where placed)
                    if let Some(s) = sched.filter(|s| !asked.iter().any(|a| a.form == f) && decides(s, f, w)) {
                        let (cell, pos) = s.atlas.refs.get(&f).copied().unwrap_or((0, [0.0; 3]));
                        asked.push(Actor { form: f, base: s.atlas.actors.get(&f).copied().unwrap_or(0), pos, yaw: 0.0, cell });
                    }
                }
            }
            let hour = r.region.game_hour();
            let loaded = ws.loaded(Space::Exterior(w));
            let mut c = Asking { parked: &self.parked, taken: &self.taken, inside: &inside, scheduled: &mut self.scheduled, elsewhere_at: &mut self.elsewhere_at, noted: &mut self.noted, sched_log: &mut sched_log, log: &mut log, late, places: &self.story_places, enabled };
            for mut a in asked {
                let placed_here = ws.actors_of(k).iter().any(|p| p.form == a.form);
                if c.known(r, a.form) {
                    continue;
                }
                // (r618) the story's facts; (r792) with SK_CROSS_WORLD_NPCS alone, only an actor placed in another worldspace is decided by it
                let spot = sched.filter(|s| decides(s, a.form, w)).map(|s| cross_world_spot(s, cross_only, s.spot_with(a.form, stages, facts(&s.wants_of(a.form)).as_ref(), hour)));
                ask_one(&mut c, &mut a, spot, placed_here, w, k, &loaded, r, shared);
            }
        }
        // (r963) the story's enables and disables since: a disabled actor its region has is let go; one enabled now is asked like a
        // loading cell's (its cell loaded), or waits for its cell like any parked one
        let mut turned_on: Vec<(u32, u32)> = Vec::new();
        for (&w, r) in self.regions.iter_mut() {
            if drops_disabled_on() {
                for f in r.region.driven_npcs().into_iter().filter(|&f| enabled(f) == Some(false)) {
                    let Some((e, base, cell)) = r.region.release(f) else { continue };
                    self.changed = true;
                    log.push(format!("stream: npcs: {f:08X} is disabled by the story: {} lets it go (SK_REGION_DROPS_DISABLED)", crate::worldstream::space_name(Space::Exterior(w))));
                    if late {
                        r.off.insert(f, Off { e, base, cell, story_at: self.story_places.get(&f).copied() });
                    }
                }
            }
            if late {
                turned_on.extend(r.off.keys().filter(|&&f| enabled(f) == Some(true)).map(|&f| (w, f)));
            }
        }
        for (w, f) in turned_on {
            let Some(mut o) = self.regions.get_mut(&w).and_then(|r| r.off.remove(&f)) else { continue };
            // the story moved it while it was disabled (or before it was first asked): there, else where it was
            let mut space = w;
            if let Some(&(sp, p)) = self.story_places.get(&f).filter(|p| o.story_at != Some(**p)) {
                space = sp;
                o.e.pos = Vec3::new(p[0], p[1], p[2]);
            }
            let pos = [o.e.pos.x, o.e.pos.y, o.e.pos.z];
            let k = CellKey::at(space, pos);
            let loaded = ws.loaded(Space::Exterior(space));
            if !loaded.contains(&k) || !self.regions.contains_key(&space) {
                if self.taken.contains(&f) || inside.contains(&f) {
                    continue;
                }
                if space == w {
                    self.parked.insert(f, (o.e, o.base, o.cell, w));
                } else if let Some(r) = self.regions.get_mut(&w) {
                    r.off.insert(f, o); // (in an interior, or a worldspace not streamed: looked at again each pass, by the story's place)
                }
                continue;
            }
            let Some(r) = self.regions.get_mut(&space) else { continue };
            let mut c = Asking { parked: &self.parked, taken: &self.taken, inside: &inside, scheduled: &mut self.scheduled, elsewhere_at: &mut self.elsewhere_at, noted: &mut self.noted, sched_log: &mut sched_log, log: &mut log, late, places: &self.story_places, enabled };
            if c.known(r, f) {
                continue;
            }
            let hour = r.region.game_hour();
            let mut a = Actor { form: f, base: o.base, pos, yaw: o.e.yaw, cell: o.cell };
            let spot = sched.filter(|s| decides(s, f, space)).map(|s| cross_world_spot(s, cross_only, s.spot_with(f, stages, facts(&s.wants_of(f)).as_ref(), hour)));
            ask_one(&mut c, &mut a, spot, true, space, &k, &loaded, r, shared);
            log.push(format!("stream: npcs: {f:08X} is enabled by the story with its cell loaded: asked again (SK_LATE_ENABLED_ADOPT)"));
        }
        // (round 267) the time-based re-ask: the actors the schedule had elsewhere, asked again as game time passes (no cell load needed),
        // at most `REASK_BUDGET` a call; one whose spot is now in a loaded cell of a space with a region is adopted there
        // (r1122) and with no exterior region left (the whole party indoors), while the schedule runs someone: by the server's own hour
        let own = self.hour.filter(|_| !self.sched_run.is_empty()).map(|h| h as f32);
        if let (Some(s), Some(h)) = (sched, self.regions.values().next().map(|r| r.region.game_hour()).or(own)) {
            if self.reask_left.is_empty() && self.reask_at.is_none_or(|t| (h - t).rem_euclid(24.0) * 60.0 >= REASK_MINUTES) {
                self.reask_left = self.scheduled.iter().filter(|x| x.1 .1 == Sched::Elsewhere).map(|x| *x.0).rev().collect();
                self.reask_at = Some(h);
            }
            let n = self.reask_left.len().min(REASK_BUDGET);
            let batch: Vec<u32> = self.reask_left.split_off(self.reask_left.len() - n);
            let t0 = std::time::Instant::now();
            let mut c = Asking { parked: &self.parked, taken: &self.taken, inside: &inside, scheduled: &mut self.scheduled, elsewhere_at: &mut self.elsewhere_at, noted: &mut self.noted, sched_log: &mut sched_log, log: &mut log, late, places: &self.story_places, enabled };
            for f in batch.into_iter().rev() {
                if c.scheduled.get(&f).is_none_or(|x| x.1 != Sched::Elsewhere) {
                    continue; // adopted or decided since the pass began
                }
                self.reasked += 1;
                let spot = cross_world_spot(s, cross_only, s.spot_with(f, stages, facts(&s.wants_of(f)).as_ref(), h)); // (r618) the story's facts
                let sp = match &spot {
                    Ok(sp) => sp,
                    Err(why) => {
                        c.scheduled.insert(f, (why.clone(), Sched::Unplaced));
                        continue;
                    }
                };
                c.elsewhere(f, sp);
                let elsewhere = (format!("{} by {:08X}{}", sp.space.name(), sp.pkg, if sp.arrived { "" } else { " (on the way)" }), Sched::Elsewhere);
                let (crate::schedule::Space::Exterior(w2), Some(p)) = (sp.space, sp.pos) else {
                    c.scheduled.insert(f, elsewhere);
                    continue;
                };
                let k2 = CellKey::at(w2, p);
                let loaded = ws.loaded(Space::Exterior(w2));
                let Some(r) = self.regions.get_mut(&w2).filter(|_| loaded.contains(&k2)) else {
                    c.scheduled.insert(f, elsewhere);
                    continue;
                };
                if c.known(r, f) {
                    continue;
                }
                let (cell, pos) = s.atlas.refs.get(&f).copied().unwrap_or((0, [0.0; 3]));
                let mut a = Actor { form: f, base: s.atlas.actors.get(&f).copied().unwrap_or(0), pos, yaw: 0.0, cell };
                ask_one(&mut c, &mut a, Some(spot), false, w2, &k2, &loaded, r, shared);
            }
            self.reask_us += t0.elapsed().as_micros() as u64;
        }
        if sched_log != (0, 0, Vec::new()) {
            self.by_schedule += sched_log.0 as u64;
            log.push(format!(
                "stream: npcs: the schedule: {} queued where it has them now (not their placed spot), {} elsewhere now (not adopted here), could not place: [{}]",
                sched_log.0,
                sched_log.1,
                sched_log.2.join("; ")
            ));
        }
        // (r1061, SK_REGION_ONE_DRIVER) whom an alias or interior region has: out of the queues, however he came into one (a fight's
        // `give_back`, a parked one's cell)
        let has: BTreeSet<u32> = if one_driver_on() { self.interiors.iter().flat_map(|i| i.driven_forms()).collect() } else { BTreeSet::new() };
        let store = self.interiors.as_ref().and_then(|i| i.nav_store()).cloned();
        let hand_facts = self.cfg.cross_world && self.facts_at.is_none_or(|t| now - t >= 1.0 || now < t);
        if hand_facts {
            self.facts_at = Some(now);
        }
        for (&w, r) in self.regions.iter_mut() {
            let space = Space::Exterior(w);
            if said.rebuilt.contains(&space) {
                if let Some(world) = ws.build_world(space) {
                    r.region.set_world(Box::new(world));
                    r.region.seat_doors(&ws.doors_in(space), |f| store.as_ref().is_some_and(|s| s.doors.contains_key(&f))); // (r964, SK_SERVER_DOORS)
                    r.region.seat_gates(ws.placed_in(space)); // (r970, SK_SERVER_GATES)
                    r.ground = ws.loaded(space).into_iter().collect();
                }
            }
            // (r577, SK_REGION_NAV) its navmesh: the loaded cells' meshes, rebuilt only when its cells change (the meshes are the
            // store's shared cache entries; a set of 5x5 Whiterun cells is 44 meshes)
            // (r849, SK_SANDBOX_ANYWHERE) and the furniture and idle markers of those cells
            if crate::simhost::sandbox_anywhere_on() && (said.came.iter().any(|c| c.0 == space) || said.went.iter().any(|c| c.0 == space)) {
                let n = r.region.load_exterior_objects(ws.loaded(space).into_iter().map(|k| (k.x as i16, k.y as i16)));
                log.push(format!("stream: npcs: {}: {n} furniture and idle markers", crate::worldstream::space_name(space)));
            }
            if let Some(store) = store.as_deref().filter(|_| !doors).filter(|_| said.came.iter().any(|c| c.0 == space) || said.went.iter().any(|c| c.0 == space)) {
                let cells: BTreeSet<(i32, i32)> = ws.loaded(space).into_iter().map(|k| (k.x, k.y)).collect();
                let n = r.region.set_exterior_nav(store, &cells);
                if n > 0 {
                    log.push(format!("stream: npcs: {}'s navmesh: {n} meshes of {} cells", crate::worldstream::space_name(space), cells.len()));
                }
            }
            for p in ws.players_in(space) {
                if !r.region.has_player(p) {
                    r.region.join_silent(p);
                }
            }
            // (r792, SK_CROSS_WORLD_NPCS) the story's facts for its package conditions (its VM's variables, its done stages), as the interiors'
            // regions have them (r618, round 526; interiors.rs `hand_story`): the gate guard's WhiterunGateGuardForcegreet reads GetStageDone
            // 000D1984 10, which a region without them cannot decide ("stays its games' engines'"); once a second
            // (r795, 12-17) and a region made since the last hand-out has them before its first adoption: made between two (the party
            // came to Whiterun's gate from a save point, or arrived within a second of the server's first pass) it adopted the guard
            // without them, refused him for good (`legacy`: "GetStageDone: stages done (the ledger keeps only the current stage)"),
            // and nobody greeted at the gate (r795's local run, local-001301)
            if hand_facts || (self.cfg.cross_world && !r.has_facts) {
                if let Some(f) = facts(&r.region.vm_var_wants()) {
                    if let Some(c) = f.completed.clone() {
                        r.region.set_completed(|| c); // (r900, SK_REGION_QUEST_COMPLETED)
                    }
                    r.region.set_vm_vars(true, |_| f.vm_vars, || f.stages_done);
                    r.has_facts = true;
                }
            }
            // (r849) whom the region refused for a fact the server did not have then (a leveled pick not rolled yet, a condition) is asked
            // again every RETRY seconds: before, one refusal left it to a game's engine for as long as its cell was loaded
            if crate::simhost::sandbox_anywhere_on() && !r.retry.is_empty() && now >= r.retry_at {
                for (e, b, c) in std::mem::take(&mut r.retry) {
                    // (r1084) or where it stands is loaded: one that had left its placed cell was dropped here for good
                    let stands = self.cfg.parked_not_lost && ws.loaded(space).contains(&CellKey::at(w, [e.pos.x, e.pos.y, e.pos.z]));
                    if r.region.legacy.remove(&e.form).is_some() && (stands || ws.loaded(space).iter().any(|k| ws.actors_of(k).iter().any(|a| a.form == e.form))) {
                        r.queue.push((e, b, c));
                    }
                }
            }
            r.queue.retain(|q| {
                let his = has.contains(&q.0.form);
                if his {
                    log.push(format!("stream: npcs: {:08X} is not adopted by {}: his alias or interior region has him (SK_REGION_ONE_DRIVER)", q.0.form, crate::worldstream::space_name(space)));
                }
                !his
            });
            // adopt, bounded: the queue's head (its cells' order), up to the space's cap
            let room = self.cfg.max_npcs.saturating_sub(r.region.driven_npcs().len());
            let n = r.queue.len().min(self.cfg.adopt_budget).min(room);
            let batch = take_grounded(&mut r.queue, n, adopt_on_ground_on() && (ws.building(space) || adopt_after_load_on() && ws.loading(space)), w, &r.ground);
            if !batch.is_empty() {
                let again: Vec<(Entity, u32, u32)> = if crate::simhost::sandbox_anywhere_on() { batch.clone() } else { Vec::new() };
                if !again.is_empty() {
                    // (r849) the facts THESE actors' own packages read (their faction ranks, actor values), before they are judged: the
                    // hand-out above asks only about the actors the region already has, so a condition on the newcomer itself read
                    // "actor values", "faction membership" unknown and 23 of Act 1's outdoor NPCs were refused for good
                    for b in &again {
                        r.region.ensure_own_list(b.1);
                    }
                    r.region.cond_subjects = again.iter().map(|b| b.0.form).collect();
                    if let Some(f) = facts(&r.region.vm_var_wants()) {
                        if let Some(c) = f.completed.clone() {
                            r.region.set_completed(|| c); // (r900, SK_REGION_QUEST_COMPLETED)
                        }
                        r.region.set_vm_vars(true, |_| f.vm_vars, || f.stages_done);
                        r.has_facts = true;
                    }
                }
                let tried = batch.len();
                let forms: Vec<u32> = batch.iter().map(|b| b.0.form).collect();
                // (r792, SK_CROSS_WORLD_NPCS) a cross-world NPC's greeting is the forced greets' (main.rs reads its own list for them)
                if let Some(s) = sched.filter(|_| self.cfg.cross_world) {
                    r.region.greet_decided.extend(forms.iter().copied().filter(|&f| placed_in_other_world(&s.atlas, f, w)));
                }
                let got = r.region.adopt(batch, skip);
                for f in forms.iter().filter(|f| !got.contains(f)) {
                    if let Some(why) = r.region.legacy.get(f) {
                        let how = if why == DEAD_WHY { "is not taken" } else { "is not this region's now, and no game's (another driver of the server's, or held)" };
                        log.push(format!("stream: npcs: {f:08X} {how}: {why}"));
                    }
                }
                let waits = |f: &u32| r.region.legacy.get(f).is_some_and(|w| w.contains("doesn't know") || w.contains("has not rolled") || (retry_soon_on() && w.contains("no navmesh")));
                let late: Vec<_> = again.into_iter().filter(|b| !got.contains(&b.0.form) && waits(&b.0.form)).collect();
                if !late.is_empty() {
                    let waited = !r.retry.is_empty();
                    let first = late.iter().filter(|b| r.soon.insert(b.0.form)).count() > 0;
                    r.retry.extend(late);
                    r.retry_at = retry_due(retry_keeps_time_on(), waited, r.retry_at, now); // (r900, SK_RETRY_KEEPS_TIME)
                    if first && retry_soon_on() {
                        r.retry_at = r.retry_at.min(now + RETRY_SOON);
                    }
                }
                self.adopted += got.len() as u64;
                if !got.is_empty() {
                    self.changed = true;
                }
                log.push(format!("stream: npcs: {} adopted {} of {} ({} driven, {} queued, {} parked){}", crate::worldstream::space_name(space), got.len(), tried, r.region.driven_npcs().len(), r.queue.len(), self.parked.len(), if got.is_empty() { String::new() } else { format!(": {}", got.iter().map(|f| format!("{f:08X}")).collect::<Vec<_>>().join(" ")) }));
            }
            r.region.stages = stages.clone();
            // (r854, SK_STREAM_DOORS) its navmesh with the load doors: the loaded cells, and the ways out its actors' packages go now
            if let (true, Some(store), Some(ints)) = (doors, store.as_deref(), self.interiors.as_mut()) {
                r.region.set_locked_doors(&ints.locked);
                if let Some(d) = &ints.doors_now {
                    r.region.set_doors_now(d);
                }
                let out = r.region.active_ways_out();
                let key: Vec<(u32, Vec<(u32, [f32; 3])>)> = out.iter().map(|o| (o.0, o.2.clone())).collect();
                if self.ways.get(&w) != Some(&key) || said.came.iter().any(|c| c.0 == space) || said.went.iter().any(|c| c.0 == space) {
                    let mut want = ints.ways_window(w, out);
                    want.0.extend(ws.loaded(space).into_iter().map(|k| (w, k.x, k.y)));
                    if self.windows.get(&w) != Some(&want) {
                        let n = r.region.set_nav_window(store, &want.0, &want.1);
                        log.push(format!("stream: npcs: {}'s navmesh: {n} meshes of {} cells, {} interiors {:08X?} (the ways out of {:08X?})", crate::worldstream::space_name(space), want.0.len(), want.1.len(), want.1, key.iter().map(|k| k.0).collect::<Vec<_>>()));
                        self.windows.insert(w, want);
                    }
                    self.ways.insert(w, key);
                }
            }
        }
        // a space with no loaded cells: dropped (what it drove is parked already)
        let gone: Vec<u32> = self.regions.keys().copied().filter(|w| ws.loaded(Space::Exterior(*w)).is_empty()).collect();
        for w in gone {
            self.windows.remove(&w);
            self.ways.remove(&w);
            if let Some(mut r) = self.regions.remove(&w) {
                for f in r.region.driven_npcs() {
                    if let Some((e, base, cell)) = r.region.release(f) {
                        self.parked.insert(f, (e, base, cell, w));
                    }
                }
                r.region.end(); // (r1136, SK_DROP_OFF_TICK)
                self.changed = true;
                log.push(format!("stream: npcs: {} has no cells loaded: its region ends ({} parked)", crate::worldstream::space_name(Space::Exterior(w)), self.parked.len()));
            }
        }
        if doors {
            if self.cfg.readopt_elsewhere {
                // (r1121) a cell that went in this pass is no place to take anyone in: `were_loaded` is the last pass's, and one its cell
                // just let go was driven again there at once, in a cell nobody has loaded, with nothing left to let go of him
                let still: BTreeSet<(u32, i32, i32)> = self.regions.keys().flat_map(|&w| ws.loaded(Space::Exterior(w)).into_iter().map(move |k| (w, k.x, k.y))).collect();
                self.were_loaded.retain(|k| still.contains(k));
            }
            self.tick_away(ws, now, stages, facts, &mut log);
            self.were_loaded = self.regions.keys().flat_map(|&w| ws.loaded(Space::Exterior(w)).into_iter().map(move |k| (w, k.x, k.y))).collect();
        }
        log
    }

    /// (r854) `t` came through a load door: the region of the space he came out in has him at once (an interior's; an exterior's whose
    /// cell there is loaded), else he is `away` on the far side. One writer at every moment: his old region let him go just before.
    fn pass(&mut self, t: crate::interiors::Through, facts: &dyn Fn(&[(u32, String)]) -> Option<sk_sim::worlddata::StoryFacts>) {
        self.changed = true;
        self.roaming.insert(t.form, t.base);
        if let Some(i) = self.interiors.as_mut() {
            i.note_crossed(t.form, t.space, t.pos);
        }
        if let Err(t) = self.take_in(t, facts) {
            self.away.insert(t.form, Away { at: t });
        }
    }

    /// (r854) The region of `t`'s space takes him at his place. Err: none there (no player near).
    fn take_in(&mut self, t: crate::interiors::Through, facts: &dyn Fn(&[(u32, String)]) -> Option<sk_sim::worlddata::StoryFacts>) -> Result<(), crate::interiors::Through> {
        let (f, w) = (t.form, t.space);
        let Some(i) = self.interiors.as_mut() else { return Err(t) };
        // (an alias actor's exterior region is the interiors'; an interior, theirs too)
        if i.is_interior(w) || !t.stack.is_empty() {
            if self.cfg.door_facts {
                i.newcomer_facts(&t, facts);
            }
            return i.enter(t);
        }
        let k = CellKey::at(w, t.pos);
        if !self.were_loaded.contains(&(w, k.x, k.y)) {
            return Err(t);
        }
        let cross = self.sched.as_ref().filter(|_| self.cfg.cross_world).is_some_and(|s| placed_in_other_world(&s.atlas, f, w));
        let Some(r) = self.regions.get_mut(&w) else { return Err(t) };
        for &(x, (sp, p)) in &t.refs {
            r.region.place_ref(x, sp, p);
        }
        if cross {
            r.region.greet_decided.insert(f);
        }
        let z = r.region.nav_set().and_then(|n| sk_sim::nav::ground::height_in(&n, w, t.pos)).unwrap_or(t.pos[2]);
        // (r1099, SK_DOOR_FACTS_FIRST) as the queue asks for its newcomers (r849); the once-a-second hand-out keeps them after that
        if self.cfg.door_facts && (!self.cfg.cross_world || !r.region.cond_subjects.contains(&f)) {
            let who: Vec<(u32, u32)> = self.away.iter().filter(|(_, a)| a.at.space == w).map(|(&f, a)| (f, a.at.base)).chain(std::iter::once((f, t.base))).collect();
            r.region.newcomer_facts(&who, &[], facts);
        }
        r.region.legacy.remove(&f);
        let e = Entity::new(f, Kind::Npc, f, Vec3::new(t.pos[0], t.pos[1], z), t.yaw);
        if r.region.adopt(vec![(e, t.base, w)], &|_, _| None).contains(&f) {
            self.scheduled.remove(&f);
            self.door_said.remove(&f);
            return Ok(());
        }
        let why = r.region.legacy.remove(&f).unwrap_or_default();
        if self.door_said.get(&f) != Some(&why) {
            println!("stream: npcs: {f:08X}: the region of {w:08X} did not take him at the door: {why}"); // (r1099: once a reason, was once a second)
            self.door_said.insert(f, why);
        }
        Err(t)
    }

    /// (r1099) Has a player's game the place loaded, so that a body put there is seen: an interior with a region (a player is in it), or a
    /// loaded cell of a streamed exterior.
    fn shown(&self, space: u32, pos: [f32; 3]) -> bool {
        if self.interiors.as_ref().is_some_and(|i| i.is_interior(space)) {
            return self.interiors.as_ref().is_some_and(|i| i.regions.contains_key(&space));
        }
        let k = CellKey::at(space, pos);
        self.regions.contains_key(&space) && self.were_loaded.contains(&(space, k.x, k.y))
    }

    /// (r1099, SK_DOOR_FOUND) Who is behind a load door where a player's game has just loaded the place: that place's region has him now, not at
    /// `tick_away`'s next second. Not one on a quest's packages (interiors.rs `drive` decides him).
    fn found(&mut self, facts: &dyn Fn(&[(u32, String)]) -> Option<sk_sim::worlddata::StoryFacts>) {
        if !self.cfg.door_found || (self.away.is_empty() && self.seen_away.is_empty()) {
            return;
        }
        let shown: BTreeSet<u32> = self.away.iter().filter(|(_, a)| a.at.stack.is_empty() && self.shown(a.at.space, a.at.pos)).map(|(&f, _)| f).collect();
        for f in shown.difference(&std::mem::take(&mut self.seen_away)) {
            let Some(Away { at }) = self.away.remove(f) else { continue };
            let space = at.space;
            match self.take_in(at, facts) {
                Ok(()) => {
                    self.changed = true;
                    println!("stream: npcs: {f:08X}: a player came where he is behind a load door: the region of {space:08X} has him (SK_DOOR_FOUND)");
                }
                Err(at) => {
                    self.away.insert(*f, Away { at });
                }
            }
        }
        self.seen_away = shown;
    }

    /// (r854, r1099) `f`, driven by the region of `from`, is at load `door`: through it. With SK_DOOR_WAITS the far side's region takes him
    /// before his own lets him go, in this same tick; one it refuses where a player's game would show him stays with the driver he has.
    fn through_door(&mut self, store: &sk_sim::nav::store::Store, (from, f, door): (u32, u32, u32), now: f64, facts: &dyn Fn(&[(u32, String)]) -> Option<sk_sim::worlddata::StoryFacts>) {
        let Some(i) = self.interiors.as_mut() else { return };
        if i.shut_to(f, door, store) {
            return;
        }
        // (one space's region is one of the two: a streamed exterior's, else an interior's or an alias actors' region)
        let streamed = self.regions.get(&from).is_some_and(|r| r.region.driven(f));
        let Some(r) = (if streamed { self.regions.get_mut(&from).map(|r| &mut r.region) } else { i.regions.get_mut(&from) }) else { return };
        let Some(t) = crate::interiors::through(store, r, f, door) else { return };
        if self.cfg.door_goal {
            let has = self.sched.as_ref().and_then(|s| s.space_of(f, t.pkg)).map(space_form);
            match crate::doorway::goal_of(&r.ways_of(f), t.space, has).filter(|_| t.pkg != 0 && t.stack.is_empty()) {
                Some(g) => self.goals.insert(f, (t.pkg, g)),
                None => self.goals.remove(&f),
            };
        }
        if self.cfg.door_waits && t.space != from && t.stack.is_empty() && self.shown(t.space, t.pos) {
            if self.door_asks.get(&(f, door)).is_some_and(|&at| now < at && at - now <= 1.0) {
                return;
            }
            let (base, space, pos) = (t.base, t.space, t.pos);
            if self.take_in(t, facts).is_err() {
                if self.door_asks.insert((f, door), now + 1.0).is_none() {
                    println!("stream: npcs: {f:08X}: waits at load door {door:08X} in {from:08X}: the region of {space:08X} does not take him and a game would show him there with no driver; his region here keeps him (SK_DOOR_WAITS)");
                }
                return;
            }
            self.door_asks.remove(&(f, door));
            if streamed {
                self.regions.get_mut(&from).map(|r| r.region.release(f));
            } else if let Some(i) = self.interiors.as_mut() {
                i.regions.get_mut(&from).map(|r| r.release(f));
                i.note_left(from, f);
            }
            println!("interiors: {f:08X}: through load door {door:08X} from {from:08X} to {space:08X} at ({:.0}, {:.0}, {:.0}), taken there in the same tick", pos[0], pos[1], pos[2]);
            self.changed = true;
            self.roaming.insert(f, base);
            if let Some(i) = self.interiors.as_mut() {
                i.note_crossed(f, space, pos);
            }
            return;
        }
        let Some(i) = self.interiors.as_mut() else { return };
        let r = if streamed { self.regions.get_mut(&from).map(|r| &mut r.region) } else { i.regions.get_mut(&from) };
        let Some(t) = r.and_then(|r| crate::interiors::leave_through(store, r, from, f, door)) else { return };
        if !streamed {
            i.note_left(from, f);
        }
        self.pass(t, facts);
    }

    /// (r854) Once a second, everyone `away` behind a load door: where his schedule has him now (schedule.rs, the engine's low-process
    /// rule), and into the region there when one has that place. While the package that took him through is still his, he is where the
    /// door left him until the schedule has him arrived; a new package (the night guard's patrol at 19:00) moves him, and into a cell a
    /// player already has he comes by the load door.
    fn tick_away(&mut self, ws: &dyn StreamView, now: f64, stages: &BTreeMap<u32, u16>, facts: &dyn Fn(&[(u32, String)]) -> Option<sk_sim::worlddata::StoryFacts>, log: &mut Vec<String>) {
        if self.away.is_empty() || self.away_at.is_some_and(|t| now >= t && now - t < 1.0) {
            return;
        }
        let dt = self.away_at.map_or(1.0, |t| (now - t).clamp(0.0, 5.0));
        self.away_at = Some(now);
        let hour = self.hour.unwrap_or(10.0) as f32;
        let at_space = space_form;
        for f in self.away.keys().copied().collect::<Vec<_>>() {
            let Some(Away { at: mut t }) = self.away.remove(&f) else { continue };
            let mut said: Vec<String> = Vec::new();
            let spot = self.sched.as_ref().filter(|_| t.stack.is_empty()).and_then(|s| s.spot_with(f, stages, facts(&s.wants_of(f)).as_ref(), hour).ok());
            // still on the package that took him through: he walks on toward its place at the schedule's pace (the engine's low process:
            // speed x elapsed along the path, a load door crossed whole; AI.md 22.1)
            // (r1099, SK_DOOR_GOAL) toward the place his region was taking him, where the schedule has the package's place in another space
            let goal = self.goals.get(&f).filter(|g| self.cfg.door_goal && spot.as_ref().is_some_and(|sp| sp.pkg == g.0)).copied();
            if let Some(g) = goal {
                t.pkg = g.0;
            }
            let (was, mut crossed) = (t.clone(), false);
            let on_way = spot.as_ref().is_some_and(|sp| sp.pkg == t.pkg && t.pkg != 0);
            let here = match t.space {
                c if self.interiors.as_ref().is_some_and(|i| i.is_interior(c)) => crate::schedule::Space::Interior(c),
                w => crate::schedule::Space::Exterior(w),
            };
            if let (true, Some(s)) = (on_way, self.sched.as_ref()) {
                let walked = crate::schedule::WALK_SPEED * dt as f32;
                let on = match goal {
                    Some((_, (sp, p))) => {
                        let to = if self.interiors.as_ref().is_some_and(|i| i.is_interior(sp)) { crate::schedule::Space::Interior(sp) } else { crate::schedule::Space::Exterior(sp) };
                        s.walk_toward((to, p), (here, t.pos), walked)
                    }
                    None => s.walk_on(f, t.pkg, stages, (here, t.pos), walked),
                };
                if let Ok((sp2, p, _)) = on {
                    let to = at_space(sp2);
                    if to != t.space {
                        said.push(format!("stream: npcs: {f:08X}: walks on through a load door to {to:08X} at ({:.0}, {:.0}, {:.0})", p[0], p[1], p[2]));
                        crossed = true;
                        t.space = to;
                        t.refs.clear();
                    }
                    t.pos = p;
                }
            } else if let Some(sp) = spot.filter(|sp| sp.arrived || sp.pkg != t.pkg) {
                let to = at_space(sp.space);
                if to != t.space {
                    let ints = self.interiors.as_ref();
                    let door = ints.and_then(|i| i.way_in(t.space, t.pos, to));
                    let k = door.map(|d| CellKey::at(to, d.0));
                    let seen = ints.is_some_and(|i| i.regions.contains_key(&to) && i.is_interior(to)) || k.is_some_and(|k| self.were_loaded.contains(&(to, k.x, k.y)) && ws.loaded(Space::Exterior(to)).contains(&k));
                    match (sp.pos.filter(|_| !seen), door) {
                        (Some(p), _) => t.pos = p,
                        (None, Some((p, yaw))) => (t.pos, t.yaw) = (p, yaw),
                        (None, None) => {
                            self.away.insert(f, Away { at: t }); // (no way there is known: he stays)
                            continue;
                        }
                    }
                    t.space = to;
                    t.refs.clear();
                    said.push(format!("stream: npcs: {f:08X}: his schedule takes him to {to:08X} at ({:.0}, {:.0}, {:.0}) (package {:08X})", t.pos[0], t.pos[1], t.pos[2], sp.pkg));
                    crossed = true;
                } else if let Some(p) = sp.pos {
                    t.pos = p;
                }
                t.pkg = sp.pkg;
            }
            // (r1099, SK_DOOR_WAITS) he comes into a place a player's game has loaded only with that place's region as his driver
            let (to, pos) = (t.space, t.pos);
            let waits = self.cfg.door_waits && t.stack.is_empty() && self.shown(to, pos) && !self.shown(was.space, was.pos);
            let took = self.take_in(t, facts);
            if waits && took.is_err() {
                if self.door_asks.insert((f, 0), now).is_none() {
                    log.push(format!("stream: npcs: {f:08X}: stays unseen in {:08X}: the region of {to:08X} does not take him and a game would show him there with no driver (SK_DOOR_WAITS)", was.space));
                }
                self.away.insert(f, Away { at: was });
                continue;
            }
            self.door_asks.remove(&(f, 0));
            log.append(&mut said);
            if let Some(i) = self.interiors.as_mut().filter(|_| crossed) {
                i.note_crossed(f, to, pos);
            }
            match took {
                Ok(()) => {
                    self.changed = true;
                    log.push(format!("stream: npcs: {f:08X}: a region has him again"));
                }
                Err(t) => {
                    self.away.insert(f, Away { at: t });
                }
            }
        }
    }

    /// (r854) Who is behind a load door with no player there, and where (form, space, position).
    pub fn away_places(&self) -> Vec<(u32, u32, [f32; 3])> {
        self.away.iter().map(|(&f, a)| (f, a.at.space, a.at.pos)).collect()
    }

    /// (r1070, tests) `t` came out of a load door where nobody has him: as `pass` leaves him.
    pub fn put_away(&mut self, t: crate::interiors::Through) {
        self.away.insert(t.form, Away { at: t });
    }

    /// (r1070) `away_places` of one: where a region walked `form` through a load door to.
    pub fn away_place(&self, form: u32) -> Option<(u32, [f32; 3])> {
        self.away.get(&form).map(|a| (a.at.space, a.at.pos))
    }

    /// (r1177, corpses.rs `settle`) The ground at `p` in `space`'s region, as fights.rs `floor_at`. Outer None: no region here that has that ground.
    pub fn floor_at(&self, space: u32, p: [f32; 3], lift: f32, depth: f32) -> Option<Option<f32>> {
        let r = self.regions.get(&space).map(|r| &r.region).or_else(|| self.interiors.as_ref()?.regions.get(&space))?;
        r.ground_covers(Vec3::new(p[0], p[1], p[2])).then(|| r.collision_floor(p, lift, depth))
    }

    /// (r1163) Where a region left one it drives no more: parked (`parked_place`, `story`: the story's place for him now), or behind a load door.
    pub fn left_place(&self, form: u32, story: Option<(u32, [f32; 3])>) -> Option<(u32, [f32; 3])> {
        self.parked_place(form, story).or_else(|| self.away_place(form))
    }

    pub fn pose(&mut self, player: u16, space: u32, pos: [f32; 3]) {
        for r in self.regions.values_mut() {
            r.region.pose(player, space, pos);
        }
    }

    /// (r964, SK_SERVER_DOORS) Every region's doors as the server has them now (regiondoors.rs; once a second, with the interiors').
    pub fn hand_doors(&mut self, truth: &dyn Fn(u32) -> crate::regiondoors::Truth, holds: &dyn Fn(u32, u32) -> bool) {
        if crate::regiondoors::server_doors_on() {
            self.regions.values_mut().for_each(|r| r.region.hand_doors(truth, holds));
            self.interiors.iter_mut().flat_map(|i| i.regions.values_mut()).for_each(|r| r.hand_doors(truth, holds));
        }
    }

    /// (r970) Which of the regions' characters can open a door at all (their race's flag; with `hand_doors`).
    pub fn hand_who_opens(&mut self, opens: &dyn Fn(u32) -> bool) {
        if crate::regiondoors::server_doors_on() {
            self.regions.values_mut().for_each(|r| r.region.hand_who_opens(opens));
            self.interiors.iter_mut().flat_map(|i| i.regions.values_mut()).for_each(|r| r.hand_who_opens(opens));
        }
    }

    /// (r970, SK_SERVER_GATES) Every region's gates as the story has them now (regiongates.rs; with `hand_doors`).
    pub fn hand_gates(&mut self, held_open: &dyn Fn(&[u32]) -> Vec<(u32, bool)>) -> Vec<String> {
        let out = self.regions.values_mut().map(|r| &mut r.region);
        out.chain(self.interiors.iter_mut().flat_map(|i| i.regions.values_mut())).filter_map(|r| r.hand_gates(held_open)).collect()
    }

    pub fn leave(&mut self, player: u16) {
        for r in self.regions.values_mut() {
            let mut out = Vec::new();
            r.region.leave(player, &mut out);
        }
    }

    /// `advance_with` with no story to ask (tests).
    pub fn advance(&mut self, now: f64, hour: Option<f64>) -> Vec<fights::Out> {
        self.advance_with(now, hour, &|_| None)
    }

    /// Run every region to `now` (each from its own start). What the games are told, as fights.rs says it (a batch for the space, a fact).
    /// `facts`: (r1099) the story's, for who comes through a load door (`on_stream`'s).
    pub fn advance_with(&mut self, now: f64, hour: Option<f64>, facts: &dyn Fn(&[(u32, String)]) -> Option<sk_sim::worlddata::StoryFacts>) -> Vec<fights::Out> {
        let mut outs = Vec::new();
        self.hour = hour.or(self.hour);
        let store = self.interiors.as_ref().filter(|_| stream_doors_on()).and_then(|i| i.nav_store()).cloned();
        self.found(facts);
        let mut at_doors: Vec<(u32, u32, u32)> = Vec::new();
        for (&w, r) in self.regions.iter_mut() {
            r.region.hour = hour;
            let mut out = Vec::new();
            {
                let _w = sk_sim::worklog::span("region advance", || format!("{w:08X} (streamed)")); // (r988: a measure)
                r.region.advance(now - r.started, &mut out);
            }
            for o in out {
                if let Some((door, open)) = crate::regiondoors::moved(&o) {
                    outs.push(fights::Out::Fact("door", door, open, w)); // (r964, SK_SERVER_DOORS)
                }
                match o {
                    Out::Batch(bytes) => outs.push(fights::Out::Batch(w, bytes)),
                    Out::Fact(cls, form, v) => outs.push(fights::Out::Fact(cls, form, v, w)),
                    Out::Show(s) => outs.push(fights::Out::Show(w, s)), // (r871)
                    // the sim protocol (relays, hashes, snapshots) and bodies are the inn's predictor's: none outside yet
                    _ => {}
                }
            }
            self.hunts.extend(r.region.take_hunts().into_iter().map(|(h, p)| (w, h, p))); // (r855)
            self.seats_loaded.append(&mut r.region.seats_loaded); // (r1028)
            let acts = r.region.take_activations(); // (r871: taken always, so none piles up with the switch off)
            if crate::present::ext_activate_on() {
                self.activations.extend(acts);
            }
            // (r854, SK_STREAM_DOORS) who reached a load door goes through it
            at_doors.extend(r.region.take_door_crossings().into_iter().map(|(f, d)| (w, f, d)));
            for e in r.region.take_events() {
                let _ = e; // (an exterior activation or trigger: the story's when it hosts exterior regions)
            }
        }
        if let Some(i) = self.interiors.as_mut() {
            i.beside_streamed = store.is_some();
            outs.extend(i.advance(now));
            at_doors.extend(i.take_at_doors());
        }
        for at in at_doors {
            if let Some(store) = store.as_deref() {
                self.through_door(store, at, now, facts);
            }
        }
        outs
    }

    /// One line per region for the log.
    pub fn summary(&self) -> String {
        let parts: Vec<String> = self
            .regions
            .iter()
            .map(|(&w, r)| format!("{}: {} driven, {} legacy, {} queued, tick {}", crate::worldstream::space_name(Space::Exterior(w)), r.region.driven_npcs().len(), r.region.legacy.len(), r.queue.len(), r.region.state.tick))
            .collect();
        // why the rest are not driven, by reason (coverage: what to decompile or export next)
        let mut why: BTreeMap<String, usize> = BTreeMap::new();
        for r in self.regions.values() {
            for w in r.region.legacy.values() {
                *why.entry(w.chars().take(90).collect()).or_default() += 1;
            }
        }
        let why: Vec<String> = why.iter().map(|(w, n)| format!("{n} x {w}")).collect();
        format!("stream npcs: {} regions [{}], {} parked, {} adopted, {} taken by fights; not driven: {}", self.regions.len(), parts.join("; "), self.parked.len(), self.adopted, self.taken.len(), why.join(" | "))
    }

    /// Whether the server runs a region for this worldspace now.
    pub fn has_region(&self, world: u32) -> bool {
        self.regions.contains_key(&world)
    }

    /// Why each known actor of a space is not driven (coverage).
    pub fn legacy(&self, world: u32) -> BTreeMap<u32, String> {
        self.regions.get(&world).map(|r| r.region.legacy.clone()).unwrap_or_default()
    }

    /// A region's state hash (determinism checks).
    pub fn state_hash(&self, world: u32) -> Option<u64> {
        self.regions.get(&world).map(|r| r.region.state.hash())
    }
}

#[cfg(test)]
mod tests {
    /// (r869, SK_ALIAS_END_READOPT) An actor refused as a running quest's alias is taken again once no alias holds it (leg 00's Elenwen
    /// 000198BC after MQ101 1000); not while one does, nor for another refusal.
    #[test]
    fn r869_an_alias_refusal_is_asked_again_when_the_alias_ends() {
        assert!(!readopt_wanted(Some(ALIAS_HELD_WHY), true), "its quest still runs: the story's");
        assert!(readopt_wanted(Some(ALIAS_HELD_WHY), false), "its quest stopped: the region's, by its own packages");
        assert!(!readopt_wanted(Some("the server doesn't know X"), false), "another refusal: r849's retry, not this");
        assert!(readopt_wanted(Some(DEAD_WHY), false), "(r950) a body the server raised again and holds standing: the region's");
        assert!(!readopt_wanted(None, false), "never refused: the region's own rules");
    }

    use super::*;
    use crate::worldstream::{Cfg as WsCfg, WorldStream};
    use std::sync::Arc;

    /// (r900, `SK_RETRY_KEEPS_TIME`) a refusal added while others wait keeps their time; the first waits RETRY. Off (r849's): every
    /// refusal put the re-ask RETRY after itself, so refusals every few seconds starved it (build 457's 000EC18A).
    #[test]
    fn r900_a_new_refusal_does_not_put_back_the_waiting_reask() {
        assert_eq!(retry_due(true, false, 0.0, 3.0), 3.0 + RETRY, "the first: RETRY");
        assert_eq!(retry_due(true, true, 13.0, 8.0), 13.0, "while others wait: their time");
        let mut due = retry_due(false, false, 0.0, 3.0);
        for now in [8.0, 12.0, 16.0, 20.0] {
            due = retry_due(false, true, due, now);
            assert!(due > now, "off: put back every time ({due} at {now})");
        }
    }

    /// (mq-run round 258) An actor no site file names: before, left to the games (204 such in batch-1203's census lines); now the
    /// story's data decides (on: adopted; disabled now: neither adopted nor filed as the games'). A site file still comes first.
    /// Off (`SK_ENABLE_FROM_DATA=0`): as before.
    #[test]
    fn round258_an_actor_no_site_file_names_is_decided_by_the_data() {
        assert_eq!(start_of(None, Some(true), true), Start::On);
        assert_eq!(start_of(None, Some(false), true), Start::OffNow);
        assert_eq!(start_of(None, None, true), Start::Unknown, "no story (an old catalogue): left to the games");
        assert_eq!(start_of(Some(false), Some(true), true), Start::OffAtStart, "the site file first");
        assert_eq!(start_of(Some(true), Some(false), true), Start::On, "the site file first");
        assert_eq!(start_of(None, Some(true), false), Start::Unknown, "off: as before");
        assert_eq!(start_of(None, Some(false), false), Start::Unknown, "off: as before");
    }

    /// (mq-run round 258) The census's "an exterior actor the region has not adopted" says why.
    #[test]
    fn round258_the_census_says_why_an_actor_is_not_adopted() {
        let n = StreamNpcs::new(Cfg::default(), None);
        let ext = |x, y| CellKey { world: W, x, y };
        let loaded = [ext(5, -11)];
        assert!(n.unadopted_why(1, W, None, &loaded).starts_with("not a placed actor"));
        assert!(n.unadopted_why(1, W, Some(CellKey::interior(0x16BD4)), &loaded).starts_with("placed in an interior"));
        assert!(n.unadopted_why(1, W, Some(CellKey { world: 0x1A26F, x: 0, y: 0 }), &loaded).starts_with("placed in another worldspace"));
        assert!(n.unadopted_why(1, W, Some(ext(9, 9)), &loaded).starts_with("its placed cell is not loaded"));
        assert!(n.unadopted_why(1, W, Some(ext(5, -11)), &loaded).starts_with("its placed cell is loaded"));
    }

    const W: u32 = 0x3C;
    const INN: u32 = 0x133C6;
    const FRONT: [f32; 3] = [23259.0, -44476.0, 0.0];
    /// Riverwood's three Imperial guards (placed outside, on at the start, packages the server decides)
    const GUARDS: [u32; 3] = [0x1B743, 0x1B744, 0x1B747];
    /// the Sons of Skyrim garrison beside them: disabled at the start
    const SONS: u32 = 0x1B74F;

    fn home(p: &str) -> Option<String> {
        std::fs::read_to_string(format!("{}{p}", std::env::var("HOME").ok()?)).ok()
    }

    /// The real bank, world.txt, packages.txt and the catalog's site files, where this machine has them.
    fn setup() -> Option<(WorldStream, StreamNpcs)> {
        setup_with(|w| w)
    }

    /// (r1084) `setup` on world.txt as `edit` leaves it.
    fn setup_with(edit: impl Fn(String) -> String) -> Option<(WorldStream, StreamNpcs)> {
        let bank = Arc::new(sk_sim::cellbank::Bank::open(&sk_sim::cellbank::find_bank()?, 256).ok()?);
        let world = home("/.cache/sk-allq/world.txt").or_else(|| home("/sk-allq/world.txt")).map(edit)?;
        let packages = crate::simhost::find_catalog("packages.txt").and_then(|p| std::fs::read_to_string(p).ok())?;
        let ws = WorldStream::new(WsCfg { budget: 1000, actors_in_state: false, ..WsCfg::default() }, Some(bank), Some(&world), INN).built_in_step();
        let actors: Vec<_> = ws.exterior_actors().copied().collect();
        let shared = Shared::build(Some(&world), Some(&packages), &actors);
        Some((ws, StreamNpcs::new(Cfg::default(), Some(shared))))
    }

    fn step(ws: &mut WorldStream, n: &mut StreamNpcs, t: f64) -> Vec<fights::Out> {
        let said = ws.step();
        n.on_stream(&said, ws, 0.0, &BTreeMap::new(), false, &|_, _| None, &|_| None, &|_| None);
        n.advance(t, None)
    }

    /// (r1007) Real data: the wolf and the rabbit that build 460b's games could not put on their marker (0010D7C6, 0010D80F:
    /// each a PickaxeMiningFloorMarker 000613A6). With the miners' markers' keyword known (ActorTypeNPC; the lines here stand in for the game's own
    /// export, which this Mac does not have) none is ever told to use one; barred from nothing (the switch off), the same animals are.
    #[test]
    fn r1007_an_animal_is_never_told_to_use_a_miners_marker() {
        use crate::proofinputs::or_not_checked;
        const NPC: u32 = 0x13794;
        let read = |f: &str| or_not_checked(crate::simhost::find_catalog(f).and_then(|p| std::fs::read_to_string(p).ok()), f);
        let (Some(world), Some(packages)) = (read("world.txt"), read("packages.txt")) else { return };
        let Some(bank) = or_not_checked(sk_sim::cellbank::find_bank().and_then(|d| sk_sim::cellbank::Bank::open(&d, 256).ok()).map(Arc::new), "no cell bank") else { return };
        crate::leveledpick::note_all_once(&world);
        let mnam: String = world.lines().filter(|l| l.starts_with("FM ")).map(|l| format!("{l}\n")).collect::<String>() + "FKV 1\nFK 000613A6 00013794\nFK 000613A7 00013794\nFK 000E2BC7 00013794\n"; // (the floor, table and wall markers)
        let animals = [(0xDC54Du32, [545.0f32, -30255.0, -1704.0]), (0x105A35, [13240.0, -53927.0, 933.0])];
        let mut told = [0usize; 2];
        for (animal, at) in animals {
            for on in [true, false] {
                let mut ws = WorldStream::new(WsCfg { budget: 1000, actors_in_state: false, ..WsCfg::default() }, Some(bank.clone()), Some(&world), INN).built_in_step();
                let actors: Vec<_> = ws.exterior_actors().copied().collect();
                let shared = Shared::build_with(Some(&world), Some(&packages), &actors, Some(&mnam));
                let base = shared.world_data.ref_base[&animal];
                let pick = sk_sim::packages::picked(animal).unwrap_or(base);
                assert_eq!(shared.world_data.users.actor_has(pick, NPC), Some(false), "{animal:08X} ({pick:08X}) is no person");
                assert_eq!(shared.world_data.users.actor_has(0x13479, NPC), Some(true), "Orgnar is, by his race");
                let miners: BTreeSet<u32> = shared.world_data.ext_objects.values().flatten().filter(|o| o.1.keyword == NPC).map(|o| o.0).collect();
                assert!(miners.len() > 100, "the miners' markers outdoors: {}", miners.len());
                let mut n = StreamNpcs::new(Cfg::default(), Some(shared));
                ws.pose(1, W, at);
                ws.hello(1);
                let (mut seats, mut lived) = (Vec::new(), false);
                for k in 0..720 {
                    let said = ws.step();
                    // (the live story's answer: they are enabled, by a scene's console command in the runs the fault was seen in)
                    n.on_stream(&said, &ws, 0.0, &BTreeMap::new(), false, &|_, _| None, &|_| Some(true), &|_| None);
                    for o in n.advance(k as f64 * 0.25, None) {
                        if let fights::Out::Fact("furn", f, v, _) = o {
                            if f == animal && v != 0 {
                                seats.push(v as u32);
                            }
                        }
                    }
                    lived |= n.driven(animal);
                    if !on {
                        // the switch off: barred from nothing, from its first second here
                        if let Some(r) = n.regions.get_mut(&W) {
                            r.region.bar_furniture(animal, base, false);
                        }
                    }
                }
                assert!(lived, "{animal:08X} never ran on the server: {:?}", n.legacy(W).get(&animal)); // (it may have walked out of the loaded cells since)
                let at_miners = seats.iter().filter(|s| miners.contains(s)).count();
                println!("r1007: {animal:08X} on={on}: told seats {seats:X?}, {at_miners} a miner's marker");
                told[!on as usize] += at_miners;
            }
        }
        assert_eq!(told[0], 0, "on: no animal is told to use a miner's marker");
        assert!(told[1] > 0, "off: the fault, an animal told to use a miner's marker");
    }

    /// (r1126) Leg 01 (batch-1229-1046_38d6ce33): Riverwood's chicken 001066DF was seated by the server in people's furniture (0008B825, base
    /// 0006E7A8; 0008B824 and 0008B82B, 00070EA1; 00079AB7, 000BB959), refused in every game, again and again: the exteriors' data was built
    /// before the server knew where furn_mnam.txt is. `None` is that server's case (world.txt's own FM lines, no keyword); with the file the
    /// chicken is sent to none of them. (The FK lines are the gym's own export's, copied from the PC; server-rs/tests/r1126_furn_file_first.rs has the order.)
    #[test]
    fn r1126_the_chicken_is_never_told_to_use_peoples_furniture() {
        use crate::proofinputs::or_not_checked;
        const CHICKEN: u32 = 0x1066DF;
        let read = |f: &str| or_not_checked(crate::simhost::find_catalog(f).and_then(|p| std::fs::read_to_string(p).ok()), f);
        let (Some(world), Some(packages)) = (read("world.txt"), read("packages.txt")) else { return };
        let Some(bank) = or_not_checked(sk_sim::cellbank::find_bank().and_then(|d| sk_sim::cellbank::Bank::open(&d, 256).ok()).map(Arc::new), "no cell bank") else { return };
        crate::leveledpick::note_all_once(&world);
        let file = "FKV 1\nFK 0006E7A8 00013794\nFK 00070EA1 00013794\nFK 000BB959 00013794\nFK 000613A6 00013794\nFK 000613A7 00013794\nFK 0006E9C2 00013794\n";
        let asks: BTreeSet<u32> = [0x6E7A8, 0x70EA1, 0xBB959, 0x613A6, 0x613A7, 0x6E9C2].into();
        let Some(nav) = or_not_checked(crate::interiors::Prepared::installed_nav(), "all.sknav") else { return };
        let mut told = Vec::new();
        for mnam in [Some(file), None] {
            let mut ws = WorldStream::new(WsCfg { budget: 1000, actors_in_state: false, ..WsCfg::default() }, Some(bank.clone()), Some(&world), INN).built_in_step();
            let actors: Vec<_> = ws.exterior_actors().copied().collect();
            let shared = Shared::build_with(Some(&world), Some(&packages), &actors, mnam);
            let mut n = StreamNpcs::new(Cfg::default(), Some(shared));
            n.interiors = Some(crate::interiors::Interiors::new(None, None, Some(nav.clone()))); // (the navmesh, as the live server has it)
            ws.pose(1, W, [20478.4, -45996.5, -142.3]);
            ws.hello(1);
            let (mut seats, mut lived) = (Vec::new(), false);
            for k in 0..3600 {
                let said = ws.step();
                n.on_stream(&said, &ws, 0.0, &BTreeMap::new(), false, &|_, _| None, &|_| Some(true), &|_| None);
                for o in n.advance(k as f64 * 0.25, None) {
                    if let fights::Out::Fact("furn", CHICKEN, v, _) = o {
                        if v != 0 {
                            seats.push(v as u32);
                        }
                    }
                }
                lived |= n.driven(CHICKEN);
            }
            assert!(lived, "the chicken never ran on the server: {:?}", n.legacy(W).get(&CHICKEN));
            let base: BTreeMap<u32, u32> = world.lines().filter_map(|l| l.strip_prefix("R ")).filter_map(|r| {
                let mut w = r.split(' ').map(|v| u32::from_str_radix(v, 16).ok());
                Some((w.next()??, w.next()??))
            }).filter(|(f, _)| seats.contains(f)).collect();
            let at_peoples = seats.iter().filter(|s| base.get(s).is_some_and(|b| asks.contains(b))).count();
            println!("r1126: 001066DF, the file {}: told seats {seats:X?}, {at_peoples} people's furniture", if mnam.is_some() { "read" } else { "not known" });
            assert_eq!(seats.contains(&0x8B825), mnam.is_none(), "0008B825, the leg's own seat");
            told.push(at_peoples);
        }
        assert_eq!(told[0], 0, "the file read: the chicken is sent to no person's furniture");
        assert!(told[1] > 0, "no file: the leg's fault, the chicken sent to people's furniture");
    }

    /// (r1126, SK_SEAT_ITEM) Gerdur on GerdurWorkPackage7x12 by the river (leg 01), the real data: the story says she holds no bucket 00012FDF, so
    /// the bucket seat 000AAA11 is never told as hers; with one she is seated in it.
    #[test]
    fn r1126_gerdur_is_not_seated_at_the_bucket_she_does_not_hold() {
        use crate::proofinputs::or_not_checked;
        const GERDUR: u32 = 0x13489;
        const SEAT: u32 = 0xAAA11;
        let read = |f: &str| or_not_checked(crate::simhost::find_catalog(f).and_then(|p| std::fs::read_to_string(p).ok()), f);
        let (Some(world), Some(packages)) = (read("world.txt"), read("packages.txt")) else { return };
        let Some(bank) = or_not_checked(sk_sim::cellbank::find_bank().and_then(|d| sk_sim::cellbank::Bank::open(&d, 256).ok()).map(Arc::new), "no cell bank") else { return };
        let Some(nav) = or_not_checked(crate::interiors::Prepared::installed_nav(), "all.sknav") else { return };
        crate::leveledpick::note_all_once(&world);
        let count = sk_sim::worlddata::fn_var(47, 0x12FDF, 0, 0);
        let mut told = Vec::new();
        for held in [0.0f32, 1.0] {
            let facts = |w: &[(u32, String)]| Some(sk_sim::worlddata::StoryFacts { vm_vars: w.iter().filter(|x| x.1 == count).map(|x| (x.clone(), held)).collect(), stages_done: BTreeMap::new(), talked: None, completed: None });
            let mut ws = WorldStream::new(WsCfg { budget: 1000, actors_in_state: false, ..WsCfg::default() }, Some(bank.clone()), Some(&world), INN).built_in_step();
            let actors: Vec<_> = ws.exterior_actors().copied().chain([Actor { form: GERDUR, base: 0x1347C, ..*ws.exterior_actors().next().unwrap() }]).collect();
            let mut n = StreamNpcs::new(Cfg::default(), Some(Shared::build_with(Some(&world), Some(&packages), &actors, None)));
            n.interiors = Some(crate::interiors::Interiors::new(None, None, Some(nav.clone())));
            ws.pose(1, W, [22757.0, -46900.0, 17.0]);
            ws.hello(1);
            let (mut seats, mut asked) = (Vec::new(), false);
            for k in 0..3600 {
                let said = ws.step();
                n.on_stream(&said, &ws, k as f64 * 0.25, &BTreeMap::new(), false, &|_, _| None, &|_| Some(true), &facts);
                if k == 40 {
                    let r = &mut n.regions.get_mut(&W).unwrap().region;
                    r.hour = Some(9.0);
                    r.cond_subjects = [GERDUR].into_iter().collect(); // (as `on_stream` does before it adopts: the facts first)
                    r.set_vm_vars(true, |w| facts(w).unwrap().vm_vars, BTreeMap::new);
                    let e = Entity::new(GERDUR, sk_sim::state::Kind::Npc, GERDUR, Vec3::new(22700.0, -46950.0, 17.0), 0.0);
                    assert_eq!(r.adopt(vec![(e, 0x1347C, 0xD74)], &|_, _| None), [GERDUR], "{:?}", r.legacy.get(&GERDUR));
                }
                for o in n.advance_with(k as f64 * 0.25, Some(9.0 + k as f64 * 0.25 / 180.0 * 0.5), &facts) {
                    if let fights::Out::Fact("furn", GERDUR, v, _) = o {
                        seats.push(v as u32);
                    }
                }
                let knows = n.regions[&W].region.region.lacks.contains(&(GERDUR, 0x12FDF));
                asked |= knows;
            }
            println!("r1126: Gerdur holds {held}: told seats {seats:X?}");
            assert_eq!(asked, held == 0.0, "the story was asked what she holds");
            told.push(seats.iter().filter(|s| **s == SEAT).count());
        }
        assert_eq!(told[0], 0, "no bucket: never seated at the bucket seat");
        assert!(told[1] > 0, "with one she is: the seat is her Sandbox's pick here");
    }

    /// gym/npc-place-1, with the gym's checkpoint saves (SK_SEED_SAVES=<dir with host/Bjorn/Freya.ess>) and the real data: Embry, placed in
    /// the inn, is outside in Riverwood in every save; the stream files him there, his placed cell's site (the inn's) says he is on, and a
    /// player at the inn's front door has him driven by the server's exterior region where the saves have him.
    #[test]
    fn embry_outside_in_the_saves_is_driven_outside_where_they_have_him() {
        const EMBRY: u32 = 0x3550C;
        let Some(dir) = std::env::var_os("SK_SEED_SAVES") else { return };
        let Some(world) = home("/.cache/sk-allq/catalog/world.txt").or_else(|| home("/.cache/sk-allq/world.txt")) else { return };
        let Some((mut ws, mut n)) = setup() else { return };
        let (seeds, log) = crate::savefile::Seeds::from_dir(std::path::Path::new(&dir), Some(&world));
        println!("{}", log.iter().filter(|l| !l.contains("disagree")).cloned().collect::<Vec<_>>().join("\n"));
        let moved = ws.seed_actors(&seeds);
        assert!(moved.contains(&(EMBRY, CellKey::interior(INN))), "Embry left the inn");
        n.seed_moved(&moved);
        ws.pose(1, W, FRONT);
        ws.hello(1);
        for k in 0..16 {
            step(&mut ws, &mut n, k as f64 * 0.25);
        }
        assert!(n.driven(EMBRY), "Embry driven outside: {:?}", n.legacy(W).get(&EMBRY));
        let (space, at) = n.pos_of(EMBRY).unwrap();
        let want = seeds.get(EMBRY).unwrap().pos;
        println!("Embry: the server's {space:08X} ({:.0}, {:.0}, {:.0}); the saves' ({:.0}, {:.0}, {:.0})", at[0], at[1], at[2], want[0], want[1], want[2]);
        assert_eq!(space, W);
        assert!(((at[0] - want[0]).powi(2) + (at[1] - want[1]).powi(2)).sqrt() < 400.0, "near the saves' spot");
    }

    /// (r903, SK_SIM_HOLD_STREAMED) riften-guard-assault-server-fight / probe-r882-crime-server-facts' fixture, on the real data: the
    /// party at the scene's set-up spots (the host 98 units south of Riften tower guard 0010DE2A's placed spot (175928, -84552)), the
    /// server streaming Tamriel. With the server's hold set empty (what a streamed region had before: `--sim-hold` reached the inn's
    /// region alone) Tamriel's region does not hold him and puts him on his roving patrol (`its procedure tree runs`, the line of
    /// batch-1221-1314/98047307, where he was 2,040 units from the host at the scene's start); with the set carried over he is held in
    /// his placed pose there for the scene's length. WHAT THIS DOES NOT SHOW: his walk. This harness's unheld guard stands too (his
    /// patrol's tree fails here and starts again: no walk in 300 s), so the walk-away is the game run's evidence, not this test's.
    #[test]
    fn r903_sim_hold_reaches_a_streamed_exteriors_region() {
        const GUARD: u32 = 0x10DE2A;
        const PLACED: [f32; 2] = [175928.0, -84552.0];
        let run = |held: bool| -> Option<(bool, f32)> {
            let (mut ws, mut n) = setup()?;
            if held {
                n.hold.insert(GUARD);
            }
            for (p, at) in [(1u16, [175928.0, -84650.0, 9328.0]), (2, [175800.0, -84780.0, 9330.0]), (3, [176080.0, -84800.0, 9340.0])] {
                ws.pose(p, 0x3C, at);
                ws.hello(p);
            }
            for k in 0..=240 {
                // (the live server's calls: the stream's and the regions' own time, the world clock at noon)
                let t = k as f64 * 0.25;
                let said = ws.step();
                n.set_hour(Some(12.0));
                // (r963: the guard is on, the site files say who else is. "Everybody is on" was never the story's answer: it puts both of
                // Riften's garrisons in the region at once, past its cap; with the story's own, tests/r963_late_enabled.rs r963_riften)
                n.on_stream(&said, &ws, t, &BTreeMap::new(), true, &|_, _| None, &|f| (f == GUARD).then_some(true), &|_| None);
                n.advance(t, Some(12.0));
            }
            assert!(n.driven(GUARD), "the guard is the server's, driven by Tamriel's region (held {held})");
            let at = n.pos_of(GUARD)?.1;
            Some((n.regions[&0x3C].region.hold.contains(&GUARD), ((at[0] - PLACED[0]).powi(2) + (at[1] - PLACED[1]).powi(2)).sqrt()))
        };
        let Some((unheld_in_set, _)) = run(false) else {
            assert!(std::env::var("SK_REQUIRE_INPUTS").map_or(true, |v| v != "1"), "the real data is required (SK_REQUIRE_INPUTS=1) and missing");
            return;
        };
        let (held_in_set, off) = run(true).unwrap();
        assert!(!unheld_in_set, "no hold asked: the region runs his package (the server as it was, whatever --sim-hold said)");
        assert!(held_in_set, "the server's hold set reaches the streamed exterior's region");
        assert!(off < 5.0, "held: at his placed spot after 60 s, {off:.0} units off");
    }

    /// (r634) The live ownership decision, headless: one player stands where leg 09's foes were (gym batch-1211-0851/bd30cd47-2: 163
    /// `npc own: ... game-run as the region: a foe of the players` turns; its seed places 0008480B, a leveled bandit, at (10728, -46919)
    /// in Skyrim), and every actor placed in the stream's loaded cells (what a game there reports) is classed by the census's own words
    /// (`exterior_class`; main.rs `npc_run_class`), the real catalogue's fights data deciding who is a foe. A game's report of an actor
    /// the server does not drive makes that game its owner (main.rs NPC_BATCH), so each class not "the server's" is a game-run NPC.
    /// Returns (class -> count, the foes by base the server drives).
    fn live_census(at: [f32; 3], region_foes: bool) -> Option<(BTreeMap<String, usize>, usize)> {
        let (mut ws, mut n) = setup()?;
        let world = home("/.cache/sk-allq/world.txt").or_else(|| home("/sk-allq/world.txt"))?;
        let fights = fights::Fights::new(true, fights::Data::installed(Some(&world)));
        ws.pose(1, W, at);
        ws.hello(1);
        let skip = |form: u32, base: u32| fight_skip(fights.drives(form), fights.hostile(base), region_foes).map(String::from);
        for k in 0..40 {
            let said = ws.step();
            n.on_stream(&said, &ws, k as f64 * 0.25, &BTreeMap::new(), false, &skip, &|_| None, &|_| None);
            n.advance(k as f64 * 0.25, None);
        }
        let loaded = ws.loaded(Space::Exterior(W));
        let mut census: BTreeMap<String, usize> = BTreeMap::new();
        let mut foes_driven = 0;
        for k in &loaded {
            for a in ws.actors_of(k) {
                let class = if n.driven(a.form) {
                    foes_driven += fights.hostile(a.base) as usize;
                    "the server's (a region drives it)".to_string()
                } else {
                    let c = n.exterior_class(a.form, W, ws.placed_cell(a.form), &loaded);
                    c.split(':').take(2).collect::<Vec<_>>().join(":").chars().take(80).collect()
                };
                *census.entry(class).or_default() += 1;
            }
        }
        Some((census, foes_driven))
    }

    /// (r634, `SK_REGION_FOES`) Before: every foe of the players by its base in a streamed exterior was refused by its region ("a foe of
    /// the players: its fights are fights.rs's") and nobody on the server moved it, so the reporting game's engine ran it. Now the
    /// region runs it like any placed actor until a fight takes it. The old rule (switch off) is the failing half: the class is there.
    #[test]
    fn r634_a_foe_in_a_streamed_exterior_is_its_regions_not_a_games() {
        assert_eq!(fight_skip(true, false, true), Some("a fight has it (fights.rs)"), "a fight's actor stays the fight's");
        assert_eq!(fight_skip(false, true, false), Some("a foe of the players: its fights are fights.rs's"), "off: the old refusal");
        assert_eq!(fight_skip(false, true, true), None, "on: a foe is the region's");
        const LEG09: [f32; 3] = [10728.0, -46919.0, 234.0];
        let Some((before, driven_before)) = live_census(LEG09, false) else { return };
        let (after, driven_after) = live_census(LEG09, true).unwrap();
        println!("r634 live census at leg 09's foes, SK_REGION_FOES=0: {before:#?}\nfoes driven: {driven_before}");
        println!("r634 live census at leg 09's foes, SK_REGION_FOES=1: {after:#?}\nfoes driven: {driven_after}");
        let foe_class = |c: &BTreeMap<String, usize>| c.iter().filter(|(k, _)| k.contains("a foe of the players")).map(|x| x.1).sum::<usize>();
        assert!(foe_class(&before) > 0, "the old rule leaves foes to the games: {before:?}");
        assert_eq!(foe_class(&after), 0, "{after:?}");
        assert!(driven_after > driven_before, "the region runs foes now: {driven_before} -> {driven_after}");
        let game_run = |c: &BTreeMap<String, usize>| c.iter().filter(|(k, _)| !k.starts_with("the server's")).map(|x| x.1).sum::<usize>();
        assert!(game_run(&after) < game_run(&before), "fewer game-run NPCs: {} -> {}", game_run(&before), game_run(&after));
    }

    /// (r638) Leg 04's hand-overs, headless (gym batch-1211-1137/bd30cd47-1, build 413; out/reports/r638/outdoor.tsv): the census class of
    /// each of `forms` after a player stands at `first` and then (if any) walks to `then`, with the stream's lag ring on or off.
    fn leg04_classes(lag_ring: bool, first: [f32; 3], then: Option<[f32; 3]>, forms: &[u32]) -> Option<Vec<(u32, String)>> {
        let bank = Arc::new(sk_sim::cellbank::Bank::open(&sk_sim::cellbank::find_bank()?, 256).ok()?);
        let world = home("/.cache/sk-allq/world.txt").or_else(|| home("/sk-allq/world.txt"))?;
        let packages = crate::simhost::find_catalog("packages.txt").and_then(|p| std::fs::read_to_string(p).ok())?;
        let mut ws = WorldStream::new(WsCfg { budget: 1000, actors_in_state: false, lag_ring, ..WsCfg::default() }, Some(bank), Some(&world), INN).built_in_step();
        let actors: Vec<_> = ws.exterior_actors().copied().collect();
        let mut n = StreamNpcs::new(Cfg::default(), Some(Shared::build(Some(&world), Some(&packages), &actors)));
        ws.pose(1, W, first);
        ws.hello(1);
        let mut t = 0.0;
        for at in std::iter::once(first).chain(then) {
            ws.pose(1, W, at);
            for _ in 0..20 {
                step(&mut ws, &mut n, t);
                t += 0.25;
            }
        }
        let loaded = ws.loaded(Space::Exterior(W));
        // the stream's cause (`unadopted_why`), not `exterior_class`: on this Mac no catalogue site file covers (4,-5) or column -2, so the
        // region files these actors as "no site file says whether it is enabled" (`legacy`), which the gym PC's catalogue does not
        Some(forms.iter().map(|&f| (f, if n.driven(f) { "the server's (a region drives it)".to_string() } else { n.unadopted_why(f, W, ws.placed_cell(f), &loaded).to_string() })).collect())
    }

    /// (r638, `SK_STREAM_LAG_RING`) Leg 04 line 45408: the server recentred game #3's square from (3,-3) to (3,-2) (`stream: space
    /// x-0000003C: +1 -5 cells`), and at once #3, then #2 and #1, reported 00106C22, 00106C23, 0004150A and 0001B5F0 (placed in (4,-5),
    /// the row just dropped): `npc own: ... (parked: its cell unloaded)`. Line 47500: with every server square centred on (1,-4), #1
    /// reported 0010599E and 0010599D, placed in column -2, one cell outside it: `... (its placed cell is not loaded by the stream)`.
    /// The games' engines still held those cells (their grid recentres later than the server's, or had not followed the bot's first
    /// steps). The old window (lag ring off) reproduces both classes; with the ring the server holds the cells and the classes go.
    #[test]
    fn r638_leg04_cells_a_game_still_holds_stay_the_servers() {
        const ROW: [u32; 4] = [0x106C22, 0x106C23, 0x4150A, 0x1B5F0];
        const COLUMN: [u32; 2] = [0x10599E, 0x10599D];
        let c = 4096.0f32;
        let (mid33, north) = ([3.0 * c + 2048.0, -3.0 * c + 2048.0, 0.0], [3.0 * c + 2048.0, -2.0 * c + 0.3 * c, 0.0]);
        let past_west_edge = [1.0 * c + 0.3 * c, -4.0 * c + 2048.0, 0.0];
        let Some(old_row) = leg04_classes(false, mid33, Some(north), &ROW) else { return };
        let old_col = leg04_classes(false, past_west_edge, None, &COLUMN).unwrap();
        println!("r638 old window: {old_row:?}\n{old_col:?}");
        assert!(old_row.iter().all(|(_, k)| k.contains("parked: its cell unloaded") || k.contains("its placed cell is not loaded by the stream")), "the old window drops the row a game still has: {old_row:?}");
        assert!(old_col.iter().all(|(_, k)| k.contains("its placed cell is not loaded by the stream")), "{old_col:?}");
        let new_row = leg04_classes(true, mid33, Some(north), &ROW).unwrap();
        let new_col = leg04_classes(true, past_west_edge, None, &COLUMN).unwrap();
        println!("r638 lag ring: {new_row:?}\n{new_col:?}");
        for (f, k) in new_row.iter().chain(&new_col) {
            assert!(!k.contains("parked: its cell unloaded") && !k.contains("not loaded by the stream"), "{f:08X}: {k}");
        }
    }

    /// Whiterun's gate guard (base 000D1985), a temporary reference of WhiterunWorld's cell (6,0) at (26748,1606,-1462)
    const GATE_GUARD: u32 = 0xDC9E4;
    /// 000D1986 (Tamriel), WhiterunGateGuardForcegreet 000D198B's NPC Wait Location (input 08) outside the Large Wooden Gate 0001B1F1
    const GATE_POST: [f32; 3] = [19138.0, -7147.2, -3584.0];
    const WHITERUN_WORLD: u32 = 0x1A26F;

    /// (r792) The party walks the road from the south (cell (4,-5), the way from Riverwood) to Whiterun's gate, the stream and its exterior
    /// region as main.rs runs them (real bank, world.txt, packages.txt, the schedule), with or without `SK_CROSS_WORLD_NPCS`'s schedule
    /// (`cross`). Returns the stream's NPCs and the party's last poses, and prints every log line naming the guard.
    fn r792_walk_to_the_gate(cross: bool) -> Option<(StreamNpcs, Vec<[f32; 3]>, Vec<CellKey>)> {
        r792_walk_to_the_gate_from(cross, [19700.0, -20000.0, -3600.0])
    }

    /// (r795) `r792_walk_to_the_gate` from `from` (the gate itself: a party that a save point puts there, its cells loading at once).
    fn r792_walk_to_the_gate_from(cross: bool, from: [f32; 3]) -> Option<(StreamNpcs, Vec<[f32; 3]>, Vec<CellKey>)> {
        let sched = crate::schedule::Schedules::installed()?;
        let bank = sk_sim::cellbank::find_bank().and_then(|d| sk_sim::cellbank::Bank::open(&d, 256).ok()).map(Arc::new)?;
        let world = home("/.cache/sk-allq/world.txt").or_else(|| home("/sk-allq/world.txt")).or_else(|| crate::simhost::find_catalog("world.txt").and_then(|p| std::fs::read_to_string(p).ok()))?;
        let packages = crate::simhost::find_catalog("packages.txt").and_then(|p| std::fs::read_to_string(p).ok())?;
        let mut ws = WorldStream::new(WsCfg { budget: 1000, actors_in_state: false, ..WsCfg::default() }, Some(bank), Some(&world), INN).built_in_step();
        let actors: Vec<_> = ws.exterior_actors().copied().collect();
        let mut n = StreamNpcs::new(Cfg { cross_world: cross, ..Cfg::default() }, Some(Shared::build(Some(&world), Some(&packages), &actors)));
        if cross {
            n.set_cross_world_schedules(sched);
        }
        // from (19700, -20000) north to the gate (the party ~40 units apart), at a run (320 units a second), then 20 s at the gate
        let to = [19260.0f32, -7330.0, -3600.0];
        let offs = [[0.0f32, 0.0], [60.0, -40.0], [-50.0, -60.0]];
        let len = ((to[0] - from[0]).powi(2) + (to[1] - from[1]).powi(2)).sqrt().max(1.0);
        let mut poses = vec![from; 3];
        // (r795) the server's first pass comes before any player is in the world (main.rs runs the stream from its start), as live
        let facts0 = |_: &[(u32, String)]| Some(sk_sim::worlddata::StoryFacts { vm_vars: BTreeMap::new(), stages_done: BTreeMap::new(), talked: None, completed: None });
        let said0 = ws.step();
        let _ = n.on_stream(&said0, &ws, 0.0, &BTreeMap::new(), true, &|_, _| None, &|_| Some(true), &facts0);
        for p in 1..=3u16 {
            ws.pose(p, W, from);
            ws.hello(p);
        }
        for k in 1..=(len / 80.0) as usize + 80 {
            let t = k as f64 * 0.25;
            let f = ((t as f32 * 320.0) / len).min(1.0);
            for (i, o) in offs.iter().enumerate() {
                poses[i] = [from[0] + (to[0] - from[0]) * f + o[0], from[1] + (to[1] - from[1]) * f + o[1], -3600.0];
                ws.pose(i as u16 + 1, W, poses[i]);
                n.pose(i as u16 + 1, W, poses[i]);
            }
            let said = ws.step();
            n.set_hour(Some(10.0));
            // (the story's facts, as main.rs hands them: the leg's ledger at the gate has nothing of 000D1984 done)
            let facts = |_: &[(u32, String)]| Some(sk_sim::worlddata::StoryFacts { vm_vars: BTreeMap::new(), stages_done: BTreeMap::new(), talked: None, completed: None });
            for l in n.on_stream(&said, &ws, t, &BTreeMap::new(), true, &|_, _| None, &|_| Some(true), &facts) {
                if l.contains("DC9E4") || l.contains("the schedule") {
                    println!("r792 cross {cross} t={t:.1} {l}");
                }
            }
            n.advance(t, Some(10.0));
        }
        let loaded = ws.loaded(Space::Exterior(W));
        Some((n, poses, loaded))
    }

    /// (r792, 12-17) Leg 01's blocker (r787, MQ102A 52): the party at Whiterun's Large Wooden Gate, locked, and nobody to greet it. The gate
    /// guard is placed in another worldspace (WhiterunWorld (6,0)); his own WhiterunGateGuardForcegreet 000D198B (GetStage 000D1984 == 0)
    /// waits at 000D1986 outside the gate in Tamriel (every game's engine had him there: the saves at MQ103 90 have him at 000D1986's
    /// spot). Before (and with `SK_CROSS_WORLD_NPCS` off): the stream's Tamriel region never asks him (`placed in another worldspace`),
    /// no game reports him in the sim, and the forced greets (forcegreet.rs, round 189: the NPCs a game reports) never see him. With it:
    /// the gate's cell loading asks him by the schedule's rule (AI.md 22.1: his current package's place, arrived), the region runs him at
    /// his post (a puppet on every screen), the story's place for him is the region's (main.rs), and the forced greet fires for a player
    /// of the party arriving from Riverwood (his greeting's Note line sets 000D1984 10: tests/forcegreet.rs, round 189).
    #[test]
    fn r792_whiterun_gate_guard_is_the_servers_at_his_post_and_greets_the_party_from_riverwood() {
        let Some((off, _, loaded)) = r792_walk_to_the_gate(false) else { return };
        let placed = Some(CellKey { world: WHITERUN_WORLD, x: 6, y: 0 });
        let class_off = if off.driven(GATE_GUARD) { "driven".to_string() } else { off.exterior_class(GATE_GUARD, W, placed, &loaded) };
        println!("r792 off: the guard {class_off}; at {:?}", off.pos_of(GATE_GUARD));
        assert!(!off.driven(GATE_GUARD) && class_off.contains("placed in another worldspace"), "off: as before, the region never asks him: {class_off}");
        assert!(off.cross_world_driven().is_empty(), "off: no cross-world actor is the server's");
        let (on, poses, _) = r792_walk_to_the_gate(true).expect("the data the first walk had");
        let at = on.pos_of(GATE_GUARD);
        println!("r792 on: the guard driven {}, at {at:?}; the cross-world actors the regions run: {:08X?}", on.driven(GATE_GUARD), on.cross_world_driven().iter().map(|x| x.0).collect::<Vec<_>>());
        let (space, p) = at.expect("on: the Tamriel region drives the gate guard");
        let off_post = ((p[0] - GATE_POST[0]).powi(2) + (p[1] - GATE_POST[1]).powi(2)).sqrt();
        assert!(space == W && off_post < 200.0, "on: at his post outside the gate in Tamriel ({off_post:.0} from 000D1986): {at:?}");
        assert!(on.cross_world_driven().iter().any(|x| x.0 == GATE_GUARD && x.1 == W), "on: one of the cross-world actors main.rs gives the story and the forced greets");
        // the class as the saves have it (`cross_world_spot`): the second gate guard 000DC9E5 at his Travel's 000D8F0A (19150,-7709); the
        // three on a SitTarget (000E0D78, 000E0D79 on 000F50D5, 00037087) stay placed in WhiterunWorld, as every game's engine has them
        let second = on.pos_of(0xDC9E5).map(|(sp, q)| (sp, ((q[0] - 19149.7).powi(2) + (q[1] + 7708.5).powi(2)).sqrt()));
        assert!(second.is_some_and(|(sp, d)| sp == W && d < 200.0), "on: 000DC9E5 at 000D8F0A: {second:?}");
        for f in [0xE0D78_u32, 0xE0D79, 0x37087] {
            assert!(!on.driven(f), "on: {f:08X} (a SitTarget's target only) stays placed: {:?}", on.pos_of(f));
        }
        // the forced greet, as main.rs `tick_forcegreet` runs it (the story's place for him the region's, `cross_world_driven`)
        let Some(dir) = crate::simhost::find_catalog("bindings.txt").and_then(|p| p.parent().map(|d| d.to_path_buf())) else { return };
        let Ok(mut story) = crate::story::Story::load(&dir) else { return };
        let text = std::fs::read_to_string(dir.join("packages.txt")).unwrap();
        // the leg's ledger at the gate: MQ102A 50 (Alvor's talk) then 55; 000D1984 never set
        story.set_stage(0x2BF9C, 50, 1.0);
        story.set_stage(0x2BF9C, 55, 1.0);
        assert!(story.server_moved(GATE_GUARD, W, p), "the story's place for him: the region's");
        let party: Vec<crate::forcegreet::Candidate> = poses.iter().enumerate().map(|(i, &pos)| crate::forcegreet::Candidate { conn: i as u16 + 1, pos, space: W, sneaking: false }).collect();
        let greet_within = |story: &mut crate::story::Story, server_run: Vec<u32>| -> Option<(u16, f64)> {
            let mut greets = crate::forcegreet::ForceGreets::new(Some(text.clone()));
            greets.walk = true;
            for k in 0..120u64 {
                let clock = 2.0 + k as f64 * 0.5;
                let mut npcs = story.alias_actors();
                let have: BTreeSet<u32> = npcs.iter().map(|x| x.0).collect();
                let refs: Vec<(u32, u32)> = {
                    let (model, _, _) = story.parts();
                    crate::forcegreet::base_greeter_forms(std::iter::empty(), server_run.clone(), &have).into_iter().map(|f| (f, model.base_of(f))).collect()
                };
                npcs.extend(greets.base_greeters(&refs));
                greets.clock = clock;
                greets.quests = story.package_quests();
                let (model, _, _) = story.parts();
                let mut env = crate::papyrus::model::ModelEnv::new(model);
                let pass = greets.pass(&mut env, &npcs, &BTreeMap::new(), &party, &BTreeSet::new(), k + 1);
                for l in pass.log.iter().filter(|l| l.contains("DC9E4")) {
                    println!("r792 {clock:5.1} {l}");
                }
                if let Some(g) = pass.greets.iter().find(|g| g.npc == GATE_GUARD) {
                    return Some((g.conn, clock));
                }
            }
            None
        };
        // off: no game reports him in the sim and the server runs nobody there: nobody greets in a minute
        assert_eq!(greet_within(&mut story, Vec::new()), None, "off: no greet (the gate stays locked)");
        // on: the server's guard greets a player of the party
        let server_run: Vec<u32> = on.cross_world_driven().into_iter().map(|x| x.0).collect();
        let g = greet_within(&mut story, server_run);
        println!("r792 on: the greet {g:?}");
        assert!(g.is_some_and(|(c, t)| (1..=3).contains(&c) && t < 30.0), "on: his ForceGreet branch fires for a player of the party: {g:?}");
    }

    /// (r795, 12-17) The party already at Whiterun's gate when the stream starts (a save point near the gate; r795's local server run,
    /// local-001301: the players there within a second of the server's first pass). The gate's cells load in the stream's first steps and
    /// the Tamriel region is made then, between two of the once-a-second hand-outs of the story's facts (r792's `hand_facts`): before, it
    /// adopted the guard without them, his WhiterunGateGuardForcegreet's GetStageDone 000D1984 10 could not be decided, and the region
    /// refused him for good ("stays its games' engines'"): nobody at his post, nobody to greet. Now a region has the facts before its first
    /// adoption, and the guard is the server's at his post as after the walk from Riverwood.
    #[test]
    fn r795_a_party_that_starts_at_the_gate_finds_the_guard_the_servers_at_his_post() {
        let Some((on, _, _)) = r792_walk_to_the_gate_from(true, [19260.0, -7330.0, -3600.0]) else { return };
        let at = on.pos_of(GATE_GUARD);
        println!("r795 at the gate from the start: the guard driven {}, at {at:?}; cross-world {:08X?}", on.driven(GATE_GUARD), on.cross_world_driven().iter().map(|x| x.0).collect::<Vec<_>>());
        let (space, p) = at.expect("the Tamriel region drives the gate guard");
        let off_post = ((p[0] - GATE_POST[0]).powi(2) + (p[1] - GATE_POST[1]).powi(2)).sqrt();
        assert!(space == W && off_post < 200.0, "at his post outside the gate in Tamriel ({off_post:.0} from 000D1986): {at:?}");
        assert!(on.cross_world_driven().iter().any(|x| x.0 == GATE_GUARD && x.1 == W), "one of the cross-world actors main.rs gives the forced greets");
    }

    /// (r638) Gym scene riften-market-by-schedule, headless (the live path: WorldStream + the exterior region + the schedule, real data):
    /// the server's clock at 10:30 (`hour 10.5`), three players at the scene's spots by Riften's market, 150 s of real time at the
    /// default timescale. Prints where the server has Drifa 00019DCF and Bolli 00019DD7 (driven? where? their class) every 15 s.
    #[test]
    fn r638_riften_market_by_schedule_headless() {
        for start in [10.5, 8.0, 9.5] {
            riften_market(start);
        }
    }

    /// One run: the server's clock at `start` while the region is made, `hour 10.5` 5 s later (the gym's fixture after the fresh start).
    fn riften_market(start: f64) {
        const RIFTEN: u32 = 0x16BB4;
        const MARKER: [f32; 2] = [173106.0, -97322.0];
        let Some(sched) = crate::schedule::Schedules::installed() else { return };
        let Some(bank) = sk_sim::cellbank::find_bank().and_then(|d| sk_sim::cellbank::Bank::open(&d, 256).ok()).map(Arc::new) else { return };
        let world = home("/.cache/sk-allq/world.txt").or_else(|| home("/sk-allq/world.txt")).unwrap();
        let packages = crate::simhost::find_catalog("packages.txt").and_then(|p| std::fs::read_to_string(p).ok()).unwrap();
        let mut ws = WorldStream::new(WsCfg { budget: 1000, actors_in_state: false, ..WsCfg::default() }, Some(bank), Some(&world), INN).built_in_step();
        let actors: Vec<_> = ws.exterior_actors().copied().collect();
        let mut n = StreamNpcs::new(Cfg::default(), Some(Shared::build(Some(&world), Some(&packages), &actors)));
        n.set_schedules(sched);
        for (p, at) in [(1u16, [173000.0, -97000.0, 11110.0]), (2, [173150.0, -97050.0, 11110.0]), (3, [173250.0, -96950.0, 11110.0])] {
            ws.pose(p, RIFTEN, at);
            ws.hello(p);
        }
        let mut lines = Vec::new();
        let mut last = BTreeMap::new();
        for k in 0..=600 {
            let t = k as f64 * 0.25;
            let hour = if t < 5.0 { start } else { 10.5 + (t - 5.0) * 20.0 / 3600.0 };
            let said = ws.step();
            n.set_hour(Some(hour));
            // (enabled: the server's data says both are enabled, as the live server's does: round 370's log adopted both)
            for l in n.on_stream(&said, &ws, t, &BTreeMap::new(), true, &|_, _| None, &|_| Some(true), &|_| None) {
                if l.contains("19DD7") || l.contains("19DCF") || l.contains("the schedule") {
                    lines.push(format!("start {start} t={t:.1} {l}"));
                }
            }
            n.advance(t, Some(hour));
            if k % 60 == 0 {
                for f in [0x19DCF_u32, 0x19DD7] {
                    let loaded = ws.loaded(Space::Exterior(RIFTEN));
                    let at = n.pos_of(f);
                    let off = at.map(|(_, p)| ((p[0] - MARKER[0]).powi(2) + (p[1] - MARKER[1]).powi(2)).sqrt());
                    let class = if n.driven(f) { "driven".to_string() } else { n.exterior_class(f, RIFTEN, ws.placed_cell(f), &loaded) };
                    lines.push(format!("start {start} t={t:.1} h={hour:.2} {f:08X}: {class}; at {at:?}, {off:?} from the marker; scheduled {:?}", n.scheduled.get(&f)));
                    last.insert(f, off);
                }
            }
        }
        for l in &lines {
            println!("r638 riften: {l}");
        }
        for (f, off) in last {
            assert!(off.is_some_and(|o| o <= 700.0), "start {start}: {f:08X} at the market at the end: {off:?}");
        }
    }

    /// (r637, SK_DEFAULT_PACKAGES) r634's measure with the region taking foes: 13 of its 14 foes were "no package list for <base> in the
    /// export" (leveled picks whose only packages are a default package list, `ND`). With AI.md 4.1 step 3 ported the region decides
    /// them from that list. Off (this thread only): r634's count, the failing half.
    #[test]
    fn r637_the_leg09_foes_are_decided_by_their_default_package_lists() {
        const LEG09: [f32; 3] = [10728.0, -46919.0, 234.0];
        sk_sim::packages::set_template_packages_off_here(true); // (r849: the template pass is on by default; r637 is the lists without it)
        sk_sim::packages::set_default_packages_off_here(true);
        let before = live_census(LEG09, true);
        sk_sim::packages::set_default_packages_off_here(false);
        let after = live_census(LEG09, true);
        sk_sim::packages::set_template_packages_off_here(false);
        let Some((before, driven_before)) = before else { return };
        let (after, driven_after) = after.unwrap();
        println!("r637 live census at leg 09's foes, SK_DEFAULT_PACKAGES=0: {before:#?}\nfoes driven: {driven_before}");
        println!("r637 live census at leg 09's foes, SK_DEFAULT_PACKAGES=1: {after:#?}\nfoes driven: {driven_after}");
        let no_list = |c: &BTreeMap<String, usize>| c.iter().filter(|(k, _)| k.contains("no package list")).map(|x| x.1).sum::<usize>();
        assert!(no_list(&before) > 0, "the old selection has no list for the leveled foes: {before:?}");
        // (the rest: leveled-list templates 000EC968 x3, 000422AF, with no DPLT of their own: their template's lists, OPEN)
        assert!(no_list(&after) < no_list(&before), "{before:?} -> {after:?}");
        assert!(driven_after > driven_before, "the region decides foes from their default lists: {driven_before} -> {driven_after}");
    }

    /// (r662, SK_ADOPT_RUNS) Leg 09's animals (hares 0006E279 0006E296 0006E297, base 0006DC9D HareRace; foxes 00105A24 00105A25,
    /// base 000EC968, a leveled fox; all `DPLT` 0010D483) walk DefaultCreatureSandboxEditorLocation4000 0010D485, a package with its own tree (PKCU
    /// template 0: `T 0010D485` Sequence[Travel, UnlockDoors, Sandbox], Location near the editor location). The region took them and
    /// put_on held them in their placed pose ("its template's procedure tree isn't in the export"). Now `adopt` takes an NPC only when
    /// the region runs its chosen package (`Region::runs_package`); the refused stay their games' with the reason. Off: taken (the
    /// failing half). Every NPC the region drives with the rule on runs its package.
    #[test]
    fn r662_a_region_takes_no_npc_to_hold_its_placed_pose() {
        const LEG09: [f32; 3] = [10728.0, -46919.0, 234.0];
        sk_sim::packages::set_template_packages_off_here(false); // (r660's template pass on: what r662 measured)
        // (r849) the rule on what the region cannot run: the Sandbox leaf off on this thread, as it was; then on: nobody is refused for it
        crate::simhost::set_sandbox_anywhere_here(Some(false));
        crate::simhost::set_adopt_runs_here(Some(false));
        let before = live_census(LEG09, true);
        crate::simhost::set_adopt_runs_here(Some(true));
        let after = live_census(LEG09, true);
        crate::simhost::set_sandbox_anywhere_here(None);
        let now = live_census(LEG09, true);
        crate::simhost::set_adopt_runs_here(None);
        let Some((before, driven_before)) = before else { return };
        let (after, driven_after) = after.unwrap();
        let (now, _) = now.unwrap();
        println!("r849 live census at leg 09, SK_ADOPT_RUNS=1, the Sandbox leaf on: {now:#?}");
        assert!(!now.keys().any(|k| k.contains("0010D485")), "the region runs the animals' Travel, UnlockDoors, Sandbox: {now:?}");
        println!("r662 live census at leg 09, SK_ADOPT_RUNS=0: {before:#?}\nfoes driven: {driven_before}");
        println!("r662 live census at leg 09, SK_ADOPT_RUNS=1: {after:#?}\nfoes driven: {driven_after}");
        let n = |c: &BTreeMap<String, usize>, k: &str| c.iter().filter(|(x, _)| x.contains(k)).map(|x| x.1).sum::<usize>();
        assert_eq!(n(&before, "would hold its placed pose"), 0, "off: no such refusal: {before:?}");
        let held = n(&after, "would hold its placed pose");
        assert!(held > 0, "on: the creatures on 0010D485 are refused with the reason: {after:?}");
        assert!(after.keys().any(|k| k.contains("would hold its placed pose on 0010D485")), "{after:?}");
        let server = |c: &BTreeMap<String, usize>| n(c, "the server's");
        assert_eq!(server(&before) as i64 - server(&after) as i64, held as i64, "exactly the refused ones left the region: {before:?} {after:?}");
    }

    /// (r660, SK_TEMPLATE_PACKAGES) r637 left "the rest" of leg 09's foes as "no package list for <base> in the export": leveled-list
    /// templates 000EC968 and 000422AF with no lists of their own. With the engine's template pass (docs/re/AI.md 4.1.1) the region
    /// reads 000EC968's lists from its leveled leaves (all give `DPLT` 0010D483) and names 000422AF's as the pick's (its leaves differ).
    /// Off (this thread only): r637's census, the failing half.
    #[test]
    fn r660_the_leg09_template_foes_are_decided_by_their_templates_lists() {
        const LEG09: [f32; 3] = [10728.0, -46919.0, 234.0];
        // (r662) the selection's decision is measured here, with SK_ADOPT_RUNS off: on, the foes it decides (0010D485, 0010F587 ...)
        // are refused because the region would hold them in their placed pose (r662_a_region_takes_no_npc_to_hold_its_placed_pose)
        crate::simhost::set_adopt_runs_here(Some(false));
        sk_sim::packages::set_template_packages_off_here(true);
        let before = live_census(LEG09, true);
        sk_sim::packages::set_template_packages_off_here(false);
        let after = live_census(LEG09, true);
        crate::simhost::set_adopt_runs_here(None);
        let Some((before, driven_before)) = before else { return };
        let (after, driven_after) = after.unwrap();
        println!("r660 live census at leg 09's foes, SK_TEMPLATE_PACKAGES=0: {before:#?}\nfoes driven: {driven_before}");
        println!("r660 live census at leg 09's foes, SK_TEMPLATE_PACKAGES=1: {after:#?}\nfoes driven: {driven_after}");
        let no_list = |c: &BTreeMap<String, usize>| c.iter().filter(|(k, _)| k.contains("no package list")).map(|x| x.1).sum::<usize>();
        assert!(no_list(&before) > 0, "r637's lists: the templated foes have none: {before:?}");
        assert_eq!(no_list(&after), 0, "every base's lists resolved or named as the pick's: {after:?}");
        assert!(driven_after > driven_before, "the region decides the templated foes: {driven_before} -> {driven_after}");
    }

    /// (r637, SK_REGION_TAKES_BACK) A foe an exterior region had, taken by a fight (`take`), handed back calm where the fight left him
    /// (fights.rs `Out::Calm`): the region adopts him again there (`give_back`), not the next game that reports him. Before, `taken`
    /// kept him out for the session ("a fight took it"), and the reporting game's engine ran him. Off: the old rule.
    #[test]
    fn r637_a_calm_foe_goes_back_to_his_region() {
        let Some((mut ws, mut n)) = setup() else { return };
        ws.pose(1, W, FRONT);
        ws.hello(1);
        for k in 0..12 {
            step(&mut ws, &mut n, k as f64 * 0.25);
        }
        let g = GUARDS[1];
        assert!(n.driven(g));
        let (w, at, _) = n.take(g).unwrap();
        assert!(!n.driven(g) && n.unadopted_why(g, W, None, &[]) == "a fight took it");
        let moved = [at[0] + 150.0, at[1], at[2]];
        assert_eq!(n.give_back(0xDEAD, W, moved, 0.0, &ws.loaded(Space::Exterior(W))), None, "never a region's: not given");
        assert_eq!(n.give_back(g, 0x1A26F, moved, 0.0, &ws.loaded(Space::Exterior(W))), None, "another space: not given");
        let back = n.give_back(g, w, moved, 0.0, &ws.loaded(Space::Exterior(W)));
        if !region_takes_back_on() {
            assert_eq!(back, None, "off: the old rule");
            return;
        }
        assert_eq!(back, Some(W));
        for k in 12..20 {
            step(&mut ws, &mut n, k as f64 * 0.25);
        }
        assert!(n.driven(g), "the region runs him again: {:?}", n.legacy(W).get(&g));
        let (_, p) = n.pos_of(g).unwrap();
        assert!(((p[0] - moved[0]).powi(2) + (p[1] - moved[1]).powi(2)).sqrt() < 400.0, "from where the fight left him: {p:?} vs {moved:?}");
    }

    /// (r637, SK_REGION_HOLD) Leg 04's start-up order (batch-1211-1137/bd30cd47-1, server.log: `=== fresh server` l.1842, the games'
    /// first batches l.3075 with 18 `npc own: ... (first claim); game-run as no server region in its space`, then `a region for
    /// x-0000003C` l.3141): a player posed in Skyrim at the bandits 0009B0DB/C/D (13480, -53732), a game's report of one before the
    /// stream's first update. Before: a first claim with no region is granted (the class "no server region"). Now it is held while the
    /// region is coming, the region comes with the first update and adopts him, and a hold that outlives `REGION_HOLD_S` is granted.
    #[test]
    fn r637_a_first_claim_before_the_spaces_region_is_held_not_granted() {
        const LEG04: [f32; 3] = [13480.0, -53732.0, 967.0];
        let on = region_hold_on();
        // the rule by itself (the order of events, the bound)
        assert_eq!(hold_first_claim(on, true, true, true, false, None, 0.0), if on { RegionHold::Hold } else { RegionHold::No });
        if !on {
            return;
        }
        assert_eq!(hold_first_claim(true, true, true, true, false, Some(0.0), REGION_HOLD_S - 0.1), RegionHold::Hold);
        assert_eq!(hold_first_claim(true, true, true, true, false, Some(0.0), REGION_HOLD_S), RegionHold::Expired);
        assert_eq!(hold_first_claim(true, true, true, true, true, Some(0.0), 1.0), RegionHold::No, "the region is up: the drivers decide");
        assert_eq!(hold_first_claim(true, false, true, true, false, None, 0.0), RegionHold::No, "an owned actor: the usual rules");
        assert_eq!(hold_first_claim(true, true, false, true, false, None, 0.0), RegionHold::No, "an interior or a space the stream lacks");
        assert_eq!(hold_first_claim(true, true, true, false, false, None, 0.0), RegionHold::No, "no exterior NPCs on the server: no region will come");
        // the real stream: posed, no update yet: the space is a streamed exterior with no region (the log's l.3075)
        let Some((mut ws, mut n)) = setup() else { return };
        ws.pose(1, W, LEG04);
        ws.hello(1);
        assert_eq!(ws.classify(W), Some(Space::Exterior(W)));
        assert!(n.active() && !n.has_region(W));
        assert_eq!(hold_first_claim(true, true, ws.classify(W) == Some(Space::Exterior(W)), n.active(), n.has_region(W), None, 0.0), RegionHold::Hold);
        // the first update brings the region (l.3141); the held claim's actor is then a driver's question, not a game's
        for k in 0..12 {
            step(&mut ws, &mut n, k as f64 * 0.25);
        }
        assert!(n.has_region(W));
        assert_eq!(hold_first_claim(true, true, true, n.active(), n.has_region(W), Some(0.0), 3.0), RegionHold::No);
    }

    #[test]
    fn riverwoods_placed_npcs_run_in_the_servers_exterior_region_and_park_with_their_cells() {
        let Some((mut ws, mut n)) = setup() else { return };
        ws.pose(1, W, FRONT);
        ws.hello(1);
        let mut outs = Vec::new();
        for k in 0..12 {
            outs.extend(step(&mut ws, &mut n, k as f64 * 0.25));
        }
        for g in GUARDS {
            assert!(n.driven(g), "{g:08X} driven: {:?}", n.legacy(W).get(&g));
        }
        assert!(!n.driven(SONS) && n.legacy(W)[&SONS].contains("disabled at the start"), "never a disabled actor shown");
        assert!(n.take_changed(), "the games are told the new puppets");
        assert!(!n.take_changed(), "and not again with nothing new (each resend makes every game re-take its puppets)");
        // the games get the region's batches for the space (kNpcBatch with space 0x3C) carrying the guards
        let batched: BTreeSet<u32> = outs
            .iter()
            .filter_map(|o| match o {
                fights::Out::Batch(sp, b) if *sp == W => crate::net::Batch::decode(b),
                _ => None,
            })
            .flat_map(|b| b.entries().into_iter().map(|e| e.form_id))
            .collect();
        assert!(GUARDS.iter().all(|g| batched.contains(g)), "{batched:?}");
        let (_, at) = n.pos_of(GUARDS[0]).unwrap();
        // walk 6 cells east: the guards' cell unloads, they are parked; back: the same NPCs, where they were
        ws.pose(1, W, [FRONT[0] + 6.0 * 4096.0, FRONT[1], 0.0]);
        for k in 12..16 {
            step(&mut ws, &mut n, k as f64 * 0.25);
        }
        assert!(GUARDS.iter().all(|g| !n.driven(*g)) && n.parked.len() >= 3, "parked with their cell");
        ws.pose(1, W, FRONT);
        for k in 16..24 {
            step(&mut ws, &mut n, k as f64 * 0.25);
        }
        assert!(GUARDS.iter().all(|g| n.driven(*g)));
        assert_eq!(n.pos_of(GUARDS[0]).unwrap().1, at, "restored where it was");
        // a fight takes one: out of the region, never adopted again
        assert!(n.take(GUARDS[1]).is_some() && !n.driven(GUARDS[1]));
        // everyone leaves the space: its region ends
        ws.leave(1);
        for k in 24..28 {
            step(&mut ws, &mut n, k as f64 * 0.25);
        }
        assert!(n.driven_forms().is_empty() && n.regions.is_empty());
    }

    /// (r1084) A guard of Riverwood whose region left him `cells` cells from his home, parked there: as a walk and an unload leave him.
    fn parked_off(n: &mut StreamNpcs, ws: &WorldStream, f: u32, cells: (f32, f32)) -> ([f32; 3], [f32; 3]) {
        let (_, home, _) = n.take(f).expect("his region has him");
        let at = [home[0] + cells.0 * 4096.0, home[1] + cells.1 * 4096.0, home[2]];
        assert_eq!(n.give_back(f, W, at, 0.0, &ws.loaded(Space::Exterior(W))), Some(W));
        (home, at)
    }

    fn riverwood(on: bool) -> Option<(WorldStream, StreamNpcs)> {
        let (mut ws, mut n) = setup()?;
        n.cfg.parked_not_lost = on;
        ws.pose(1, W, FRONT);
        ws.hello(1);
        for k in 0..12 {
            step(&mut ws, &mut n, k as f64 * 0.25);
        }
        GUARDS.iter().for_each(|&g| assert!(n.driven(g), "{g:08X}"));
        Some((ws, n))
    }

    /// (r1084, SK_PARKED_NOT_LOST) Build 472's 00105A25: parked in a cell the party left, its home in one its games still have. The server's
    /// place for it is where its region left it, which no game can show; by its home (the switch off) a report of it kept a body there.
    #[test]
    fn r1084_a_parked_actor_is_where_its_region_left_it_not_at_its_home() {
        for on in [false, true] {
            let Some((ws, mut n)) = riverwood(on) else { return };
            let (home, at) = parked_off(&mut n, &ws, GUARDS[0], (-6.0, 0.0));
            assert_eq!(n.unadopted_why(GUARDS[0], W, None, &[]), "parked: its cell unloaded");
            let shown = |p: (u32, [f32; 3])| crate::norun::may_show(&[(W, FRONT)], p.0, p.1, false);
            let place = n.parked_place(GUARDS[0], Some((W, home))).unwrap_or((W, home)); // (main.rs `keep_reported`: else the story's)
            assert_eq!(place.1, if on { at } else { home }, "on {on}");
            assert_eq!(shown(place), !on, "on {on}: kept with no driver only where a game may show it");
        }
    }

    /// (r1084) The story moves a parked one (MoveTo) into a loaded cell: its region's again. Off: parked for as long as the party stays.
    #[test]
    fn r1084_a_parked_actor_the_story_moves_beside_the_party_is_driven() {
        for on in [false, true] {
            let Some((mut ws, mut n)) = riverwood(on) else { return };
            let (home, _) = parked_off(&mut n, &ws, GUARDS[0], (-6.0, 0.0));
            for (k, story) in [(12, home), (13, home), (14, FRONT), (15, FRONT), (16, FRONT), (17, FRONT)] {
                n.story_places = [(GUARDS[0], (W, story))].into();
                step(&mut ws, &mut n, k as f64 * 0.25);
                if k < 14 {
                    assert!(!n.driven(GUARDS[0]), "parked: its place is in no loaded cell, whatever its home");
                }
            }
            assert_eq!(n.driven(GUARDS[0]), on, "on {on}: {}", n.unadopted_why(GUARDS[0], W, None, &[]));
        }
    }

    /// (r1084) One waiting in the queue away from its placed cell, when the cell it stands in goes and its placed one stays: parked, and
    /// driven when that cell comes again. Off: dropped, "its placed cell is loaded, not adopted yet", and no one asks for it.
    #[test]
    fn r1084_a_queued_actor_whose_cell_goes_is_parked_not_dropped() {
        for on in [false, true] {
            let Some((mut ws, mut n)) = riverwood(on) else { return };
            parked_off(&mut n, &ws, GUARDS[0], (-2.0, 0.0)); // (cell (2, -12): the square's last column)
            assert!(n.queued(GUARDS[0]), "its cell is loaded: queued");
            n.cfg.adopt_budget = 0; // (its turn has not come when the party moves on)
            ws.pose(1, W, [FRONT[0] + 4096.0, FRONT[1], 0.0]);
            for k in 12..16 {
                step(&mut ws, &mut n, k as f64 * 0.25);
            }
            assert!(!n.queued(GUARDS[0]) && !n.driven(GUARDS[0]));
            assert_eq!(n.parked.contains_key(&GUARDS[0]), on, "on {on}");
            n.cfg.adopt_budget = 8;
            ws.pose(1, W, FRONT);
            for k in 16..24 {
                step(&mut ws, &mut n, k as f64 * 0.25);
            }
            assert_eq!(n.driven(GUARDS[0]), on, "on {on}: {}", n.unadopted_why(GUARDS[0], W, ws.placed_cell(GUARDS[0]), &ws.loaded(Space::Exterior(W))));
        }
    }

    /// (r1084) Build 472's stall-mq105-10-travel itself: the creature 00105A25 where the run's saves had it, (12566, -43059), 278 units from
    /// its cell's west edge; the party in cell (5, -11), whose square ends at column 2. The region has it in
    /// column 2, the party goes on to cell (6, -11), and column 2 goes (`+0 -7 cells`). #3's report of it is judged by the server's place.
    #[test]
    fn r1084_the_creature_of_build_472_walked_out_of_its_cell_and_parked() {
        const CREATURE: u32 = 0x105A25;
        const HOME: [f32; 3] = [12566.0, -43059.0, 332.0];
        let col = |x: i32| [x as f32 * 4096.0 + 2048.0, -11.0 * 4096.0 + 2048.0, 0.0];
        for on in [false, true] {
            let Some((mut ws, mut n)) = setup_with(|w| {
                let line = w.lines().find(|l| l.starts_with("R 00105A25 ")).expect("world.txt places it").to_string();
                let mut v: Vec<String> = line.split(' ').map(String::from).collect();
                (0..3).for_each(|i| v[4 + i] = format!("{:.1}", HOME[i]));
                w.replace(&line, &v.join(" "))
            }) else { return };
            n.cfg.parked_not_lost = on;
            ws.pose(1, W, col(5));
            ws.hello(1);
            let mut t = 0.0;
            for put in [true, false] {
                for _ in 0..30 {
                    step(&mut ws, &mut n, t);
                    t += 0.1;
                }
                assert!(n.driven(CREATURE));
                if put {
                    // (its walk over the edge, put: tools/test/parked_actor_wire.py has the region's own Sandbox walk it there)
                    n.take(CREATURE);
                    n.give_back(CREATURE, W, [HOME[0] - 700.0, HOME[1], HOME[2]], 0.0, &ws.loaded(Space::Exterior(W)));
                }
            }
            assert_eq!(CellKey::at(W, n.pos_of(CREATURE).unwrap().1).x, 2);
            ws.pose(1, W, col(6));
            for _ in 0..20 {
                step(&mut ws, &mut n, t);
                t += 0.1;
            }
            let loaded = ws.loaded(Space::Exterior(W));
            assert_eq!(n.unadopted_why(CREATURE, W, ws.placed_cell(CREATURE), &loaded), "parked: its cell unloaded");
            assert!(loaded.contains(&CellKey::at(W, HOME)), "its home's cell is still loaded");
            let place = n.parked_place(CREATURE, Some((W, HOME))).unwrap_or((W, HOME)); // (main.rs `keep_reported`: else the story's)
            println!("r1084 on {on}: after {t:.0} s the server has it at {place:?}");
            assert_eq!(crate::norun::may_show(&[(W, col(6))], place.0, place.1, false), !on, "on {on}: a body kept there with no driver");
            // the party comes back: driven again, from where it was
            ws.pose(1, W, col(5));
            for _ in 0..40 {
                step(&mut ws, &mut n, t);
                t += 0.1;
            }
            assert!(n.driven(CREATURE));
        }
    }

    /// (r1163) One his region walked 1,200 units and parked when the party left, then killed by a script: he lies where the region left him, not where
    /// the plugin placed him; one the story has moved since lies where the story put him.
    #[test]
    fn r1163_one_a_script_kills_while_parked_lies_where_his_region_left_him() {
        use crate::serverplace::dead_at;
        let Some((mut ws, mut n)) = setup() else { return };
        n.cfg.parked_not_lost = true;
        ws.pose(1, W, [FRONT[0], FRONT[1], 0.0]);
        ws.hello(1);
        let mut t = 0.0;
        let mut run = |ws: &mut _, n: &mut _, steps: u32| (0..steps).for_each(|_| {
            step(ws, n, t);
            t += 0.1;
        });
        run(&mut ws, &mut n, 30);
        let (_, placed) = n.pos_of(GUARDS[0]).expect("his region has him");
        let stood = [placed[0] + 1200.0, placed[1], placed[2]];
        n.take(GUARDS[0]);
        n.give_back(GUARDS[0], W, stood, 0.0, &[]); // (his walk, put; his cell is not loaded: parked there)
        assert!(n.pos_of(GUARDS[0]).is_none(), "no driver has him");
        let home = Some((W, placed));
        let at = |on, story| dead_at(on, n.pos_of(GUARDS[0]), n.left_place(GUARDS[0], story), story).unwrap().1;
        assert_eq!(at(false, home), placed, "off (the fault): every game told he lies 1,200 units from where he stood");
        assert_eq!(at(true, home), stood);
        assert!(n.left_place(GUARDS[1], home).is_none(), "one his region has is asked of the region");
    }

    #[test]
    fn the_exterior_region_is_the_same_whatever_the_players_order() {
        let mut hashes = Vec::new();
        for order in [[1u16, 2, 3], [3, 1, 2]] {
            let Some((mut ws, mut n)) = setup() else { return };
            for p in order {
                ws.pose(p, W, [FRONT[0] + p as f32 * 300.0, FRONT[1], 0.0]);
                ws.hello(p);
            }
            // (12-17) with background builds (on by default since 446) the space's world is put in by a later step, at a moment the wall
            // clock decides: both orders wait for it before their timed steps (as worldstream.rs `until_world`), the stream's news of the
            // wait told in order, no time passed. Without the wait batch 448's early validation failed this test once on a loaded Mac (the
            // same forms, another state hash).
            for _ in 0..250 {
                if ws.world(Space::Exterior(W)).is_some() {
                    break;
                }
                std::thread::sleep(std::time::Duration::from_millis(20));
                let said = ws.step();
                n.on_stream(&said, &ws, 0.0, &BTreeMap::new(), false, &|_, _| None, &|_| None, &|_| None);
            }
            for k in 0..40 {
                step(&mut ws, &mut n, k as f64 * 0.1);
            }
            hashes.push((n.driven_forms(), n.state_hash(W)));
        }
        assert!(!hashes[0].0.is_empty());
        assert_eq!(hashes[0], hashes[1]);
    }

    #[test]
    fn off_drives_nothing() {
        let Some((mut ws, _)) = setup() else { return };
        let mut n = StreamNpcs::new(Cfg { on: false, ..Cfg::default() }, None);
        ws.pose(1, W, FRONT);
        ws.hello(1);
        for k in 0..5 {
            step(&mut ws, &mut n, k as f64);
        }
        assert!(n.driven_forms().is_empty() && !n.active());
    }

    // ---- (mq-run round 267) adoption by the schedule: exactly once, one place, a walker re-asked as game time passes ----

    /// Worldspace AAAA, three exterior cells in a row: Z (-1,0), A (0,0), B (1,0). A walker (A3, base B3) placed in Z at his home marker
    /// D4 (-3000,0); his market D3 (7000,0) in B, 9:00 x 4 h; home (D4) otherwise. His 9:00 walk is 10000 units (125 real s = 41.7 game
    /// min): into A at 3000 units (9:11:30), into B at 7096 (9:28), at the stall at 9:42. A second actor (A5, base B5) placed in A at
    /// (1000,0) whose only package is the same stall all day.
    const SW: &str = "T 000000A3 ACHR\nT 000000A5 ACHR\n\
C 0000C00A 00000000 0000AAAA 0 -1 0 0\nC 0000C00B 00000000 0000AAAA 0 0 0 0\nC 0000C00C 00000000 0000AAAA 0 1 0 0\n\
R 000000A3 000000B3 0000C00A -3000.0 0.0 0.0 0 0 0\n\
R 000000A5 000000B5 0000C00B 1000.0 0.0 0.0 0 0 0\n\
R 000000D3 0000003B 0000C00C 7000.0 0.0 0.0 0 0 0\n\
R 000000D4 0000003B 0000C00A -3000.0 0.0 0.0 0 0 0\n";
    const SP: &str = "N 000000B3 0000F031 0000F032\nN 000000B5 0000F051\n\
P 0000F031 Market9x4 type=18 flags=0 template=0001C254 sched=-1,-1,0,9,-1,240 loc=0,D3,256 target=-\n\
I 0000F031 00 Location loc=0,D3,256\n\
P 0000F032 Home type=18 flags=0 template=0001C254 sched=-1,-1,0,-1,-1,0 loc=0,D4,256 target=-\n\
I 0000F032 00 Location loc=0,D4,256\n\
P 0000F051 StallAllDay type=18 flags=0 template=0001C254 sched=-1,-1,0,-1,-1,0 loc=0,D3,256 target=-\n\
I 0000F051 00 Location loc=0,D3,256\n";
    const SWALK: u32 = 0xA3;
    const SSTALL: u32 = 0xA5;

    fn sk(x: i32) -> CellKey {
        CellKey { world: 0xAAAA, x, y: 0 }
    }

    /// The world stream's view without a cell bank: the cells the test says are loaded, the actors placed in them.
    struct Fake {
        placed: BTreeMap<CellKey, Vec<Actor>>,
        loaded: Vec<CellKey>,
    }

    impl StreamView for Fake {
        fn actors_of(&self, k: &CellKey) -> &[Actor] {
            self.placed.get(k).map_or(&[], |v| v.as_slice())
        }
        fn loaded(&self, _: Space) -> Vec<CellKey> {
            self.loaded.clone()
        }
        fn build_world(&self, _: Space) -> Option<sk_sim::phys::CellWorld> {
            None
        }
        fn players_in(&self, _: Space) -> Vec<u16> {
            Vec::new()
        }
    }

    fn sched_town() -> (Fake, StreamNpcs) {
        let mut placed: BTreeMap<CellKey, Vec<Actor>> = BTreeMap::new();
        placed.entry(sk(-1)).or_default().push(Actor { form: SWALK, base: 0xB3, pos: [-3000.0, 0.0, 0.0], yaw: 0.0, cell: 0xC00A });
        placed.entry(sk(0)).or_default().push(Actor { form: SSTALL, base: 0xB5, pos: [1000.0, 0.0, 0.0], yaw: 0.0, cell: 0xC00B });
        let actors: Vec<Actor> = placed.values().flatten().copied().collect();
        let mut n = StreamNpcs::new(Cfg::default(), Some(Shared::build(Some(SW), Some(SP), &actors)));
        n.set_schedules(crate::schedule::Schedules::build(SW, SP, None));
        (Fake { placed, loaded: Vec::new() }, n)
    }

    /// One server tick at game `hour`: the cells in `came` load (`v.loaded` already says them), the regions run to `t`.
    fn tick(v: &Fake, n: &mut StreamNpcs, came: &[CellKey], t: f64, hour: f64) -> Vec<String> {
        let said = Said { came: came.iter().map(|k| (Space::Exterior(0xAAAA), *k, true)).collect(), ..Said::default() };
        n.set_hour(Some(hour));
        let log = n.on_stream(&said, v, t, &BTreeMap::new(), true, &|_, _| None, &|_| Some(true), &|_| None);
        n.advance(t, Some(hour));
        log
    }

    /// How many times `form` is driven or queued across the regions (one actor, one place: at most 1).
    fn copies(n: &StreamNpcs, form: u32) -> usize {
        n.regions.values().map(|r| r.region.driven_npcs().iter().filter(|f| **f == form).count() + r.queue.iter().filter(|q| q.0.form == form).count()).sum::<usize>()
    }

    /// (round 267) The schedule has him elsewhere (his stall's cell B not loaded), then B loads: adopted at the stall, exactly once, and
    /// later loads and ticks never adopt him again.
    #[test]
    fn round267_elsewhere_then_that_cell_loads_adopted_there_exactly_once() {
        let (mut v, mut n) = sched_town();
        v.loaded = vec![sk(0)];
        tick(&v, &mut n, &[sk(0)], 0.0, 10.0);
        assert!(!n.driven(SSTALL) && copies(&n, SSTALL) == 0, "his stall is in B, not loaded: not adopted in A");
        assert_eq!(n.scheduled.get(&SSTALL).map(|x| x.1), Some(Sched::Elsewhere));
        v.loaded = vec![sk(0), sk(1)];
        tick(&v, &mut n, &[sk(1)], 0.25, 10.0);
        assert_eq!(copies(&n, SSTALL), 1, "adopted once");
        assert!(n.driven(SSTALL));
        let (_, at) = n.pos_of(SSTALL).unwrap();
        assert!((at[0] - 7000.0).abs() < 1.0 && at[1].abs() < 1.0, "at the stall: {at:?}");
        assert!(n.take_changed(), "the games told once");
        for i in 0..40 {
            let came = if i % 10 == 0 { vec![sk(0), sk(1)] } else { vec![] };
            tick(&v, &mut n, &came, 0.5 + i as f64 * 0.25, 10.0 + i as f64 / 240.0);
            assert_eq!(copies(&n, SSTALL), 1, "never a second copy");
        }
        assert!(!n.take_changed(), "nothing new to tell");
        assert_eq!(n.by_schedule, 2, "the stall-keeper and the walker (at 10:00 at his stall too), each once"); assert_eq!(copies(&n, SWALK), 1);
    }

    /// (round 267) Two players load A and B in the same update (and in either order): one actor, one place.
    #[test]
    fn round267_two_players_load_both_cells_one_actor_one_place() {
        for order in [[sk(0), sk(1)], [sk(1), sk(0)]] {
            let (mut v, mut n) = sched_town();
            v.loaded = vec![sk(0), sk(1)];
            tick(&v, &mut n, &order, 0.0, 10.0);
            for i in 1..8 {
                tick(&v, &mut n, &[], i as f64 * 0.25, 10.0);
            }
            assert_eq!(copies(&n, SSTALL), 1, "{order:?}");
            assert_eq!(n.positions().iter().filter(|p| p.0 == SSTALL).count(), 1);
            let (_, at) = n.pos_of(SSTALL).unwrap();
            assert!((at[0] - 7000.0).abs() < 1.0, "at the stall, not his placed spot in A: {at:?}");
        }
    }

    /// (round 267) A scheduled walker crosses from Z (not loaded) into A as game time passes with no new cell load: the time-based re-ask
    /// adopts him where the schedule has him then (in A, on his way), once; the games told once; never duplicated, never dropped.
    #[test]
    fn round267_a_walker_crossing_into_loaded_cells_as_time_passes() {
        let (mut v, mut n) = sched_town();
        v.loaded = vec![sk(0), sk(1)];
        tick(&v, &mut n, &[sk(0), sk(1)], 0.0, 8.5);
        assert_eq!(copies(&n, SWALK), 0, "8:30: at home in Z");
        assert_eq!(n.scheduled.get(&SWALK).map(|x| x.1), Some(Sched::Elsewhere));
        n.take_changed();
        // 8:30 -> 10:00 in real-time ticks of 0.25 s (5 game seconds each): no cell loads
        let (mut t, mut h) = (0.25, 8.5);
        let mut adopted_at = None;
        let mut told = 0;
        while h < 10.0 {
            let log = tick(&v, &mut n, &[], t, h);
            let c = copies(&n, SWALK);
            assert!(c <= 1, "never two copies at {h:.3}");
            if c == 1 && adopted_at.is_none() {
                let want = n.sched.as_ref().unwrap().spot(SWALK, &BTreeMap::new(), h as f32).unwrap();
                let at = n.regions.values().find_map(|r| r.queue.iter().find(|q| q.0.form == SWALK).map(|q| [q.0.pos.x, q.0.pos.y, q.0.pos.z])).or_else(|| n.pos_of(SWALK).map(|p| p.1)).unwrap();
                println!("adopted at {h:.4} at {at:?}; the schedule's spot then {:?}; log {log:?}", want.pos);
                assert!(at[0] >= 0.0 && at[0] < 4096.0 * 2.0, "in a loaded cell: {at:?}");
                // the re-ask's pass is at most a game minute old: within 240 units of the schedule's spot at the adopting tick
                assert!(dist2(at, want.pos.unwrap()) < 260.0, "where the schedule has him: {at:?} vs {:?}", want.pos);
                assert!(log.iter().any(|l| l.contains("A3") || l.contains("000000A3")), "the straight-line fallback said once: {log:?}");
                adopted_at = Some(h);
            }
            if adopted_at.is_some() {
                assert_eq!(c, 1, "never dropped at {h:.3}");
            }
            if n.take_changed() {
                told += 1;
            }
            t += 0.25;
            h += 5.0 / 3600.0;
        }
        let a = adopted_at.expect("adopted as time passed");
        assert!((9.0 + 11.0 / 60.0..9.0 + 14.0 / 60.0).contains(&a), "adopted as he entered A (9:11:30), at {a:.4}");
        assert_eq!(told, 1, "the games told once");
        assert_eq!(n.by_schedule, 2, "the stall-keeper at the first load, the walker by the re-ask");
        let noted = n.noted.len();
        assert_eq!(noted, 1, "the fallback note once per actor");
        println!("re-ask: {} spots, {} us in all", n.reasked, n.reask_us);
    }

    fn dist2(a: [f32; 3], b: [f32; 3]) -> f32 {
        ((a[0] - b[0]).powi(2) + (a[1] - b[1]).powi(2)).sqrt()
    }
}
