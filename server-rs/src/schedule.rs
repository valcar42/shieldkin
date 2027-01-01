//! (mq-run round 261) The server's schedule for an actor no game has loaded: which package is current at this game hour and where it puts
//! him, decided by the engine's own rule for a low-process actor (docs/re/AI.md 22, 22.1), not by simulating every tick. A pure function of
//! (the actor's data, the game hour, the quest stages its packages' conditions read): every restart and every late joiner get the same
//! answer. Switch `SK_SCHEDULE=1` (round 263: default OFF until the adoption tests and the census pins land, mq-run.md round 263); off,
//! the exterior regions adopt only the actors placed in their cells, at their placed spots.
//!
//! **The rule** (docs/re/AI.md 22.1):
//! - the current package is the engine's selection (the actor's list in order, the first whose schedule and conditions pass: packages.rs
//!   `select_engine_alias`, the conditions on the server's facts; what they read and the server does not know is said, not guessed);
//! - its place is the package's location point (TESPackage `sub_140437AC0`, `LocationPoint`): PLDT 0 near a reference, the reference's
//!   position; 1 in a cell, that cell (an interior: in it; an exterior: its grid origin, z 0); 2 / 3, the actor's editor location;
//! - a low-process actor walks there along its path in real time (`MovementAgentPathFollowerVirtual`, `follow_virtual`: speed x elapsed,
//!   a door's teleport crossed whole with no length). The package became current at the last schedule boundary of his list where the
//!   selection changed; the walk is from the previous package's place to this one's at `WALK_SPEED`, the elapsed real time being the
//!   game hours since that boundary x 3600 / the timescale. A long step (a wait, a sleep, a fast travel: above iSecondsToSleepPerUpdate)
//!   re-places him at the package's place at once (`long_catch_up`); the hours since the boundary cover it (a longer walk, never shorter).
//!
//! **OPEN (not guessed):** the path is straight lines through the load door (the navmesh road is longer: the arrival here is early by the
//! detour; round 63's far walks have the same approximation); the gait's exact speed is the actor state's speed for the path's gait
//! (`+0x1120B10`, not exported): `WALK_SPEED` is the documented ~80 units a second of a walk (npc-authority.md "Away from every game");
//! a PLDT 1 interior's own reference (the engine's point in the cell) is not exported, so the place is the cell with no point; PLDT 4-9
//! (a target, a linked reference, an alias) are not resolved; an interior to interior or a worldspace to worldspace walk (no single load
//! door) is not; a package whose selection changed by a quest stage (not a schedule boundary) has no start time here (taken as long
//! ago: arrived); GetInCell-style conditions read the actor's placed cell.
use crate::gamedata::navmesh::Navmeshes;
use sk_sim::cellbank::CellKey;
use sk_sim::packages::Packages;
use sk_sim::worlddata::{CondWorld, StoryFacts, WorldData};
use std::collections::BTreeMap;

/// The engine's default timescale (game seconds per real second).
pub const TIMESCALE: f32 = 20.0;
/// A walk's speed, units per real second (npc-authority.md: about 80 units a second; the gait's exact speed is OPEN, see above).
pub const WALK_SPEED: f32 = 80.0;

pub fn on() -> bool {
    on_with(FORCE.load(std::sync::atomic::Ordering::Relaxed), std::env::var("SK_SCHEDULE").ok().as_deref())
}

/// The switch from the flag's state (0: not given, 1: `--schedule 0`, 2: `--schedule 1`) and the environment's `SK_SCHEDULE`: the flag
/// wins; without it the environment's `1` is on, anything else off (round 263's default).
pub fn on_with(force: u8, env: Option<&str>) -> bool {
    match force {
        1 => false,
        2 => true,
        _ => env == Some("1"),
    }
}

static FORCE: std::sync::atomic::AtomicU8 = std::sync::atomic::AtomicU8::new(0);
/// (mq-run round 319) the server's `--schedule 1|0`: the same switch as `SK_SCHEDULE`, as a flag, so a gym scene can ask for it for its
/// own server (`server_flags = ["--schedule", "1"]`; a scene cannot set a server's environment). riften-market-by-schedule's first run
/// (batch-1204-2209/6e5cf321-1) had the schedule off: nothing in the launch could turn it on. Anything but `0` is on (as `--ragdoll-*`).
pub fn set_on(value: Option<&str>) {
    FORCE.store(force_of(value), std::sync::atomic::Ordering::Relaxed);
}
pub fn force_of(value: Option<&str>) -> u8 {
    if value == Some("0") { 1 } else { 2 }
}

/// A space: an interior cell, or an exterior worldspace.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum Space {
    Interior(u32),
    Exterior(u32),
}

impl Space {
    pub fn name(&self) -> String {
        match self {
            Space::Interior(c) => format!("i-{c:08X}"),
            Space::Exterior(w) => format!("x-{w:08X}"),
        }
    }
}

/// A load door of an interior: its spot inside, and where its teleport puts an actor (the space and spot).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Door {
    pub pos: [f32; 3],
    pub to: Space,
    pub to_pos: [f32; 3],
}

/// The world's places (world.txt's C and R lines, the interiors' load doors): what the schedule needs to put a package's location in a space.
#[derive(Clone, Debug, Default)]
pub struct Atlas {
    /// cell -> (worldspace, interior, grid x, grid y)
    pub cells: BTreeMap<u32, (u32, bool, i32, i32)>,
    /// reference -> (cell, position)
    pub refs: BTreeMap<u32, (u32, [f32; 3])>,
    /// placed actor -> base
    pub actors: BTreeMap<u32, u32>,
    /// package -> its P line's PLDT (type, value, radius), for a package with no Location input (packages.txt `loc=`)
    pub pkg_loc: BTreeMap<u32, (i32, u32, u32)>,
    /// interior cell -> its load doors
    pub doors: BTreeMap<u32, Vec<Door>>,
    /// (round 263) reference -> its linked references (keyword or 0, the linked reference): world.txt's R lines' `kw:ref` tokens
    pub links: BTreeMap<u32, Vec<(u32, u32)>>,
    /// (round 263) package -> its P line's target (PTDA type, value), for a package with no SingleRef input
    pub pkg_target: BTreeMap<u32, (i32, u32)>,
    /// (round 263) the load doors as a graph, both ways: space -> (the door's spot there, the space it leads to, the spot it puts you)
    pub edges: BTreeMap<Space, Vec<([f32; 3], Space, [f32; 3])>>,
    /// (r618) a linked reference (a patrol route's node: an R line's link source or target) -> its base, for the node's kind
    pub node_base: BTreeMap<u32, u32>,
    /// (r618) the bases world.txt's T lines type IDLM (idle markers) and FURN (furniture): a patrol node's kind
    pub idle_markers: std::collections::BTreeSet<u32>,
    pub furniture: std::collections::BTreeSet<u32>,
    /// (r618) reference -> its patrol idle time in seconds (REFR XPRD: world.txt `PI` lines, or the `SK_PATROL_IDLE` side file)
    pub patrol_idle: BTreeMap<u32, f32>,
    /// (r618) a `PIK` line was read: the idle times are in the data (a node with none has none)
    pub patrol_idle_known: bool,
    /// (r621) the load doors whose way is in `edges` (a door and its teleport partner: one way, both directions), so an exterior's
    /// file does not add again a door an interior's file gave (`add_exterior_doors`)
    pub door_refs: std::collections::BTreeSet<u32>,
}

/// (r621) `SK_SCHEDULE_EXTERIOR_DOORS` (default on; 0: off, only the interiors' door files as before): `Atlas::add_doors_from` reads
/// the exteriors' `x-<worldspace>--<grid>-doors.json` too, so a city worldspace's gate (Solitude, Whiterun: an exterior-to-exterior
/// door) and an interior whose door is known only from the outside join the graph.
pub fn exterior_doors_on() -> bool {
    match EXTERIOR_DOORS.load(std::sync::atomic::Ordering::Relaxed) {
        1 => false,
        2 => true,
        _ => std::env::var("SK_SCHEDULE_EXTERIOR_DOORS").map_or(true, |v| v != "0"),
    }
}
static EXTERIOR_DOORS: std::sync::atomic::AtomicU8 = std::sync::atomic::AtomicU8::new(0);
/// (tests) force `exterior_doors_on` (None: the environment's).
pub fn set_exterior_doors(v: Option<bool>) {
    EXTERIOR_DOORS.store(match v { None => 0, Some(false) => 1, Some(true) => 2 }, std::sync::atomic::Ordering::Relaxed);
}

/// One load door of a doors file (the cell bake's object: its key, `teleport`, `teleport_to`, `pos`, `flags`).
struct DoorObj {
    door: Option<u32>,
    other: u32,
    pos: [f32; 3],
    to_pos: [f32; 3],
    flags: u32,
}

/// The load doors of a doors file. (No JSON library here: each door object's keys come in the bake's order -- `"<ref>": {"locked",
/// "lock", "load", "teleport", "teleport_to", .., "pos", .., "flags", "story"`.)
fn door_objs(json: &str) -> Vec<DoorObj> {
    let num3 = |t: &str, key: &str| -> Option<[f32; 3]> {
        let i = t.find(key)? + key.len();
        let rest = &t[i..];
        let v: Vec<f32> = rest[..rest.find(']')?].split(',').take(3).filter_map(|x| x.trim().parse().ok()).collect();
        (v.len() == 3).then(|| [v[0], v[1], v[2]])
    };
    let parts: Vec<&str> = json.split("\"load\": ").collect();
    let mut out = Vec::new();
    for k in 1..parts.len() {
        let part = parts[k];
        if !part.starts_with("true") {
            continue;
        }
        // the door's own reference: the key before its object, at the end of the text before "load"
        let prev = parts[k - 1];
        let door = prev.rfind("\": {").and_then(|j| prev.get(j.saturating_sub(8)..j)).and_then(|h| u32::from_str_radix(h, 16).ok());
        let obj = &part[..part.find("\"story\"").unwrap_or(part.len())];
        let other = obj.find("\"teleport\": \"").and_then(|i| obj.get(i + 13..i + 21)).and_then(|h| u32::from_str_radix(h, 16).ok());
        let flags = obj.find("\"flags\": ").and_then(|i| obj[i + 9..].split(|c: char| !c.is_ascii_digit()).next()).and_then(|v| v.parse().ok()).unwrap_or(0);
        let (Some(pos), Some(to_pos), Some(other)) = (num3(obj, "\"pos\": ["), num3(obj, "\"teleport_to\": ["), other) else { continue };
        out.push(DoorObj { door, other, pos, to_pos, flags });
    }
    out
}

impl Atlas {
    pub fn parse(world_txt: &str) -> Atlas {
        let mut a = Atlas::default();
        let hex = |s: &str| u32::from_str_radix(s, 16).ok();
        let mut achr = std::collections::BTreeSet::new();
        for l in world_txt.lines() {
            if let Some(r) = l.strip_prefix("T ").filter(|r| r.ends_with(" ACHR")) {
                if let Some(f) = hex(&r[..r.len() - 5]) {
                    achr.insert(f);
                }
            } else if let Some(r) = l.strip_prefix("T ").filter(|r| r.ends_with(" IDLM") || r.ends_with(" FURN")) {
                if let Some(f) = hex(&r[..r.len() - 5]) {
                    if r.ends_with(" IDLM") { a.idle_markers.insert(f) } else { a.furniture.insert(f) };
                }
            } else if let Some(r) = l.strip_prefix("PI ") {
                a.add_patrol_idle_line(r);
            } else if l == "PIK 1" {
                a.patrol_idle_known = true;
            } else if let Some(r) = l.strip_prefix("C ") {
                let w: Vec<&str> = r.split(' ').collect();
                if let (Some(c), Some(world)) = (w.first().and_then(|v| hex(v)), w.get(2).and_then(|v| hex(v))) {
                    let g = |i: usize| w.get(i).and_then(|v| v.parse().ok()).unwrap_or(0);
                    a.cells.insert(c, (world, w.get(3) == Some(&"1"), g(4), g(5)));
                }
            } else if let Some(r) = l.strip_prefix("R ") {
                let w: Vec<&str> = r.split(' ').collect();
                if w.len() < 6 {
                    continue;
                }
                if let (Some(f), Some(b), Some(c), Ok(x), Ok(y), Ok(z)) = (hex(w[0]), hex(w[1]), hex(w[2]), w[3].parse(), w[4].parse(), w[5].parse()) {
                    a.refs.insert(f, (c, [x, y, z]));
                    a.actors.insert(f, b); // (kept to the ACHRs below)
                    let links: Vec<(u32, u32)> = w[6..].iter().filter_map(|t| t.split_once(':')).filter_map(|(k, r)| Some((hex(k)?, hex(r)?))).collect();
                    if !links.is_empty() {
                        a.links.insert(f, links);
                    }
                }
            }
        }
        let all = std::mem::take(&mut a.actors); // (every R line's base here)
        a.keep_node_bases(&all);
        a.actors = all.into_iter().filter(|(f, _)| achr.contains(f)).collect();
        a
    }

    /// (r618) Keep the bases of the references a link names (a patrol route's nodes and their starts).
    fn keep_node_bases(&mut self, bases: &BTreeMap<u32, u32>) {
        let linked: Vec<u32> = self.links.iter().flat_map(|(&f, l)| std::iter::once(f).chain(l.iter().map(|x| x.1))).collect();
        for r in linked {
            if let Some(&b) = bases.get(&r) {
                self.node_base.insert(r, b);
            }
        }
    }

    fn add_patrol_idle_line(&mut self, r: &str) {
        let mut w = r.split(' ');
        if let (Some(f), Some(Ok(v))) = (w.next().and_then(|x| u32::from_str_radix(x, 16).ok()), w.next().map(|x| x.parse::<f32>())) {
            self.patrol_idle.insert(f, v);
        }
    }

    /// (r618) The patrol side file (`SK_PATROL_IDLE`, tools/re/patrol_idle_side.sh: `PIK 1`, `PI <ref> <seconds>` and the R lines
    /// with the links a catalogue made before them lacks), as interiors.rs reads it for the regions' Patrol leaf. Returns (idle times,
    /// references whose links were added).
    pub fn add_patrol_idle(&mut self, text: &str) -> (usize, usize) {
        let (mut idle, mut linked) = (0, 0);
        let mut bases = BTreeMap::new();
        for l in text.lines() {
            if l == "PIK 1" {
                self.patrol_idle_known = true;
            } else if let Some(r) = l.strip_prefix("PI ") {
                self.add_patrol_idle_line(r);
                idle += 1;
            } else if let Some(r) = l.strip_prefix("R ") {
                let w: Vec<&str> = r.split(' ').collect();
                let hex = |s: &str| u32::from_str_radix(s, 16).ok();
                let (Some(f), Some(b)) = (w.first().and_then(|v| hex(v)), w.get(1).and_then(|v| hex(v))) else { continue };
                let links: Vec<(u32, u32)> = w.iter().skip(6).filter_map(|t| t.split_once(':')).filter_map(|(k, r)| Some((hex(k)?, hex(r)?))).collect();
                if !links.is_empty() && !self.links.contains_key(&f) {
                    self.links.insert(f, links);
                    linked += 1;
                }
                bases.insert(f, b);
                if let (Some(c), Some(Ok(x)), Some(Ok(y)), Some(Ok(z))) = (w.get(2).and_then(|v| hex(v)), w.get(3).map(|v| v.parse()), w.get(4).map(|v| v.parse()), w.get(5).map(|v| v.parse())) {
                    self.refs.entry(f).or_insert((c, [x, y, z]));
                }
            }
        }
        self.keep_node_bases(&bases);
        (idle, linked)
    }

    /// An interior's doors from its `i-<cell>-doors.json` (the cell bake's: `load`, `teleport` (the other side's door), `teleport_to`, `pos`).
    pub fn add_doors(&mut self, cell: u32, json: &str) {
        let mut out = Vec::new();
        for o in door_objs(json) {
            let Some(to) = self.refs.get(&o.other).and_then(|&(c, _)| self.space_of_cell(c)) else { continue };
            self.door_refs.extend(o.door.into_iter().chain([o.other]));
            out.push(Door { pos: o.pos, to, to_pos: o.to_pos });
        }
        out.sort_by(|a, b| a.pos.partial_cmp(&b.pos).unwrap_or(std::cmp::Ordering::Equal));
        for d in &out {
            self.edges.entry(Space::Interior(cell)).or_default().push((d.pos, d.to, d.to_pos));
            self.edges.entry(d.to).or_default().push((d.to_pos, Space::Interior(cell), d.pos));
        }
        self.doors.insert(cell, out);
    }

    /// Every interior's doors from a catalogue directory (the files there; an interior without one has no door known).
    /// (r603) With SK_CATALOG_EXTRA=1 the catalogue's add-on folder too (crate::catalog_extra: the catalogue's own file wins).
    pub fn add_doors_from(&mut self, dir: &std::path::Path) {
        let files: Vec<_> = crate::catalog_extra::list(dir).into_iter().filter(|(n, _)| n.starts_with("i-") && n.ends_with("-doors.json") && n.len() >= 10).collect();
        for (n, p) in files {
            if let (Ok(c), Ok(t)) = (u32::from_str_radix(&n[2..10], 16), std::fs::read_to_string(&p)) {
                self.add_doors(c, &t);
            }
        }
        // (r621) then the exteriors' (after every interior's, so a door an interior's file gave is not added twice)
        if exterior_doors_on() {
            let files: Vec<_> = crate::catalog_extra::list(dir).into_iter().filter(|(n, _)| n.starts_with("x-") && n.ends_with("-doors.json") && n.len() >= 10).collect();
            for (n, p) in files {
                if let (Ok(w), Ok(t)) = (u32::from_str_radix(&n[2..10], 16), std::fs::read_to_string(&p)) {
                    self.add_exterior_doors(w, &t);
                }
            }
        }
    }

    /// (r621) An exterior's load doors (worldspace `world`) from one of its `x-<world>--<grid>-doors.json` files: each door's way, both
    /// directions, as `add_doors` gives an interior's; a door already in the graph (an interior's file, an overlapping grid file) is
    /// not added again. A door whose reference is initially disabled (record flag 0x800) is skipped, as the engine's door search does
    /// (`FUN_1404911C0`, sk-sim nav/route.rs: Whiterun's east door 6767F). Returns the doors added.
    pub fn add_exterior_doors(&mut self, world: u32, json: &str) -> usize {
        let mut n = 0;
        for o in door_objs(json) {
            if o.flags & sk_sim::nav::infos::INITIALLY_DISABLED != 0 || o.door.is_some_and(|d| self.door_refs.contains(&d)) || self.door_refs.contains(&o.other) {
                continue;
            }
            let Some(to) = self.refs.get(&o.other).and_then(|&(c, _)| self.space_of_cell(c)) else { continue };
            let here = Space::Exterior(world);
            if to == here {
                continue;
            }
            self.door_refs.extend(o.door.into_iter().chain([o.other]));
            self.edges.entry(here).or_default().push((o.pos, to, o.to_pos));
            self.edges.entry(to).or_default().push((o.to_pos, here, o.pos));
            n += 1;
        }
        n
    }

    pub fn space_of_cell(&self, cell: u32) -> Option<Space> {
        let &(w, interior, _, _) = self.cells.get(&cell)?;
        Some(if interior { Space::Interior(cell) } else { Space::Exterior(w) })
    }

    pub fn place_of_ref(&self, r: u32) -> Option<(Space, [f32; 3], u32)> {
        let &(c, p) = self.refs.get(&r)?;
        Some((self.space_of_cell(c)?, p, c))
    }

    /// (round 263) The walk from `from` to `to` through the load doors (at most four; the shortest sum of straight lines, as the story's
    /// `walk_route`): its legs, each (space, start, end) inside one space, a door's teleport crossed whole between them. A point not
    /// known (an interior package's cell with no point) is the door used. Empty: the same space with no point to walk between (in it
    /// either way). None: no way through the known doors.
    pub fn door_legs(&self, from: (Space, Option<[f32; 3]>), to: (Space, Option<[f32; 3]>)) -> Option<Vec<(Space, [f32; 3], [f32; 3])>> {
        if from.0 == to.0 {
            return Some(match (from.1, to.1) {
                (Some(a), Some(b)) => vec![(from.0, a, b)],
                _ => Vec::new(),
            });
        }
        type Legs = Vec<(Space, [f32; 3], [f32; 3])>;
        let mut best: Option<(f32, Legs)> = None;
        let mut frontier: Vec<(Space, Option<[f32; 3]>, f32, Legs)> = vec![(from.0, from.1, 0.0, Vec::new())];
        let mut seen: BTreeMap<Space, f32> = [(from.0, 0.0)].into_iter().collect();
        for _hop in 0..4 {
            let mut next = Vec::new();
            for (sp, at, cost, legs) in &frontier {
                for &(dp, ts, tp) in self.edges.get(sp).into_iter().flatten() {
                    let c = cost + at.map_or(0.0, |a| dist(a, dp));
                    let mut l = legs.clone();
                    l.push((*sp, at.unwrap_or(dp), dp));
                    if ts == to.0 {
                        let total = c + to.1.map_or(0.0, |b| dist(tp, b));
                        if best.as_ref().is_none_or(|b| total < b.0) {
                            l.push((ts, tp, to.1.unwrap_or(tp)));
                            best = Some((total, l));
                        }
                    } else if seen.get(&ts).is_none_or(|&s| c < s) {
                        seen.insert(ts, c);
                        next.push((ts, Some(tp), c, l));
                    }
                }
            }
            frontier = next;
        }
        best.map(|b| b.1)
    }
}

/// Where the schedule has an actor now.
#[derive(Clone, Debug, PartialEq)]
pub struct Spot {
    /// the current package
    pub pkg: u32,
    pub space: Space,
    /// its point (None: in that interior, its point not exported)
    pub pos: Option<[f32; 3]>,
    /// the cell form it is in (its conditions' GetInCell), 0 when not known
    pub cell: u32,
    /// at the package's place (else on the walk there)
    pub arrived: bool,
    /// (round 263) a leg walked as the straight line (no navmesh path), for the log
    pub note: Option<String>,
}

/// (r618) `SK_SCHEDULE_STORY_FACTS` (default on; 0: off): the schedule's conditions read the story's facts (`Data::facts`).
pub fn story_facts_on() -> bool {
    match STORY_FACTS.load(std::sync::atomic::Ordering::Relaxed) {
        1 => false,
        2 => true,
        _ => std::env::var("SK_SCHEDULE_STORY_FACTS").map_or(true, |v| v != "0"),
    }
}
static STORY_FACTS: std::sync::atomic::AtomicU8 = std::sync::atomic::AtomicU8::new(0);
/// (tests) force `story_facts_on` (None: the environment's).
pub fn set_story_facts(v: Option<bool>) {
    STORY_FACTS.store(match v { None => 0, Some(false) => 1, Some(true) => 2 }, std::sync::atomic::Ordering::Relaxed);
}

/// The data a schedule reads.
pub struct Data<'a> {
    pub packages: &'a Packages,
    pub world: &'a WorldData,
    pub atlas: &'a Atlas,
    pub stages: &'a BTreeMap<u32, u16>,
    /// (r618) the story's facts for the conditions (`Schedules::wants_of` answered by the story; None: the schedule knows none, and a
    /// condition that reads one is refused, a named miss)
    pub facts: Option<&'a StoryFacts>,
}

/// The engine's selection at `hour` (simhost `choose_alias`'s rule, the actor's own list).
pub fn select(d: &Data, form: u32, base: u32, cell: u32, hour: f32) -> Result<u32, String> {
    let cells: BTreeMap<u32, u32> = [(form, cell)].into_iter().collect();
    let env = CondWorld { data: d.world, stages: d.stages, hour, day_of_week: crate::simhost::weekday_now(), raining: None, snowing: None, cells: &cells, missing: Default::default(), facts: story_facts_on().then_some(d.facts).flatten() };
    let cal = crate::simhost::calendar_now(hour).0; // (r852)
    let mut rolls = sk_sim::rng::Rolls { seed: 0x5eed_133c6, entity: form, stream: sk_sim::rng::stream::AI, tick: 0, n: 0 };
    let sol = sk_sim::ai::conditions::Solution { subject: form, ..Default::default() };
    let r = d.packages.select_engine_alias(base, &[], &cal, true, &env, &sol, &mut rolls)?;
    let missing = env.missing();
    if !missing.is_empty() {
        return Err(format!("the conditions read what the server doesn't know: {}", missing.join(", ")));
    }
    r.ok_or_else(|| "no package fits".to_string())
}

/// A package's location (PLDT type, value, radius): the Place to Travel, else input 00 (the Sandbox family's), else its first Location.
pub fn location_of(pk: &Packages, atlas: &Atlas, pkg: u32) -> Option<(i32, u32, u32)> {
    if let Some((l, _, _)) = pk.travel_inputs(pkg) {
        return Some(l);
    }
    if let Some(l) = pk.location_input(pkg, 0) {
        return Some(l);
    }
    let p = pk.by_form.get(&pkg)?;
    if let Some((_, _, v)) = p.inputs.iter().filter(|(_, ty, _)| ty == "Location").min_by_key(|(i, _, _)| *i) {
        return parse_loc(v);
    }
    atlas.pkg_loc.get(&pkg).copied()
}

fn parse_loc(v: &str) -> Option<(i32, u32, u32)> {
    let v: Vec<&str> = v.trim_start_matches("loc=").split(',').collect();
    Some((v.first()?.parse().ok()?, u32::from_str_radix(v.get(1)?, 16).ok()?, v.get(2)?.parse().ok()?))
}

/// (round 263) A package's target (PTDA type, value): its first SingleRef input (`tgt=`), else the P line's `target=`.
pub fn target_of(pk: &Packages, atlas: &Atlas, pkg: u32) -> Option<(i32, u32)> {
    let p = pk.by_form.get(&pkg)?;
    let from_input = p.inputs.iter().filter(|(_, ty, _)| ty == "SingleRef").min_by_key(|(i, _, _)| *i).and_then(|(_, _, v)| {
        let v: Vec<&str> = v.trim_start_matches("tgt=").split(',').collect();
        Some((v.first()?.parse().ok()?, u32::from_str_radix(v.get(1)?, 16).ok()?))
    });
    from_input.or_else(|| atlas.pkg_target.get(&pkg).copied())
}

/// (round 263) The reference a target names for this actor: 0 a specific reference; 3 the actor's linked reference (by keyword, 0 none).
/// 1 an object id and 2 an object type are the engine's nearest search (`+0x444A80`'s 5000 units, `FUN_14017B630`, not followed) and 4 a
/// reference alias is the quest's fill: OPEN here, said not guessed.
fn target_ref(atlas: &Atlas, form: u32, (kind, value): (i32, u32)) -> Result<u32, String> {
    match kind {
        0 if value != 0 => Ok(value),
        3 => atlas.links.get(&form).and_then(|l| l.iter().find(|(k, _)| *k == value).map(|x| x.1)).ok_or_else(|| format!("{form:08X} has no linked reference (keyword {value:08X}) in world.txt")),
        1 | 2 => Err(format!("a target by object {} {value:08X}: the engine's nearest search is not decompiled (OPEN)", if kind == 1 { "id" } else { "type" })),
        4 => Err(format!("a target by reference alias {value}: the quest's fill (OPEN here)")),
        k => Err(format!("target type {k} is not resolved by the schedule (OPEN)")),
    }
}

/// (r854) `SK_SCHEDULE_PATROL_LEAF` (default on; 0: off, such a package has no place and its actor is nowhere): the place of a package whose
/// Location is near a linked reference the actor does not have, by its tree's Patrol. The towns' wall and keep guards run
/// CWPatrolAndGuardWhileHoldContested 000587E1: its Guards' Locations go by the links 000587DD.. (the siege's posts), its Patrol by the
/// actor's plain link (input 0C), and the 19 of Whiterun have the plain link only. The package is valid without the link (AI.md 4.2: the test
/// is for the old types 6, 12 and 13), and the engine has each at his Patrol's route: a save at MQ105 (out/reports/r854/saves-05b.txt) has
/// all 10 enabled ones of that class there, seven at the marker itself, in Tamriel, Dragonsreach 000165A3 and 00080C6A, though placed in
/// the city. Which of the engine's paths walked them there is not decompiled; the place is the saves'.
pub fn patrol_leaf_place_on() -> bool {
    std::env::var("SK_SCHEDULE_PATROL_LEAF").map_or(true, |v| v != "0")
}

/// (r854) The Patrol leaf a package goes by (`patrol_leaf_place_on`): (start, radius, repeatable, start at nearest). None: its Location
/// resolves (or is no linked one), or no leaf's start is the actor's.
fn patrol_leaf_for(d: &Data, form: u32, pkg: u32) -> Option<(u32, f32, bool, bool)> {
    let (kind, value, _) = location_of(d.packages, d.atlas, pkg)?;
    if kind != 6 || !patrol_leaf_place_on() || target_ref(d.atlas, form, (3, value)).is_ok() {
        return None;
    }
    d.packages.patrol_leaves(pkg).into_iter().find_map(|l| Some((target_ref(d.atlas, form, l.start).ok()?, l.radius, l.repeat, l.nearest)))
}

/// A package's place for this actor (`LocationPoint`, docs/re/AI.md 22.1): (space, point, cell).
/// PLDT 0 the reference; 1 the cell (an interior: in it, no point; an exterior: its grid origin, z 0); 2 / 3 the editor location; 4 / 5 the
/// package's target (else the actor where he is: no definite place, an error); 6 the linked reference (keyword = the value). No location
/// (a Sit, Sleep, Use Idle Marker, Find or Patrol with only a target): the target's place (the type-18 visitor: Sleep and Sit at their
/// furniture target, Find at its target, Patrol hands its start). 8 / 9 (an alias) and the rest: OPEN.
pub fn place_of(d: &Data, form: u32, pkg: u32) -> Result<(Space, Option<[f32; 3]>, u32), String> {
    // (r849) where he is: the data's place for him (the schedule keeps no other)
    let here = || d.atlas.place_of_ref(form).map(|(s, p, c)| (s, Some(p), c)).ok_or_else(|| format!("{form:08X} is not placed"));
    // (r849) near the player (MQ201's and MQ204's followers, 00100809, 000BBEAF): the census asks only about actors near the party,
    // so where he is stands for it; the schedule keeps no player's place
    let at_ref = |r: u32| if r == 0x14 { here() } else { d.atlas.place_of_ref(r).map(|(s, p, c)| (s, Some(p), c)).ok_or_else(|| format!("package {pkg:08X}'s reference {r:08X} is not placed in world.txt")) };
    let by_target = || -> Result<(Space, Option<[f32; 3]>, u32), String> {
        let t = target_of(d.packages, d.atlas, pkg).ok_or_else(|| format!("package {pkg:08X} has no Location and no target in the export"))?;
        at_ref(target_ref(d.atlas, form, t).map_err(|e| format!("package {pkg:08X}: {e}"))?)
    };
    let no_link = |kw: u32| d.atlas.links.get(&form).is_none_or(|l| l.iter().all(|(k, _)| *k != kw));
    let Some((kind, value, _)) = location_of(d.packages, d.atlas, pkg) else {
        // (r849) neither a Location nor a target (MQ101StayInCart 000654E3: one Wait): nothing in it takes him anywhere
        if target_of(d.packages, d.atlas, pkg).is_none() && d.packages.by_form.contains_key(&pkg) {
            return here();
        }
        // (r849) a target by a link he does not have (Patrol 001000F0 for 001000F2): as the linked Location below
        if matches!(target_of(d.packages, d.atlas, pkg), Some((3, k)) if no_link(k)) {
            return here();
        }
        return by_target();
    };
    // (r854) a guard with no post of his own (no linked reference by the Location's keyword) goes by his tree's Patrol: to its start
    if let Some(l) = patrol_leaf_for(d, form, pkg) {
        return at_ref(l.0);
    }
    match kind {
        0 => at_ref(value),
        1 => match d.atlas.cells.get(&value) {
            Some(&(_, true, _, _)) => Ok((Space::Interior(value), None, value)),
            Some(&(w, false, gx, gy)) => Ok((Space::Exterior(w), Some([gx as f32 * 4096.0, gy as f32 * 4096.0, 0.0]), value)),
            None => Err(format!("package {pkg:08X}'s cell {value:08X} is not in world.txt")),
        },
        // (r849) 12: his current location (DefaultStayAtCurrentLocation 0004D364, DefaultSandboxCurrentLocation256 000956B8)
        2 | 3 | 12 => here(),
        4 | 5 => by_target().map_err(|e| format!("{e} (PLDT {kind}: else the actor where he is, no definite place)")),
        // (r849) he has no such link: the procedures that need it do not apply (simhost `procedure_applies`), and he stays where he is
        6 if no_link(value) => here(),
        6 => at_ref(target_ref(d.atlas, form, (3, value)).map_err(|e| format!("package {pkg:08X}'s PLDT 6: {e}"))?),
        8 | 9 => Err(format!("package {pkg:08X}'s Location is an alias (PLDT {kind}): the quest's fill (OPEN here)")),
        k => Err(format!("package {pkg:08X}'s Location type {k} is not resolved by the schedule (OPEN)")),
    }
}

/// The hours (0..24) at which the selection may change: each scheduled package's start and end. The start is the engine's
/// (`Schedule::start_hour`, 0x140452D20): hour + minute / 60 with the minute signed, so an unset minute (-1) starts a minute early.
fn boundaries(pk: &Packages, base: u32) -> Vec<f32> {
    let mut v = Vec::new();
    for p in pk.selectable(base).filter_map(|f| pk.by_form.get(&f)) {
        if p.hour < 0 {
            continue;
        }
        let h0 = p.hour as f32 + p.minute as f32 * 0.016_666_668;
        v.push(h0.rem_euclid(24.0));
        if p.duration > 0 {
            v.push((h0 + p.duration as f32 * 0.016_666_668).rem_euclid(24.0));
        }
    }
    v.sort_by(|a, b| a.partial_cmp(b).unwrap());
    v.dedup();
    v
}

fn dist(a: [f32; 3], b: [f32; 3]) -> f32 {
    ((a[0] - b[0]).powi(2) + (a[1] - b[1]).powi(2) + (a[2] - b[2]).powi(2)).sqrt()
}

fn lerp(a: [f32; 3], b: [f32; 3], t: f32) -> [f32; 3] {
    [a[0] + (b[0] - a[0]) * t, a[1] + (b[1] - a[1]) * t, a[2] + (b[2] - a[2]) * t]
}

/// Where the schedule has the actor `form` (base `base`, placed in `cell`) at game `hour`. `nav`: the navmesh path service (round 250's,
/// `Navmeshes::route` at step 64, 4000 nodes); None or no path for a leg: that leg is the straight line (said in `Spot::note`).
pub fn spot(d: &Data, nav: Option<&Navmeshes>, form: u32, base: u32, cell: u32, hour: f32) -> Result<Spot, String> {
    let hour = hour.rem_euclid(24.0);
    let cur = select(d, form, base, cell, hour)?;
    let (space, pos, at_cell) = place_of(d, form, cur)?;
    let leaf = patrol_leaf_for(d, form, cur).is_some();
    let patrol = leaf || d.packages.by_form.get(&cur).is_some_and(|p| sk_sim::packages::PATROL_TEMPLATES.contains(&p.template));
    // `left`: the walk's distance left on arrival at the package's place (a Patrol walks its route with it, `patrol_spot`)
    let arrived = |left: f32| -> Result<Spot, String> {
        if patrol {
            if !patrol_walk_on() {
                return Err(format!("package {cur:08X} is a Patrol: where on its route he is at this hour is OPEN (SK_SCHEDULE_PATROL=0)"));
            }
            return patrol_spot(d, nav, form, cur, left);
        }
        Ok(Spot { pkg: cur, space, pos, cell: at_cell, arrived: true, note: None })
    };
    // the boundary where this package became current: the latest one before now at which the selection just before it differs
    let bs = boundaries(d.packages, base);
    let mut by_age: Vec<(f32, f32)> = bs.iter().map(|&b| ((hour - b).rem_euclid(24.0), b)).collect();
    by_age.sort_by(|a, b| a.partial_cmp(b).unwrap());
    let mut from = None;
    for (age, b) in by_age {
        let prev = select(d, form, base, cell, (b - 1.0 / 120.0).rem_euclid(24.0))?;
        if prev != cur {
            from = Some((age, prev));
            break;
        }
    }
    let Some((age, prev)) = from else {
        // the same package all day: there. (r618) A Patrol all day: the engine's long catch-up (docs/re/AI.md 22.1, the type-18 visitor)
        // reads only a procedure's location and target, not the reference Patrol hands, so it leaves the actor where he is: the
        // server's record of him (his placed reference here)
        // (r854: but one who goes by his tree's Patrol has been on his route since before the session: the saves, `patrol_leaf_place_on`)
        if patrol && !leaf && patrol_walk_on() {
            let (s, p, c) = d.atlas.place_of_ref(form).ok_or_else(|| format!("{form:08X} is not placed"))?;
            return Ok(Spot { pkg: cur, space: s, pos: Some(p), cell: c, arrived: true, note: Some(format!("a Patrol {cur:08X} all day: where he is (AI.md 22.1)")) });
        }
        return arrived(0.0);
    };
    let (s0, p0, c0) = place_of(d, form, prev).map_err(|e| format!("the walk's start: {e}"))?;
    let walked = age * 3600.0 / TIMESCALE * WALK_SPEED;
    match walk(d.atlas, nav, (s0, p0, c0), (space, pos, at_cell), walked)? {
        Ok(mut sp) => {
            sp.pkg = cur;
            Ok(sp)
        }
        Err(left) => arrived(left),
    }
}

/// (r854: `spot`'s walk, also for an actor who went through a load door with no player near: streamnpcs `tick_away`) `walked` units from
/// `from` toward `to` (space, point, cell), through the load doors (a teleport crossed whole), each leg on the navmesh where it has a
/// path. Ok(Ok(spot on the way)) (its `pkg` 0), Ok(Err(the walk left)) when he arrived.
pub fn walk(atlas: &Atlas, nav: Option<&Navmeshes>, (s0, p0, c0): (Space, Option<[f32; 3]>, u32), (space, pos, at_cell): (Space, Option<[f32; 3]>, u32), walked: f32) -> Result<Result<Spot, f32>, String> {
    let Some(legs) = atlas.door_legs((s0, p0), (space, pos)) else {
        return Err(format!("no load door known from {} to {} (within four doors)", s0.name(), space.name()));
    };
    let mut left = walked;
    let mut note = None;
    let n = legs.len();
    for (i, &(s, a, b)) in legs.iter().enumerate() {
        let pts = match nav.and_then(|nm| {
            let (w, c) = match s {
                Space::Interior(c) => (0, c),
                Space::Exterior(w) => (w, 0),
            };
            nm.route(w, c, a, b, 64.0, 4000)
        }) {
            Some(mut p) => {
                if p.first().is_none_or(|&q| dist(q, a) > 1.0) {
                    p.insert(0, a);
                }
                if p.last().is_none_or(|&q| dist(q, b) > 1.0) {
                    p.push(b);
                }
                p
            }
            None => {
                if dist(a, b) > 1.0 && note.is_none() {
                    note = Some(format!("no navmesh path in {} from {a:.0?} to {b:.0?}: the straight line", s.name()));
                }
                vec![a, b]
            }
        };
        for seg in pts.windows(2) {
            let l = dist(seg[0], seg[1]);
            if left < l {
                let p = lerp(seg[0], seg[1], if l > 0.0 { left / l } else { 1.0 });
                let c = if i + 1 == n { at_cell } else if s == s0 { c0 } else { 0 };
                return Ok(Ok(Spot { pkg: 0, space: s, pos: Some(p), cell: c, arrived: false, note }));
            }
            left -= l;
        }
    }
    Ok(Err(left))
}

/// (r618) `SK_SCHEDULE_PATROL` (default on; 0: off, a Patrol's place past its start refused as before): `patrol_spot`.
pub fn patrol_walk_on() -> bool {
    match PATROL_WALK.load(std::sync::atomic::Ordering::Relaxed) {
        1 => false,
        2 => true,
        _ => std::env::var("SK_SCHEDULE_PATROL").map_or(true, |v| v != "0"),
    }
}
static PATROL_WALK: std::sync::atomic::AtomicU8 = std::sync::atomic::AtomicU8::new(0);
/// (tests) force `patrol_walk_on` (None: the environment's).
pub fn set_patrol_walk(v: Option<bool>) {
    PATROL_WALK.store(match v { None => 0, Some(false) => 1, Some(true) => 2 }, std::sync::atomic::Ordering::Relaxed);
}

/// A leg's points from `a` to `b` in `space`: the navmesh path (step 64, 4000 nodes, as the walks'), else the straight line.
fn leg_points(nav: Option<&Navmeshes>, space: Space, a: [f32; 3], b: [f32; 3]) -> Vec<[f32; 3]> {
    let (w, c) = match space {
        Space::Interior(c) => (0, c),
        Space::Exterior(w) => (w, 0),
    };
    let mut p = nav.and_then(|nm| nm.route(w, c, a, b, 64.0, 4000)).unwrap_or_default();
    if p.first().is_none_or(|&q| dist(q, a) > 1.0) {
        p.insert(0, a);
    }
    if p.last().is_none_or(|&q| dist(q, b) > 1.0) {
        p.push(b);
    }
    p
}

/// The point `l` along `pts` (its end past it).
fn along(pts: &[[f32; 3]], l: f32) -> [f32; 3] {
    let mut left = l;
    for seg in pts.windows(2) {
        let n = dist(seg[0], seg[1]);
        if left <= n {
            return lerp(seg[0], seg[1], if n > 0.0 { left / n } else { 1.0 });
        }
        left -= n;
    }
    *pts.last().unwrap_or(&[0.0; 3])
}

/// (r618) Where a patrolling actor is on his route, `budget` walk units (WALK_SPEED x real seconds) after he reached its start. The
/// engine's rules where docs/re has them (AI.md 17.4, sk-sim `ai::patrol`, the same the regions' Patrol leaf runs): the route from
/// "Patrol Start" along the default-keyword links (SE 41530, `build`), the next node (SE 41523, `advance`: loop, ping-pong, end), a
/// node's arrival radius (SE 28200, `node_radius`), a marker passed rather than stopped at (+0x50, `passes_through`; the next taken
/// within radius + fAIPatrolHysteresisWidth). The walk is the low-process follower's (AI.md 22.1: `speed x elapsed` along the path,
/// stopping the arrival radius short), at the schedule's WALK_SPEED. NOT decompiled (17.4a OPEN): how long he stays at a node he
/// stops at; as the regions' leaf (`ai::patrol::at_stop`): the node's XPRD time where the data has it (world.txt `PI` lines or the
/// `SK_PATROL_IDLE` side file), no wait where it has none. Refused: "Start At Nearest?" (the walk would go to the nearest node, not
/// the start `place_of` hands), a route across spaces, a node not placed.
fn patrol_spot(d: &Data, nav: Option<&Navmeshes>, form: u32, pkg: u32, mut budget: f32) -> Result<Spot, String> {
    use sk_sim::ai::patrol::{self, NodeKind, StopStep, PATROL_HYSTERESIS};
    let p = d.packages.by_form.get(&pkg).ok_or_else(|| format!("package {pkg:08X} is not in the export"))?;
    let (start, radius, repeatable) = match (patrol_leaf_for(d, form, pkg), d.packages.patrol_inputs(pkg)) {
        (Some((s, r, rep, _)), _) => (s, r, rep),
        (None, Some(x)) => x,
        (None, None) => {
            let (kw, r, rep) = d.packages.patrol_linked_inputs(pkg).ok_or_else(|| format!("Patrol {pkg:08X}: its start is neither a reference nor the actor's linked reference"))?;
            let s = d.atlas.links.get(&form).and_then(|l| l.iter().find(|x| x.0 == kw)).map(|x| x.1).ok_or_else(|| format!("Patrol {pkg:08X}: {form:08X} has no linked reference (keyword {kw:08X})"))?;
            (s, r, rep)
        }
    };
    if p.inputs.iter().any(|(i, t, v)| *i == 3 && t == "Bool" && v == "b1") {
        return Err(format!("Patrol {pkg:08X} starts at the nearest node: the walk there is not the schedule's (OPEN)"));
    }
    let link = |r: u32| d.atlas.links.get(&r).and_then(|l| l.iter().find(|x| x.0 == 0)).map(|x| x.1);
    let mut route = patrol::build(start, &link, repeatable);
    let mut nodes = Vec::with_capacity(route.nodes.len());
    for &n in &route.nodes {
        let (s, pos, c) = d.atlas.place_of_ref(n).ok_or_else(|| format!("Patrol {pkg:08X}: node {n:08X} is not placed in world.txt"))?;
        let kind = match d.atlas.node_base.get(&n).copied().unwrap_or(0) {
            0x3B => NodeKind::XMarker,
            0x34 => NodeKind::XMarkerHeading,
            b if d.atlas.idle_markers.contains(&b) => NodeKind::IdleMarker,
            b if d.atlas.furniture.contains(&b) => NodeKind::Furniture,
            _ => NodeKind::Other,
        };
        let idle = d.atlas.patrol_idle.get(&n).copied().or(d.atlas.patrol_idle_known.then_some(0.0));
        nodes.push((s, pos, c, kind, idle));
    }
    let space = nodes[0].0;
    if nodes.iter().any(|x| x.0 != space) {
        return Err(format!("Patrol {pkg:08X}'s route crosses spaces (OPEN)"));
    }
    let ids = route.nodes.clone();
    let note = |n: usize, what: &str| Some(format!("Patrol {pkg:08X}: {what} node {:08X} ({} of {})", ids[n], n + 1, ids.len()));
    // the walk to the start arrived at it
    let mut pos = nodes[0].1;
    let mut quiet = 0usize;
    for _ in 0..100_000 {
        let i = route.at;
        let (_, np, nc, kind, idle) = nodes[i];
        let r = patrol::node_radius(radius, kind);
        let near = dist(pos, np) <= 2.0 * (r + PATROL_HYSTERESIS);
        let passing = patrol::passes_through(kind, idle.unwrap_or(0.0), false, nodes.len(), near);
        let short = if passing { r + PATROL_HYSTERESIS } else { r };
        let pts = leg_points(nav, space, pos, np);
        let len: f32 = pts.windows(2).map(|s| dist(s[0], s[1])).sum();
        let need = (len - short).max(0.0);
        if budget < need {
            return Ok(Spot { pkg, space, pos: Some(along(&pts, budget)), cell: nc, arrived: true, note: note(i, "walking to") });
        }
        budget -= need;
        pos = along(&pts, need);
        let stay = if passing { 0.0 } else { idle.unwrap_or(0.0) * WALK_SPEED };
        if passing {
            if !patrol::advance(&mut route, repeatable) {
                return Ok(Spot { pkg, space, pos: Some(pos), cell: nc, arrived: true, note: note(i, "the route ended at") });
            }
        } else {
            if budget < stay {
                return Ok(Spot { pkg, space, pos: Some(pos), cell: nc, arrived: true, note: note(i, "stopped at") });
            }
            budget -= stay;
            if patrol::at_stop(&mut route, repeatable, idle, idle.unwrap_or(0.0), &|_| false) == StopStep::Done {
                return Ok(Spot { pkg, space, pos: Some(pos), cell: nc, arrived: true, note: note(i, "the route ended at") });
            }
        }
        // a route that spends nothing going round (every node within reach, no stay): he stays where he is
        quiet = if need + stay > 0.0 { 0 } else { quiet + 1 };
        if quiet > 2 * nodes.len() {
            return Ok(Spot { pkg, space, pos: Some(pos), cell: nc, arrived: true, note: note(i, "at") });
        }
    }
    Err(format!("Patrol {pkg:08X}: the walk did not settle in 100000 steps"))
}

/// The schedule's data for a whole world (built once, on a thread: the server's exterior regions read it).
pub struct Schedules {
    pub packages: Packages,
    pub world: WorldData,
    pub atlas: Atlas,
    /// exterior cell -> the placed actors (of any space) one of whose packages has its place there: the candidates a loading cell asks
    pub by_cell: BTreeMap<CellKey, Vec<u32>>,
    /// (r854) interior -> the actors placed in an exterior one of whose packages has its place there (the keep's guards)
    pub by_interior: BTreeMap<u32, Vec<u32>>,
    /// (r854) the actors one of whose packages is placed by its tree's Patrol (`patrol_leaf_for`): the schedule decides them in their own
    /// worldspace too (001000F7's route is in Whiterun's own, far outside the walls)
    pub leaf_placed: std::collections::BTreeSet<u32>,
    /// (round 263) the navmeshes the walks path on (the catalogue's navmesh.bin; None: straight lines)
    pub nav: Option<Navmeshes>,
}

impl Schedules {
    pub fn build(world_txt: &str, packages_txt: &str, doors_dir: Option<&std::path::Path>) -> Schedules {
        let mut atlas = Atlas::parse(world_txt);
        for l in packages_txt.lines().filter(|l| l.starts_with("P ")) {
            let (Some(f), Some(loc)) = (l.get(2..10).and_then(|h| u32::from_str_radix(h, 16).ok()), l.split(' ').find(|w| w.starts_with("loc="))) else { continue };
            if let Some(x) = parse_loc(loc) {
                atlas.pkg_loc.insert(f, x);
            }
            if let Some(t) = l.split(' ').find_map(|w| w.strip_prefix("target=")) {
                let v: Vec<&str> = t.split(',').collect();
                if let (Some(k), Some(x)) = (v.first().and_then(|k| k.parse().ok()), v.get(1).and_then(|x| u32::from_str_radix(x, 16).ok())) {
                    atlas.pkg_target.insert(f, (k, x));
                }
            }
        }
        if let Some(d) = doors_dir {
            atlas.add_doors_from(d);
        }
        // (r618) the patrol side file the regions' Patrol leaf reads (interiors.rs `SK_PATROL_IDLE`): the same idle times for `patrol_spot`
        if let Some(text) = std::env::var("SK_PATROL_IDLE").ok().filter(|p| !p.is_empty()).and_then(|p| std::fs::read_to_string(p).ok()) {
            atlas.add_patrol_idle(&text);
        }
        let bases: Vec<u32> = {
            let mut v: Vec<u32> = atlas.actors.values().copied().collect();
            v.sort_unstable();
            v.dedup();
            v
        };
        let packages = Packages::parse(packages_txt, &bases);
        // (r851) with the forms the packages' conditions name (their record types: a global, a faction, a cell, a list)
        // (r849) and the actors' linked references: a condition run on the linked reference (GetIsID's base object, its type) reads them
        let links = atlas.links.values().flat_map(|l| l.iter().map(|&(_, r)| r));
        let forms: std::collections::BTreeSet<u32> = atlas.actors.keys().copied().chain(packages.condition_forms()).chain(links).collect();
        let world = WorldData::parse_with(world_txt, &forms, &Default::default());
        let mut by_cell: BTreeMap<CellKey, Vec<u32>> = BTreeMap::new();
        let mut by_interior: BTreeMap<u32, std::collections::BTreeSet<u32>> = BTreeMap::new();
        let mut leaf_placed = std::collections::BTreeSet::new();
        let none = BTreeMap::new();
        let d = Data { packages: &packages, world: &world, atlas: &atlas, stages: &none, facts: None };
        for (&form, &base) in &atlas.actors {
            for pkg in packages.selectable(base) {
                // (round 263) every package's place the schedule resolves (round 261: PLDT 0 references only)
                if patrol_leaf_for(&d, form, pkg).is_some() {
                    leaf_placed.insert(form);
                }
                let (w, p) = match place_of(&d, form, pkg) {
                    Ok((Space::Exterior(w), Some(p), _)) => (w, p),
                    Ok((Space::Interior(c), Some(_), _)) if matches!(atlas.place_of_ref(form), Some((Space::Exterior(_), _, _))) => {
                        by_interior.entry(c).or_insert_with(std::collections::BTreeSet::new).insert(form);
                        continue;
                    }
                    _ => continue,
                };
                let v = by_cell.entry(CellKey::at(w, p)).or_default();
                if v.last() != Some(&form) {
                    v.push(form);
                }
            }
        }
        for v in by_cell.values_mut() {
            v.sort_unstable();
            v.dedup();
        }
        let by_interior = by_interior.into_iter().map(|(c, v)| (c, v.into_iter().collect())).collect();
        Schedules { packages, world, atlas, by_cell, by_interior, leaf_placed, nav: None }
    }

    /// The installed catalogue's (world.txt, packages.txt, the interiors' doors), when this machine has it.
    pub fn installed() -> Option<Schedules> {
        let w = crate::simhost::find_catalog("world.txt")?;
        let p = crate::simhost::find_catalog("packages.txt")?;
        let (wt, pt) = (std::fs::read_to_string(&w).ok()?, std::fs::read_to_string(&p).ok()?);
        let mut s = Self::build(&wt, &pt, w.parent());
        s.nav = w.parent().and_then(|d| std::fs::read(d.join("navmesh.bin")).ok()).and_then(|b| Navmeshes::read(&b).ok());
        Some(s)
    }

    /// (round 263) A schedule built once per test process for these texts (the replays' census: building it is ~4 s), handed to `f`.
    /// `key` names the texts (`key_of`); `build` makes it on the first ask.
    pub fn with_cached<R>(key: u64, build: impl FnOnce() -> Schedules, f: impl FnOnce(&Schedules) -> R) -> R {
        static CACHE: std::sync::Mutex<Vec<(u64, Schedules)>> = std::sync::Mutex::new(Vec::new());
        let mut c = CACHE.lock().unwrap_or_else(|e| e.into_inner());
        if !c.iter().any(|x| x.0 == key) {
            c.push((key, build()));
        }
        f(&c.iter().find(|x| x.0 == key).unwrap().1)
    }

    /// (round 263) The cache key of (world.txt, packages.txt, the doors' directory).
    pub fn key_of(world_txt: &str, packages_txt: &str, dir: Option<&std::path::Path>) -> u64 {
        use std::hash::{Hash, Hasher};
        let mut h = std::collections::hash_map::DefaultHasher::new();
        (world_txt.len(), world_txt.get(..4096), world_txt.get(world_txt.len().saturating_sub(4096)..), packages_txt, dir).hash(&mut h);
        h.finish()
    }

    /// Where the schedule has `form` at `hour` with these stages.
    pub fn spot(&self, form: u32, stages: &BTreeMap<u32, u16>, hour: f32) -> Result<Spot, String> {
        self.spot_with(form, stages, None, hour)
    }

    /// (r854) `form` on package `pkg` from `from`, `walked` units on toward the package's place (`walk`): (space, place, arrived).
    pub fn walk_on(&self, form: u32, pkg: u32, stages: &BTreeMap<u32, u16>, from: (Space, [f32; 3]), walked: f32) -> Result<(Space, [f32; 3], bool), String> {
        let d = Data { packages: &self.packages, world: &self.world, atlas: &self.atlas, stages, facts: None };
        let (space, pos, cell) = place_of(&d, form, pkg)?;
        match walk(&self.atlas, self.nav.as_ref(), (from.0, Some(from.1), 0), (space, pos, cell), walked)? {
            Ok(sp) => Ok((sp.space, sp.pos.unwrap_or(from.1), false)),
            Err(_) => {
                let end = pos.or_else(|| self.atlas.door_legs((from.0, Some(from.1)), (space, None))?.last().map(|l| l.2)).unwrap_or(from.1);
                Ok((space, end, true))
            }
        }
    }

    /// (r1099) The space of package `pkg`'s place for `form` (`place_of`); None: it has none here.
    pub fn space_of(&self, form: u32, pkg: u32) -> Option<Space> {
        let stages = BTreeMap::new();
        place_of(&Data { packages: &self.packages, world: &self.world, atlas: &self.atlas, stages: &stages, facts: None }, form, pkg).ok().map(|p| p.0)
    }

    /// (r1099, doorway.rs SK_DOOR_GOAL) `walk_on` toward a place given: (space, place, arrived).
    pub fn walk_toward(&self, to: (Space, [f32; 3]), from: (Space, [f32; 3]), walked: f32) -> Result<(Space, [f32; 3], bool), String> {
        Ok(match walk(&self.atlas, self.nav.as_ref(), (from.0, Some(from.1), 0), (to.0, Some(to.1), 0), walked)? {
            Ok(sp) => (sp.space, sp.pos.unwrap_or(from.1), false),
            Err(_) => (to.0, to.1, true),
        })
    }

    /// (r618) The story facts the conditions of `form`'s packages read (simhost `cond_wants`, the actor the subject), for the story to
    /// answer (`Story::vm_vars`) into the `StoryFacts` of `spot_with`. Empty: none of its packages reads one.
    pub fn wants_of(&self, form: u32) -> Vec<(u32, String)> {
        let Some(base) = self.atlas.actors.get(&form) else { return Vec::new() };
        let mut v: Vec<(u32, String)> = self.packages.selectable(*base).filter_map(|p| self.packages.by_form.get(&p)).flat_map(|p| p.conds.iter()).flat_map(|c| crate::simhost::cond_wants(c, &[form])).collect();
        // (r851) and the condition functions the story answers
        let items: Vec<_> = self.packages.selectable(*base).flat_map(|p| crate::simhost::package_items(&self.packages, p)).collect();
        v.extend(crate::simhost::fn_wants(&items, &[form], &self.world));
        v.sort();
        v.dedup();
        v
    }

    /// (r618) `spot` with the story's facts for its conditions (`facts`: the story's answers for `wants_of(form)` and its done stages;
    /// `SK_SCHEDULE_STORY_FACTS=0`: not read, as before).
    pub fn spot_with(&self, form: u32, stages: &BTreeMap<u32, u16>, facts: Option<&StoryFacts>, hour: f32) -> Result<Spot, String> {
        let base = *self.atlas.actors.get(&form).ok_or("not a placed actor")?;
        let cell = self.atlas.refs.get(&form).map_or(0, |r| r.0);
        if !self.packages.has_lists(base) {
            return Err(format!("base {base:08X} has no package list in the export"));
        }
        spot(&Data { packages: &self.packages, world: &self.world, atlas: &self.atlas, stages, facts }, self.nav.as_ref(), form, base, cell, hour)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// (round 319) `--schedule` on and off: the flag wins over `SK_SCHEDULE`; without it the environment decides, default off.
    #[test]
    fn the_flag_turns_the_schedule_on_and_off_over_the_environment() {
        assert!(!on_with(0, None) && !on_with(0, Some("0")) && on_with(0, Some("1")), "no flag: SK_SCHEDULE=1 only (round 263's default off)");
        assert!(on_with(force_of(Some("1")), None) && on_with(force_of(None), Some("0")), "--schedule 1 (or bare): on whatever the environment");
        assert!(!on_with(force_of(Some("0")), Some("1")), "--schedule 0: off over SK_SCHEDULE=1");
    }

    // A townsman (A1, base B0) placed in his house (interior C001); the house's load door E1 (inside, 400,0) to E2 (outside, 500,500) in
    // worldspace AAAA; his market stall D1 (3000,0) and a festival spot D2 (6000,0) outside. Packages: a festival while quest 00000123 is at
    // stage 20 or more (no schedule), the market 9:00 x 4 h, sleep 0:00 x 6 h (his editor location), home (in the house, no schedule).
    const WORLD: &str = "T 000000A1 ACHR\n\
C 0000C001 00000000 00000000 1 0 0 0\n\
C 0000C002 00000000 0000AAAA 0 0 0 0\n\
R 000000A1 000000B0 0000C001 100.0 0.0 0.0 0 0 0\n\
R 000000D1 0000003B 0000C002 3000.0 0.0 0.0 0 0 0\n\
R 000000D2 0000003B 0000C002 6000.0 0.0 0.0 0 0 0\n\
R 000000E1 0000001F 0000C001 400.0 0.0 0.0 0 0 0\n\
R 000000E2 0000001F 0000C002 500.0 500.0 0.0 0 0 0\n";
    const DOORS: &str = r#"{"doors": {"000000E1": {"locked": false, "lock": null, "load": true, "teleport": "000000E2", "teleport_to": [500.0, 500.0, 0.0, 0.0, -0.0, 0.0], "auto": false, "obnd": [0, 0, 0, 1, 1, 1], "pos": [400.0, 0.0, 0.0], "rot": [0.0, 0.0, 0.0], "scale": 1.0, "flags": 0, "story": []}}}"#;
    const PACKAGES: &str = "N 000000B0 0000F004 0000F001 0000F002 0000F003\n\
P 0000F004 TownFestival type=18 flags=0 template=0001C254 sched=-1,-1,0,-1,-1,0 loc=0,D2,256 target=-\n\
C 0000F004 600000000000a0413a00000023010000000000000000000000000000ffffffff\n\
I 0000F004 00 Location loc=0,D2,256\n\
P 0000F001 TownMarket9x4 type=18 flags=0 template=0001C254 sched=-1,-1,0,9,-1,240 loc=0,D1,256 target=-\n\
I 0000F001 00 Location loc=0,D1,256\n\
P 0000F002 TownSleep0x6 type=18 flags=0 template=00019717 sched=-1,-1,0,0,-1,360 loc=3,0,500 target=-\n\
I 0000F002 00 Location loc=3,0,500\n\
P 0000F003 TownHome type=18 flags=0 template=0001C254 sched=-1,-1,0,-1,-1,0 loc=1,C001,0 target=-\n\
I 0000F003 00 Location loc=1,C001,0\n";
    const Q: u32 = 0x123;

    fn town() -> Schedules {
        let mut s = Schedules::build(WORLD, PACKAGES, None);
        s.atlas.add_doors(0xC001, DOORS);
        s
    }

    fn stages(n: u16) -> BTreeMap<u32, u16> {
        [(Q, n)].into_iter().collect()
    }

    #[test]
    fn round261_a_townsman_at_ten_is_at_his_stall_and_at_eleven_at_night_in_his_house() {
        let s = town();
        let at10 = s.spot(0xA1, &stages(10), 10.0).unwrap();
        assert_eq!((at10.pkg, at10.space, at10.pos, at10.arrived), (0xF001, Space::Exterior(0xAAAA), Some([3000.0, 0.0, 0.0]), true));
        let at23 = s.spot(0xA1, &stages(10), 23.0).unwrap();
        assert_eq!((at23.pkg, at23.space, at23.pos, at23.arrived), (0xF003, Space::Interior(0xC001), None, true));
        let at3 = s.spot(0xA1, &stages(10), 3.0).unwrap();
        assert_eq!((at3.pkg, at3.space, at3.pos), (0xF002, Space::Interior(0xC001), Some([100.0, 0.0, 0.0])));
        // the stall's exterior cell names him as a candidate
        assert_eq!(s.by_cell.get(&CellKey::at(0xAAAA, [3000.0, 0.0, 0.0])), Some(&vec![0xA1]));
    }

    /// (round 263: un-ignored) The market's minute is unset (-1): the engine's start hour is 9 - 1/60 (`Schedule::start_hour`, signed), so
    /// the market is current from 8:59; round 261 clamped the minute to 0, asked the selection at 8:59:30, found the market already
    /// current there, saw no change at any boundary and called him arrived.
    #[test]
    fn round261_a_schedule_crossing_his_door() {
        let s = town();
        assert_eq!(s.spot(0xA1, &stages(10), 8.0 + 59.5 / 60.0).unwrap().pkg, 0xF001, "8:59:30: the market (the engine's minute -1)");
        assert_eq!(s.spot(0xA1, &stages(10), 8.0 + 58.5 / 60.0).unwrap().pkg, 0xF003, "8:58:30: still home");
        // 9:05: 6 game minutes since 8:59 = 18 real seconds = 1440 units; his home package has no point in the house (PLDT 1), so the
        // walk starts at its door, crossed whole, and goes 1440 on from the outside door toward the stall
        let w = s.spot(0xA1, &stages(10), 9.0 + 5.0 / 60.0).unwrap();
        assert_eq!((w.pkg, w.space, w.arrived), (0xF001, Space::Exterior(0xAAAA), false));
        let p = w.pos.unwrap();
        let along = ((p[0] - 500.0).powi(2) + (p[1] - 500.0).powi(2)).sqrt();
        assert!((along - 1440.0).abs() < 1.0, "{p:?}");
        assert!(w.note.is_some(), "no navmesh here: the straight line, said");
        // 9:00:10 game = 0.5 s real = 40 units: his home package has no point in the house (PLDT 1), so the walk starts at its door: 40 out
        let w = s.spot(0xA1, &stages(10), 9.0 + 0.5 / 60.0 / 6.0 * 2.0).unwrap();
        assert_eq!((w.space, w.arrived), (Space::Exterior(0xAAAA), false));
        // 13:01 he walks home: outside, 240 units from his stall toward his door
        let h = s.spot(0xA1, &stages(10), 13.0 + 1.0 / 60.0).unwrap();
        assert_eq!((h.pkg, h.space, h.arrived), (0xF003, Space::Exterior(0xAAAA), false));
        // with no door known, the crossing is not guessed
        let nodoor = Schedules::build(WORLD, PACKAGES, None);
        assert!(nodoor.spot(0xA1, &stages(10), 9.1).unwrap_err().contains("no load door"));
    }

    /// (round 263) A walk from one interior to another goes through the doors graph (out of one house, across the street, into the other).
    #[test]
    fn round263_an_interior_to_interior_walk_through_the_doors() {
        let mut a = Atlas::parse("C 0000C001 00000000 00000000 1 0 0 0\nC 0000C003 00000000 00000000 1 0 0 0\nC 0000C002 00000000 0000AAAA 0 0 0 0\n\
R 000000E1 0000001F 0000C001 400.0 0.0 0.0 0 0 0\nR 000000E2 0000001F 0000C002 500.0 500.0 0.0 0 0 0\n\
R 000000E3 0000001F 0000C003 10.0 0.0 0.0 0 0 0\nR 000000E4 0000001F 0000C002 1500.0 500.0 0.0 0 0 0\n");
        a.add_doors(0xC001, DOORS);
        a.add_doors(0xC003, &DOORS.replace("000000E1", "000000E3").replace("000000E2", "000000E4").replace("[500.0, 500.0, 0.0, 0.0", "[1500.0, 500.0, 0.0, 0.0").replace("\"pos\": [400.0", "\"pos\": [10.0"));
        let legs = a.door_legs((Space::Interior(0xC001), Some([100.0, 0.0, 0.0])), (Space::Interior(0xC003), None)).unwrap();
        assert_eq!(legs, vec![(Space::Interior(0xC001), [100.0, 0.0, 0.0], [400.0, 0.0, 0.0]), (Space::Exterior(0xAAAA), [500.0, 500.0, 0.0], [1500.0, 500.0, 0.0]), (Space::Interior(0xC003), [10.0, 0.0, 0.0], [10.0, 0.0, 0.0])]);
        assert_eq!(a.door_legs((Space::Interior(0xC001), None), (Space::Interior(0xC001), None)), Some(vec![]));
        assert_eq!(a.door_legs((Space::Interior(0xC001), None), (Space::Exterior(0xBBBB), None)), None);
    }

    /// (round 263) The package kinds with no Location: a seat by its target (a reference), a linked reference (PLDT 6 and target type 3),
    /// a Patrol's start (and past it: OPEN), an object-type target and an alias (OPEN, not guessed).
    #[test]
    fn round263_a_package_placed_by_its_target_or_linked_ref() {
        let world = "T 000000A2 ACHR\nC 0000C002 00000000 0000AAAA 0 0 0 0\n\
R 000000A2 000000B2 0000C002 0.0 0.0 0.0 0 0 0 00000000:000000D3 0000ABCD:000000D4\n\
R 000000D3 0000003B 0000C002 800.0 0.0 0.0 0 0 0\nR 000000D4 0000003B 0000C002 0.0 900.0 0.0 0 0 0\nR 000000D5 0000003B 0000C002 300.0 300.0 0.0 0 0 0\n";
        let pk = "N 000000B2 0000F010 0000F011 0000F012 0000F013 0000F014 0000F015 0000F016 0000F017\n\
P 0000F010 GuardSit type=18 flags=0 template=000A9277 sched=-1,-1,0,-1,-1,0 loc=- target=-\nI 0000F010 00 SingleRef tgt=0,D5,0\n\
P 0000F011 PostLinked type=18 flags=0 template=0001C254 sched=-1,-1,0,-1,-1,0 loc=6,ABCD,300 target=-\n\
P 0000F012 PatrolStart type=18 flags=0 template=00017723 sched=-1,-1,0,-1,-1,0 loc=- target=3,0,0\n\
P 0000F013 SleepBed type=18 flags=0 template=00019717 sched=-1,-1,0,-1,-1,0 loc=- target=2,1A,0\n\
P 0000F014 Alias type=18 flags=0 template=0001C254 sched=-1,-1,0,-1,-1,0 loc=8,3,0 target=-\n\
P 0000F015 StayHere type=18 flags=0 template=00016FAA sched=-1,-1,0,-1,-1,0 loc=12,0,0 target=-\n\
P 0000F016 StayInCart type=18 flags=0 template=000654E2 sched=-1,-1,0,-1,-1,0 loc=- target=-\nI 0000F016 03 Float f0\n\
P 0000F017 NoSuchLink type=18 flags=0 template=0001C254 sched=-1,-1,0,-1,-1,0 loc=6,9999,300 target=-\n";
        let s = Schedules::build(world, pk, None);
        let none = BTreeMap::new();
        let d = Data { packages: &s.packages, world: &s.world, atlas: &s.atlas, stages: &none, facts: None };
        assert_eq!(place_of(&d, 0xA2, 0xF010), Ok((Space::Exterior(0xAAAA), Some([300.0, 300.0, 0.0]), 0xC002)), "a seat: its target");
        assert_eq!(place_of(&d, 0xA2, 0xF011).map(|x| x.1), Ok(Some([0.0, 900.0, 0.0])), "PLDT 6: the linked ref by its keyword");
        assert_eq!(place_of(&d, 0xA2, 0xF012).map(|x| x.1), Ok(Some([800.0, 0.0, 0.0])), "a Patrol's start: the linked ref");
        assert!(place_of(&d, 0xA2, 0xF013).unwrap_err().contains("OPEN"), "a bed by object type: the engine's search, not guessed");
        assert!(place_of(&d, 0xA2, 0xF014).unwrap_err().contains("OPEN"), "an alias: not here");
        // (r849) his current location, nothing that names a place, a link he does not have: he stays where he is
        for pkg in [0xF015, 0xF016, 0xF017] {
            assert_eq!(place_of(&d, 0xA2, pkg), Ok((Space::Exterior(0xAAAA), Some([0.0, 0.0, 0.0]), 0xC002)), "{pkg:X}");
        }
        // at the seat all day (no schedule): arrived
        let at = s.spot(0xA2, &none, 12.0).unwrap();
        assert_eq!((at.pkg, at.pos, at.arrived), (0xF010, Some([300.0, 300.0, 0.0]), true));
    }

    #[test]
    fn round261_a_condition_that_changes_with_a_quest_stage() {
        let s = town();
        assert_eq!(s.spot(0xA1, &stages(10), 10.0).unwrap().pkg, 0xF001);
        let f = s.spot(0xA1, &stages(20), 10.0).unwrap();
        assert_eq!((f.pkg, f.space, f.pos), (0xF004, Space::Exterior(0xAAAA), Some([6000.0, 0.0, 0.0])));
        assert_eq!(s.spot(0xA1, &stages(20), 23.0).unwrap().pkg, 0xF004);
    }

    /// (r621) An exterior's doors file joins a city worldspace (BBBB) to the open world (AAAA) by its gate (an exterior-to-exterior
    /// door), so the house in the city (C001, its door known from its own file) reaches AAAA; the city's file listing the house's door
    /// again adds nothing; an initially disabled door (record flag 0x800) is skipped (the engine's door search).
    #[test]
    fn r621_an_exterior_doors_file_joins_a_city_to_the_open_world() {
        let mut a = Atlas::parse("C 0000C001 00000000 00000000 1 0 0 0\nC 0000C002 00000000 0000BBBB 0 0 0 0\nC 0000C004 00000000 0000AAAA 0 0 0 0\n\
R 000000E1 0000001F 0000C001 400.0 0.0 0.0 0 0 0\nR 000000E2 0000001F 0000C002 500.0 500.0 0.0 0 0 0\n\
R 000000F1 0000001F 0000C002 900.0 0.0 0.0 0 0 0\nR 000000F2 0000001F 0000C004 -100.0 0.0 0.0 0 0 0\nR 000000F3 0000001F 0000C002 950.0 0.0 0.0 0 0 0\n");
        a.add_doors(0xC001, DOORS);
        let to_open = (Space::Exterior(0xAAAA), None);
        assert_eq!(a.door_legs((Space::Interior(0xC001), None), to_open), None, "the interiors' files alone: no way out of the city");
        let door = |key: &str, other: &str, to: &str, pos: &str, flags: u32| {
            format!(r#""{key}": {{"locked": false, "lock": null, "load": true, "teleport": "{other}", "teleport_to": [{to}, 0.0, 0.0, 0.0], "auto": false, "obnd": [0, 0, 0, 1, 1, 1], "pos": [{pos}], "rot": [0.0, 0.0, 0.0], "scale": 1.0, "flags": {flags}, "story": []}}"#)
        };
        // the city's file: the house's door again (E2 -> E1), a disabled side gate (F3), the main gate (F1 -> F2)
        let city = format!(r#"{{"doors": {{{}, {}, {}}}}}"#, door("000000E2", "000000E1", "400.0, 0.0", "500.0, 500.0, 0.0", 1024), door("000000F3", "000000F2", "-50.0, 0.0", "950.0, 0.0, 0.0", 0x800 | 1024), door("000000F1", "000000F2", "-100.0, 0.0", "900.0, 0.0, 0.0", 1024));
        assert_eq!(a.add_exterior_doors(0xBBBB, &city), 1, "only the main gate is new");
        let legs = a.door_legs((Space::Interior(0xC001), Some([100.0, 0.0, 0.0])), to_open).unwrap();
        assert_eq!(legs, vec![(Space::Interior(0xC001), [100.0, 0.0, 0.0], [400.0, 0.0, 0.0]), (Space::Exterior(0xBBBB), [500.0, 500.0, 0.0], [900.0, 0.0, 0.0]), (Space::Exterior(0xAAAA), [-100.0, 0.0, 0.0], [-100.0, 0.0, 0.0])]);
        assert_eq!(a.add_exterior_doors(0xBBBB, &city), 0, "an overlapping grid file adds nothing again");
    }

    #[test]
    fn round261_the_schedule_is_the_same_after_a_restart_and_for_a_late_joiner() {
        // a restart rebuilds from the same data; a late joiner asks at a later hour of the same clock: each answer is a function of the inputs
        let (a, b) = (town(), town());
        for i in 0..96 {
            let h = i as f32 * 0.25;
            for st in [10, 20] {
                assert_eq!(a.spot(0xA1, &stages(st), h), b.spot(0xA1, &stages(st), h), "hour {h} stage {st}");
            }
        }
    }

    /// The installed catalogue's Riften (real data): Drifa 00019DCF (her market 9:00 x 4 h, her house 00016BD9), and the cost of asking a
    /// Riften-sized town at once (every actor any of whose packages has its place in a Riften cell).
    #[test]
    fn round261_riften_from_the_data_and_the_cost_of_a_town() {
        let t0 = std::time::Instant::now();
        let Some(s) = Schedules::installed() else {
            crate::proofinputs::not_checked("no catalogue (world.txt, packages.txt) on this machine (SK_CATALOG, else ~/.cache/sk-allq/catalog)");
            return;
        };
        let build = t0.elapsed().as_secs_f64();
        let st = BTreeMap::new();
        println!("navmesh: {}", if s.nav.is_some() { "loaded" } else { "none (straight lines)" });
        let ten = s.spot(0x19DCF, &st, 10.0);
        let night = s.spot(0x19DCF, &st, 23.0);
        println!("Drifa 00019DCF at 10:00: {ten:?}; at 23:00: {night:?}");
        assert_eq!(ten.as_ref().map(|x| x.space), Ok(Space::Exterior(0x16BB4)));
        assert_eq!(night.as_ref().map(|x| x.space), Ok(Space::Interior(0x16BD9)));
        let mut riften: Vec<u32> = s.by_cell.iter().filter(|(k, _)| k.world == 0x16BB4).flat_map(|(_, v)| v.iter().copied()).collect();
        riften.sort_unstable();
        riften.dedup();
        let t = std::time::Instant::now();
        let mut placed = 0;
        let mut why: BTreeMap<String, usize> = BTreeMap::new();
        for &f in &riften {
            match s.spot(f, &st, 10.0) {
                Ok(_) => placed += 1,
                Err(e) => *why.entry(e.chars().take(70).collect()).or_default() += 1,
            }
        }
        let dt = t.elapsed().as_secs_f64();
        println!(
            "Riften: built in {build:.1} s, {} by_cell cells; {} candidates, {placed} placed by schedule at 10:00 in {:.2} ms ({:.1} us each); not placed: {why:?}",
            s.by_cell.len(),
            riften.len(),
            dt * 1e3,
            dt * 1e6 / riften.len().max(1) as f64
        );
        assert!(placed >= 1, "Riften: none placed");
    }

    /// (mq-run round 370) Gym scene riften-market-by-schedule (real data): at the scene's hour, 10:30, the schedule has Drifa 00019DCF
    /// (RiftenDrifaMarket9x4) and Bolli 00019DD7 (RiftenBolliMarket10x5, half an hour into his walk from his house 00016BD6) in Riften's
    /// worldspace within the scene's 700 of the market marker 00044346 at (173106, -97322). batch-1205-1223/23c61a1d: the server adopted
    /// both there (x-00016BB4) and every game still showed them in their houses: the place is the server's, the miss was each game's
    /// copy in another space (the scene's `ini`, scene lint rule 27), not this rule.
    #[test]
    fn round370_at_half_past_ten_drifa_and_bolli_are_at_riftens_market() {
        let Some(s) = Schedules::installed() else {
            crate::proofinputs::not_checked("no catalogue (world.txt, packages.txt) on this machine (SK_CATALOG, else ~/.cache/sk-allq/catalog)");
            return;
        };
        let st = BTreeMap::new();
        for (form, pkg) in [(0x19DCF_u32, 0x5EF13_u32), (0x19DD7, 0x449CE)] {
            let at = s.spot(form, &st, 10.5).unwrap_or_else(|e| panic!("{form:08X} at 10:30: {e}"));
            println!("{form:08X} at 10:30: {at:?}");
            assert_eq!((at.pkg, at.space), (pkg, Space::Exterior(0x16BB4)), "{form:08X}: {at:?}");
            let p = at.pos.expect("an exterior spot has its point");
            let off = ((p[0] - 173106.0).powi(2) + (p[1] + 97322.0).powi(2)).sqrt();
            assert!(off <= 700.0, "{form:08X} is {off:.0} from the market marker: {at:?}");
        }
    }

    /// (mq-run round 267) The seven towns' table (real data): a town's cells are the exterior cells where a package named for it (its
    /// editor id contains the town's name) has its place; its candidates are every actor `by_cell` names in those cells (what its cells'
    /// loads ask). Placed = the schedule gives a spot at that hour (anywhere); the rest by why (the OPEN rules).
    #[test]
    fn round267_seven_towns_placed_at_ten_and_at_eleven_at_night() {
        let Some(s) = Schedules::installed() else {
            crate::proofinputs::not_checked("no catalogue (world.txt, packages.txt) on this machine (SK_CATALOG, else ~/.cache/sk-allq/catalog)");
            return;
        };
        let st = BTreeMap::new();
        let none = BTreeMap::new();
        let d = Data { packages: &s.packages, world: &s.world, atlas: &s.atlas, stages: &none, facts: None };
        let mut total = (0, 0, 0);
        for town in ["Whiterun", "Riverwood", "Riften", "Ivarstead", "Kynesgrove", "Solitude", "Windhelm"] {
            let mut cells = std::collections::BTreeSet::new();
            for (&form, &base) in &s.atlas.actors {
                for pkg in s.packages.selectable(base) {
                    if !s.packages.by_form.get(&pkg).is_some_and(|p| p.edid.contains(town)) {
                        continue;
                    }
                    if let Ok((Space::Exterior(w), Some(p), _)) = place_of(&d, form, pkg) {
                        cells.insert(CellKey::at(w, p));
                    }
                }
            }
            let mut cands: Vec<u32> = cells.iter().filter_map(|k| s.by_cell.get(k)).flatten().copied().collect();
            cands.sort_unstable();
            cands.dedup();
            let mut row = format!("{town}: {} cells, {} candidates", cells.len(), cands.len());
            for hour in [10.0, 23.0] {
                let t = std::time::Instant::now();
                let mut placed = 0;
                let mut why: BTreeMap<String, usize> = BTreeMap::new();
                for &f in &cands {
                    match s.spot(f, &st, hour) {
                        Ok(_) => placed += 1,
                        Err(e) => {
                            // the reason with its forms blanked (so like reasons group)
                            let k: String = e.split(' ').map(|w| if w.trim_matches(|c: char| !c.is_ascii_hexdigit()).len() == 8 { "#" } else { w }).collect::<Vec<_>>().join(" ");
                            *why.entry(k.chars().take(70).collect()).or_default() += 1;
                        }
                    }
                }
                let mut top: Vec<(usize, String)> = why.into_iter().map(|(w, n)| (n, w)).collect();
                top.sort_by(|a, b| b.0.cmp(&a.0));
                row += &format!(
                    "; {hour:.0}:00 placed {placed}/{} ({:.1} ms), top unplaced: {}",
                    cands.len(),
                    t.elapsed().as_secs_f64() * 1e3,
                    top.iter().take(3).map(|(n, w)| format!("{n} x {w}")).collect::<Vec<_>>().join(" | ")
                );
                if hour == 10.0 {
                    total.1 += placed;
                } else {
                    total.2 += placed;
                }
            }
            total.0 += cands.len();
            println!("TOWN {row}");
        }
        println!("TOWN all seven: {} candidates; placed {} at 10:00, {} at 23:00", total.0, total.1, total.2);
        assert!(total.1 > 0 && total.2 > 0);
    }
    // (r618) A Greybeard-like patrol: A1 (base B0) in the interior C001 stands at his post X 104 (0,-800) all day except 8:00 x 4 h, a
    // looping Patrol (template 00017723) from idle marker 101 (0,0) by its links to 102 (1000,0), 103 (1000,1000) and back to 101.
    const PWORLD: &str = "T 000000A1 ACHR\n\
T 0000B500 IDLM\n\
C 0000C001 00000000 00000000 1 0 0 0\n\
R 000000A1 000000B0 0000C001 0.0 -800.0 0.0 0 0 0\n\
R 00000104 0000003B 0000C001 0.0 -800.0 0.0 0 0 0\n\
R 00000101 0000B500 0000C001 0.0 0.0 0.0 0 0 0 00000000:00000102\n\
R 00000102 0000B500 0000C001 1000.0 0.0 0.0 0 0 0 00000000:00000103\n\
R 00000103 0000B500 0000C001 1000.0 1000.0 0.0 0 0 0 00000000:00000101\n";
    const PPACKAGES: &str = "N 000000B0 0000F010 0000F011\n\
P 0000F010 GuardPatrol8x4 type=18 flags=0 template=00017723 sched=-1,-1,0,8,-1,240 loc=- target=0,101,0\n\
I 0000F010 00 SingleRef tgt=0,101,0\n\
I 0000F010 01 Float f0\n\
I 0000F010 02 Bool b1\n\
P 0000F011 GuardPost type=18 flags=0 template=0001C254 sched=-1,-1,0,-1,-1,0 loc=0,104,128 target=-\n\
I 0000F011 00 Location loc=0,104,128\n";
    /// game hour of `real` seconds after 7:59 (the patrol's start, minute -1)
    fn after_759(real: f32) -> f32 {
        8.0 - 1.0 / 60.0 + real * TIMESCALE / 3600.0
    }

    /// (r618) Where on his route a patroller is at an hour: the walk from his post to the route's start (800 units: 10 s), then the
    /// route by the engine's rules (sk-sim `ai::patrol`): with the side file's idle times (10 s at each idle marker) he stops at each
    /// node, the arrival radius (35 at an idle marker) short of it; without them (no `PIK`) the markers are passed, as the regions'
    /// Patrol leaf does. Seen failing before r618: every hour of a Patrol was "where on its route he is at this hour is OPEN".
    #[test]
    fn r618_a_patrollers_place_on_his_route_at_an_hour() {
        set_patrol_walk(Some(true));
        let mut s = Schedules::build(PWORLD, PPACKAGES, None);
        s.atlas.add_patrol_idle("PIK 1\nPI 00000101 10.000\nPI 00000102 10.000\nPI 00000103 10.000\n");
        let at = |s: &Schedules, real: f32| s.spot(0xA1, &BTreeMap::new(), after_759(real)).unwrap();
        // 5 s in: on the walk to the start (400 of 800)
        let w = at(&s, 5.0);
        assert_eq!((w.pkg, w.arrived), (0xF010, false));
        assert!(dist(w.pos.unwrap(), [0.0, -400.0, 0.0]) < 1.0, "{:?}", w.pos);
        // 15 s: 5 s into his 10 s stay at 101
        let w = at(&s, 15.0);
        assert!(w.arrived && dist(w.pos.unwrap(), [0.0, 0.0, 0.0]) < 1.0 && w.note.as_deref().is_some_and(|n| n.contains("stopped at node 00000101")), "{w:?}");
        // 26.25 s: 6.25 s past the stay = 500 units toward 102
        let w = at(&s, 26.25);
        assert!(dist(w.pos.unwrap(), [500.0, 0.0, 0.0]) < 1.0 && w.note.as_deref().is_some_and(|n| n.contains("walking to node 00000102")), "{w:?}");
        // 20 + 965/80 + 5 s: stopped at 102, its radius (35) short of it
        let w = at(&s, 20.0 + 965.0 / 80.0 + 5.0);
        assert!(dist(w.pos.unwrap(), [965.0, 0.0, 0.0]) < 1.0 && w.note.as_deref().is_some_and(|n| n.contains("stopped at node 00000102")), "{w:?}");
        // the same answer asked again (a late joiner, a restart): deterministic from the clock
        assert_eq!(at(&s, 26.25), at(&s, 26.25));
        // no idle times in the data: the idle markers are passed (passes_through), 15 s = 400 units past the start toward 102
        let s2 = Schedules::build(PWORLD, PPACKAGES, None);
        let w = at(&s2, 15.0);
        assert!(dist(w.pos.unwrap(), [400.0, 0.0, 0.0]) < 1.0, "{w:?}");
        // the switch off: refused as before
        set_patrol_walk(Some(false));
        assert!(s.spot(0xA1, &BTreeMap::new(), after_759(15.0)).unwrap_err().contains("is a Patrol"));
        set_patrol_walk(None);
    }

}
