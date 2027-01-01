//! Getting from one place to another across spaces: the load doors (teleport links) between the interior cells and the
//! exterior, then a path in each space. docs/re/AI.md 7.2.
//!
//! The space-level search is `TeleportDoorSearch` (vtable 0x141696228, expansion `FUN_1404911C0`): the nodes are spaces (a
//! cell, or a worldspace for the outdoors), the links are the load doors standing in the current space, an edge costs the
//! 3D distance from where the actor arrived in the space to the door (`FUN_1404911C0`: `g + |arrival - door pos|`, plus
//! `fMinimalUsePathingCost` (409600) for a locked door when the mode asks for it), and the heuristic is the constant 1.0
//! (so it is Dijkstra). A door whose reference is initially disabled (record flag 0x800) is skipped (the first test of the loop). NOT replicated: the open list's order among equal costs (here the lower door ref wins).
use super::cost::Req;
use super::path::{find_path_with, Outcome, Path};
use super::probe::Probe;
use super::sknav::{LoadDoor, NavData};
use crate::state::Vec3;
use std::collections::{BTreeMap, BTreeSet};

/// `fMinimalUsePathingCost:Pathfinding` (0x141ED2220).
pub const LOCKED_DOOR_COST: f32 = 409600.0;
/// Skyrim's exterior cells list the worldspace's persistent cell for their load doors (Tamriel: 0xD74).
pub const TAMRIEL_PERSISTENT: u32 = 0xD74;

/// The meshes a point in `space` may be on: an interior cell's, or the exterior cell grid it falls in.
pub fn candidates(d: &NavData, space: u32, p: [f32; 3]) -> Vec<usize> {
    if let Some(world) = d.world_of(space) {
        let (gx, gy) = ((p[0] / 4096.0).floor() as i32 as i16, (p[1] / 4096.0).floor() as i32 as i16);
        d.set.of_grid(world, gx, gy)
    } else {
        d.set.of_cell(space)
    }
}

/// The doors to take from `from` (space, position) to reach `to_space`: Dijkstra over spaces.
pub fn door_chain(d: &NavData, from_space: u32, from_pos: [f32; 3], to_space: u32, locked: &dyn Fn(u32) -> bool) -> Option<Vec<u32>> {
    door_chain_in(&d.doors, from_space, from_pos, to_space, locked)
}

/// `door_chain` over a bare door table (the streaming store keeps one).
pub fn door_chain_in(doors: &BTreeMap<u32, LoadDoor>, from_space: u32, from_pos: [f32; 3], to_space: u32, locked: &dyn Fn(u32) -> bool) -> Option<Vec<u32>> {
    // best[space] = (cost, arrival pos, door used, previous space)
    let mut best: BTreeMap<u32, (f32, [f32; 3], u32, u32)> = BTreeMap::new();
    best.insert(from_space, (0.0, from_pos, 0, 0));
    let mut done: BTreeMap<u32, ()> = BTreeMap::new();
    // (r948, SK_READY_OFF_TICK) each space's doors (in the table's order) and the unfinished spaces by cost (never negative: its bits order as
    // it does), so a space expanded passes over its own doors, not over every door and every space seen
    let indexed = super::store::ready_off_tick_on();
    // (r1039: one sorted list, not a map of lists: made for every chain asked, thousands of doors)
    let mut of: Vec<&LoadDoor> = if indexed { doors.values().collect() } else { Vec::new() };
    of.sort_by_key(|d| d.cell); // (stable: a space's doors stay in the table's order)
    let mut open: BTreeSet<(u32, u32)> = [(0f32.to_bits(), from_space)].into();
    loop {
        // the cheapest unfinished space (ties: lowest space id)
        let cur = if indexed { open.pop_first().map(|(_, s)| (s, best[&s])) } else { best.iter().filter(|(s, _)| !done.contains_key(s)).min_by(|a, b| a.1 .0.partial_cmp(&b.1 .0).unwrap().then(a.0.cmp(b.0))).map(|(s, v)| (*s, *v)) };
        let (space, (g, arr, _, _)) = cur?;
        if space == to_space {
            let mut chain = Vec::new();
            let mut s = space;
            while s != from_space {
                let (_, _, door, prev) = best[&s];
                chain.push(door);
                s = prev;
            }
            chain.reverse();
            return Some(chain);
        }
        done.insert(space, ());
        let own: Box<dyn Iterator<Item = &LoadDoor>> = if indexed { Box::new(of[of.partition_point(|d| d.cell < space)..].iter().copied().take_while(move |d| d.cell == space)) } else { Box::new(doors.values().filter(|x| x.cell == space)) };
        for door in own {
            if door.dest_cell == 0 || door.flags & super::infos::INITIALLY_DISABLED != 0 {
                continue;
            }
            let dx = arr[0] - door.pos[0];
            let dy = arr[1] - door.pos[1];
            let dz = arr[2] - door.pos[2];
            let mut cost = g + (dx * dx + dy * dy + dz * dz).sqrt();
            if locked(door.door) {
                cost += LOCKED_DOOR_COST;
            }
            let better = best.get(&door.dest_cell).map_or(true, |b| cost < b.0);
            if better && !done.contains_key(&door.dest_cell) {
                if indexed {
                    if let Some(b) = best.get(&door.dest_cell) {
                        open.remove(&(b.0.to_bits(), door.dest_cell));
                    }
                    open.insert((cost.to_bits(), door.dest_cell));
                }
                best.insert(door.dest_cell, (cost, door.dest_pos, door.door, space));
            }
        }
    }
}

#[derive(Clone, Debug)]
pub struct Leg {
    pub space: u32,
    /// the load door this leg ends at (None for the last leg)
    pub door: Option<u32>,
    pub path: Path,
}

#[derive(Clone, Debug)]
pub struct Route {
    pub legs: Vec<Leg>,
    /// every leg succeeded
    pub complete: bool,
}

/// (r977, 12-23, `SK_PATH_OWN_WINDOW`) default on; 0: a walker's path outdoors may use every mesh its region holds, for whomever it holds them.
/// Origin: leg 00's Gunnar 000AAF96, bound for a place 4,900 away in Helgen: the crossings that failed to smooth cost 100 times more
/// (`BAD_TRIANGLE_MULTIPLIER`), and with half of Skyrim in the region (other actors' ways) the way round it was the cheaper one: out of the
/// west gate and 60,000 units west. He stood at the gate, shut before the attack, for 403 s. A STAND-IN: the engine first searches the
/// NAVI infos and lets the triangle search use the meshes of that way alone (docs/re/AI.md 7.2, not ported); here the same request's own
/// search-radius limit (cost.rs) holds the search to the ground between the two ends and two cells round it, and where that has no way
/// the search is free, as before.
pub fn own_window_on() -> bool {
    static ENV: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    OWN_WINDOW_SET.get().unwrap_or_else(|| *ENV.get_or_init(|| std::env::var("SK_PATH_OWN_WINDOW").map_or(true, |v| v != "0")))
}
thread_local! {
    static OWN_WINDOW_SET: std::cell::Cell<Option<bool>> = const { std::cell::Cell::new(None) };
}
/// (r977) Tests: `SK_PATH_OWN_WINDOW` for this thread alone (None: the environment's).
pub fn set_own_window(v: Option<bool>) {
    OWN_WINDOW_SET.set(v);
}
/// Two exterior grid cells.
const OWN_WINDOW: f32 = 8192.0;

/// (r1125, 12-29, `SK_PATH_GOAL_CELL`, default on; `0`: as before) A goal on the navmesh of the next exterior grid cell is looked for there from
/// the first search on, also with a collision probe. Without a probe such a search failed and ran again with both cells' meshes; with one (a
/// fight's, `SK_FIGHT_PATH_PROBE`) it did not fail: it took the goal for a place off the navmesh and led by the edge point of the START's cell
/// nearest it. Origin: whole leg 06 (batch-1229-1213), replayed: once down on the path, the frost troll 000BFC44 at x 49116 pushed for good at
/// a rock by (49130, -62507), its target 229 away in the open at x 49230: the cells' border is x 49152. Only a fight asks for it (ai/fight.rs
/// `Req::goal_cell`); a story walker's search (brain.rs, also with a probe) is as before.
pub fn goal_cell_on() -> bool {
    static ENV: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    // (r1125, 12-29) SK_PATH_GOAL_CELL: default on; the same troll, stopped short of a target over the cell's border (batch-1229-1213)
    GOAL_CELL_SET.get().unwrap_or_else(|| *ENV.get_or_init(|| std::env::var("SK_PATH_GOAL_CELL").map_or(true, |v| v != "0")))
}
thread_local! {
    static GOAL_CELL_SET: std::cell::Cell<Option<bool>> = const { std::cell::Cell::new(None) };
}
/// (r1125) Tests: `SK_PATH_GOAL_CELL` for this thread alone (None: the environment's).
pub fn set_goal_cell(v: Option<bool>) {
    GOAL_CELL_SET.set(v);
}

/// A route between two spaces: a path to each door of the chain, then on from the other side.
pub fn route(d: &NavData, req: &Req, from: (u32, [f32; 3]), to: (u32, [f32; 3]), locked: &dyn Fn(u32) -> bool, probe: Option<&dyn Probe>) -> Option<Route> {
    let chain = if from.0 == to.0 { Vec::new() } else { door_chain(d, from.0, from.1, to.0, locked)? };
    let find = |space: u32, cands: &[usize], pos: [f32; 3], goal: [f32; 3]| {
        if own_window_on() && req.limit.is_none() && d.world_of(space).is_some() {
            let v = Vec3::new(goal[0] - pos[0], goal[1] - pos[1], goal[2] - pos[2]);
            let mid = [pos[0] + v.x * 0.5, pos[1] + v.y * 0.5, pos[2] + v.z * 0.5];
            let own = Req { limit: Some((mid, v.len() * 0.5 + OWN_WINDOW)), ..*req };
            if super::path::reach_first_on() {
                return super::path::find_path_own_first(&d.set, req, &own, cands, pos, goal, probe);
            }
            let path = find_path_with(&d.set, &own, cands, pos, goal, probe);
            if path.outcome == Outcome::Success && !path.nodes.is_empty() {
                return path;
            }
        }
        find_path_with(&d.set, req, cands, pos, goal, probe)
    };
    route_with(&d.doors, chain, from, to, &mut |space, pos, goal, door| {
        if super::slice::out() {
            return Path { outcome: Outcome::Failed, method: super::path::Method::TriangleCentres, nodes: Vec::new(), expanded: 0 }; // (thrown away: slice.rs)
        }
        let mut cands = candidates(d, space, pos);
        if req.goal_cell && probe.is_some() && super::path::resolve(&d.set, &cands, goal).is_none() {
            let own = candidates(d, space, goal);
            if super::path::resolve(&d.set, &own, goal).is_some() {
                cands.extend(own.into_iter().filter(|m| !cands.contains(m)).collect::<Vec<_>>());
            }
        }
        let mut path = find(space, &cands, pos, goal);
        let mut c2 = cands.clone();
        if path.outcome == Outcome::Failed || path.nodes.is_empty() {
            // the exterior grid cell of a far goal may differ from the start's: retry with both cells' meshes
            c2.extend(candidates(d, space, goal).into_iter().filter(|m| !cands.contains(m)));
            path = find(space, &c2, pos, goal);
        }
        // (r854) a load door whose reference stands off the navmesh (Whiterun's barracks door 00039EE6, 140 units over the mesh at the top
        // of its steps): the navmesh's own door triangle for it (the NVNM door list: `DoorTri`, the triangle the engine's path to a load
        // door ends on, AI.md 7.2 "Door traversal"), its centroid the leg's goal. Only where the door's own point has no path.
        if let (true, Some(r)) = (path.outcome == Outcome::Failed || path.nodes.is_empty(), door) {
            if let Some(g) = door_triangle(d, &c2, space, goal, r) {
                c2.extend(candidates(d, space, g).into_iter().filter(|m| !c2.contains(m)).collect::<Vec<_>>());
                path = find(space, &c2, pos, g);
            }
        }
        path
    })
}

/// (r854) The centroid of a navmesh triangle in `space` the mesh data marks as load door `door`'s (`NavMesh::doors`), nearest `near`,
/// among `cands` and the meshes of `near`'s grid cell.
fn door_triangle(d: &NavData, cands: &[usize], space: u32, near: [f32; 3], door: u32) -> Option<[f32; 3]> {
    let mut ms: Vec<usize> = cands.to_vec();
    ms.extend(candidates(d, space, near));
    let dist = |p: [f32; 3]| { let (x, y, z) = (p[0] - near[0], p[1] - near[1], p[2] - near[2]); x * x + y * y + z * z }; // (the sim bans powi: lint.rs)
    ms.iter().filter_map(|&i| d.set.meshes.get(i)).flat_map(|m| m.doors.iter().filter(|t| t.door == door).map(move |t| m.centroid(t.tri))).min_by(|a, b| dist(*a).total_cmp(&dist(*b)))
}

/// The legs of a chain of doors; `leg(space, from, to, door)` finds the path inside one space (`door`: the load door the leg ends at).
pub fn route_with(doors: &BTreeMap<u32, LoadDoor>, chain: Vec<u32>, from: (u32, [f32; 3]), to: (u32, [f32; 3]), leg: &mut dyn FnMut(u32, [f32; 3], [f32; 3], Option<u32>) -> Path) -> Option<Route> {
    let mut legs = Vec::new();
    let (mut space, mut pos) = from;
    let mut complete = true;
    for door_ref in chain.iter().copied().map(Some).chain(std::iter::once(None)) {
        let (goal, next) = match door_ref {
            Some(r) => {
                let door = &doors[&r];
                (door.pos, Some((door.dest_cell, door.dest_pos)))
            }
            None => (to.1, None),
        };
        let path = leg(space, pos, goal, door_ref);
        complete &= path.outcome == Outcome::Success;
        legs.push(Leg { space, door: door_ref, path });
        if let Some((s, p)) = next {
            space = s;
            pos = p;
        }
    }
    Some(Route { legs, complete })
}
