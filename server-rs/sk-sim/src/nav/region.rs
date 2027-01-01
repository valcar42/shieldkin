//! Paths across a region too big to hold: the high-level search over the NAVI infos chooses the route (`nav::infos`), the meshes of
//! that route are streamed in from the `Store`, and the detailed search runs over just those (the engine's first pass over the
//! "loaded" navmeshes of the route's virtual nodes, `FUN_141152D00`). If that finds nothing the set is widened by the route's
//! neighbours (the engine's second pass uses every loaded navmesh; the sim's "loaded" is what the route pulled in plus one ring).
//! docs/re/AI.md 7.3.2. One world at a time: load doors between worlds and interiors are `route.rs`'s business.
use super::cost::Req;
use super::infos;
use super::path::{find_path_with, resolve, Method, Outcome, Path};
use super::route::{door_chain_in, route_with, Route, LOCKED_DOOR_COST};
use super::probe::Probe;
use super::store::Store;
use std::collections::BTreeSet;

pub struct Region {
    pub store: Store,
}

#[derive(Debug)]
pub struct RegionPath {
    pub path: Path,
    /// the infos of the high-level route (start first); empty when start and goal are on one mesh or there is none
    pub route: Vec<u32>,
    /// meshes in the set the detailed search ran over
    pub meshes: usize,
    pub widened: bool,
}

pub(super) fn grid_of(p: [f32; 3]) -> (i16, i16) {
    ((p[0] / 4096.0).floor() as i32 as i16, (p[1] / 4096.0).floor() as i32 as i16)
}

/// How many mesh-link hops the fallback set reaches from the start and goal meshes.
const RINGS: u32 = 4;

impl Region {
    pub fn open(path: &std::path::Path, cache_meshes: usize) -> Result<Region, String> {
        Ok(Region { store: Store::open(path, cache_meshes)? })
    }

    /// The meshes a point of exterior `world` can be on.
    pub fn candidates(&self, world: u32, p: [f32; 3]) -> Vec<u32> {
        let (gx, gy) = grid_of(p);
        self.store.of_grid(world, gx, gy).to_vec()
    }

    /// `forms` and every mesh within `hops` mesh links of them (a link is a door-less edge to another navmesh).
    fn rings(&self, forms: &BTreeSet<u32>, hops: u32) -> BTreeSet<u32> {
        let mut all = forms.clone();
        let mut front: Vec<u32> = forms.iter().copied().collect();
        for _ in 0..hops {
            let mut next = Vec::new();
            for f in front {
                let Some(m) = self.store.mesh(f) else { continue };
                for l in &m.links {
                    if l.mesh != 0 && self.store.loc(l.mesh).is_some() && all.insert(l.mesh) {
                        next.push(l.mesh);
                    }
                }
            }
            front = next;
        }
        all
    }

    /// The engine's pass 1 (`FUN_14114F2B0`: "Triangle Search failed, will try to use more navmeshes"): every navmesh that is loaded. What is loaded is the cells
    /// round the player, `uGridsToLoad` (5) wide; for a request in the sim, the cells that hold the start and the goal and two rings round them (5 x 5 round each).
    fn loaded_round(&self, world: u32, from: [f32; 3], to: [f32; 3], ends: &[u32]) -> Vec<u32> {
        let ((sx, sy), (gx, gy)) = (grid_of(from), grid_of(to));
        let mut all: BTreeSet<u32> = ends.iter().copied().collect();
        for cx in sx.min(gx) - 2..=sx.max(gx) + 2 {
            for cy in sy.min(gy) - 2..=sy.max(gy) + 2 {
                all.extend(self.store.of_grid(world, cx, cy).iter().copied());
            }
        }
        all.into_iter().collect()
    }

    /// The candidate meshes of both ends, their set, and the (mesh, triangle) the resolver (`path::resolve`) puts the start and the goal on.
    fn ends_of(&self, world: u32, from: [f32; 3], to: [f32; 3]) -> (Vec<u32>, super::mesh::NavSet, Option<((u32, u16), (u32, u16))>) {
        let mut ends: BTreeSet<u32> = BTreeSet::new();
        ends.extend(self.candidates(world, from));
        ends.extend(self.candidates(world, to));
        let ends: Vec<u32> = ends.into_iter().collect();
        let set = self.store.set_of(&ends);
        let cands: Vec<usize> = (0..set.meshes.len()).collect();
        let on = resolve(&set, &cands, from).zip(resolve(&set, &cands, to)).map(|(s, g)| ((set.meshes[s.mesh].form, s.tri), (set.meshes[g.mesh].form, g.tri)));
        (ends, set, on)
    }

    /// The (mesh, triangle)s `find_path` starts and ends on for this trip: a point can be over several meshes (a house's roof deck over the ground), and which one
    /// the resolver picks decides whether there is a way.
    pub fn end_places(&self, world: u32, from: [f32; 3], to: [f32; 3]) -> Option<((u32, u16), (u32, u16))> {
        self.ends_of(world, from, to).2
    }

    /// The meshes the last pass searches: the second pass's and every one loaded round the trip.
    fn last_pass(&self, world: u32, from: [f32; 3], to: [f32; 3], ends: &[u32], second: &BTreeSet<u32>) -> BTreeSet<u32> {
        self.loaded_round(world, from, to, ends).into_iter().chain(second.iter().copied()).collect()
    }

    /// The meshes `find_path`'s last pass may use for a trip with a route of infos (`route`: `RegionPath::route`): a way that leaves them is one the search cannot find.
    pub fn may_use(&self, world: u32, from: [f32; 3], to: [f32; 3], route: &[u32]) -> BTreeSet<u32> {
        let (ends, _, _) = self.ends_of(world, from, to);
        let near = route.iter().filter_map(|f| self.store.infos.get(f)).flat_map(|i| i.a.iter().chain(&i.b));
        let second: BTreeSet<u32> = ends.iter().chain(route).chain(near).copied().collect();
        self.last_pass(world, from, to, &ends, &second)
    }

    pub fn find_path(&self, req: &Req, world: u32, from: [f32; 3], to: [f32; 3], probe: Option<&dyn Probe>) -> RegionPath {
        let fail = |meshes| RegionPath { path: Path { outcome: Outcome::Failed, method: Method::TriangleCentres, nodes: Vec::new(), expanded: 0 }, route: Vec::new(), meshes, widened: false };
        let (ends, set0, on) = self.ends_of(world, from, to);
        let cand0: Vec<usize> = (0..set0.meshes.len()).collect();
        let Some(((sf, _), (gf, _))) = on else { return fail(set0.meshes.len()) };
        if sf == gf {
            let path = find_path_with(&set0, req, &cand0, from, to, probe);
            if path.outcome == Outcome::Success {
                return RegionPath { path, route: Vec::new(), meshes: set0.meshes.len(), widened: false };
            }
            // one mesh and no way across it: the later passes allow more of the loaded navmeshes (the way round may go through the neighbours)
            let more = self.loaded_round(world, from, to, &ends);
            let (path2, n2) = {
                let set = self.store.set_of(&more);
                let cands: Vec<usize> = ends.iter().filter_map(|f| set.index(*f)).collect();
                (find_path_with(&set, req, &cands, from, to, probe), set.meshes.len())
            };
            return if path2.outcome == Outcome::Success { RegionPath { path: path2, route: Vec::new(), meshes: n2, widened: true } } else { RegionPath { path, route: Vec::new(), meshes: set0.meshes.len(), widened: true } };
        }
        // A mesh without a NAVI info (505 of 15,966), or infos the graph does not connect: the engine has no virtual route to draw on;
        // the sim takes the meshes the start and goal reach by mesh links within `RINGS` hops instead.
        let route = infos::route_in(&self.store.infos, sf, from, gf, to, true);
        let mut forms: BTreeSet<u32> = route.iter().flatten().copied().collect();
        forms.extend(ends.iter().copied());
        if route.is_none() {
            forms = self.rings(&forms, RINGS);
        }
        let route = route.unwrap_or_default();
        let run = |forms: &BTreeSet<u32>| {
            let v: Vec<u32> = forms.iter().copied().collect();
            let set = self.store.set_of(&v);
            let cands: Vec<usize> = ends.iter().filter_map(|f| set.index(*f)).collect();
            (find_path_with(&set, req, &cands, from, to, probe), set.meshes.len())
        };
        let (path, n) = run(&forms);
        // (pass 0 of `FUN_14114F2B0`: only the route's navmeshes. A search that did not reach the goal - Incomplete as well as Failed - is "Triangle Search failed, will
        // try to use more navmeshes": the next pass allows more, and the best partial path is kept only if the last pass has none better)
        if path.outcome == Outcome::Success {
            return RegionPath { path, route, meshes: n, widened: false };
        }
        let first = (path, n);
        for f in route.iter() {
            if let Some(i) = self.store.infos.get(f) {
                forms.extend(i.a.iter().chain(&i.b).copied());
            }
        }
        if route.is_empty() {
            forms = self.rings(&forms, RINGS * 2);
        }
        let (path, n) = run(&forms);
        if path.outcome == Outcome::Success {
            return RegionPath { path, route, meshes: n, widened: true };
        }
        let second = (path, n);
        let all = self.last_pass(world, from, to, &ends, &forms);
        let (path, n) = run(&all);
        if path.outcome == Outcome::Success {
            return RegionPath { path, route, meshes: n, widened: true };
        }
        // none reached the goal: the pass that got furthest (a Failed one has no nodes; an Incomplete one's last node is the best by heuristic)
        let best = [first, second, (path, n)].into_iter().max_by_key(|(p, _)| (p.outcome == Outcome::Incomplete) as u8 + p.nodes.len().min(1) as u8).unwrap();
        RegionPath { path: best.0, route, meshes: best.1, widened: true }
    }
}

impl Region {
    /// A trip across spaces (an interior, a worldspace's exterior, another interior ...): `route.rs`'s door chain over the store's load
    /// doors, and in each space a streamed path (exteriors through the info route, interiors over their cell's meshes).
    pub fn route(&self, req: &Req, from: (u32, [f32; 3]), to: (u32, [f32; 3]), locked: &dyn Fn(u32) -> bool, probe: Option<&dyn Probe>) -> Option<Route> {
        self.route_probed(req, from, to, locked, &|_| probe)
    }

    /// `route` with a collision probe per space: `probe_of(space)` is the close-point search's world for the leg in that space (a route
    /// across a worldspace and an interior has a different collision world in each).
    pub fn route_probed<'p>(&self, req: &Req, from: (u32, [f32; 3]), to: (u32, [f32; 3]), locked: &dyn Fn(u32) -> bool, probe_of: &dyn Fn(u32) -> Option<&'p dyn Probe>) -> Option<Route> {
        let chain = if from.0 == to.0 {
            Vec::new()
        } else {
            // the engine's order (`FUN_140485BF0`): the search over the infos with the load-door branch, then TeleportDoorSearch if that found nothing
            match self.door_chain_by_infos(from, to, locked) {
                Some(c) => c,
                None => door_chain_in(&self.store.doors, from.0, from.1, to.0, locked)?,
            }
        };
        route_with(&self.store.doors, chain, from, to, &mut |space, pos, goal, door| {
            let probe = probe_of(space);
            let go = |goal: [f32; 3]| match super::sknav::world_of(&self.store.worlds, space) {
                Some(world) => self.find_path(req, world, pos, goal, probe).path,
                None => {
                    let forms = self.store.of_cell(space).to_vec();
                    let set = self.store.set_of(&forms);
                    let cands: Vec<usize> = (0..set.meshes.len()).collect();
                    find_path_with(&set, req, &cands, pos, goal, probe)
                }
            };
            let path = go(goal);
            // a door's own position is often off the navmesh (a gate's arch, a step up): the data says which triangle it stands on
            match (path.outcome == Outcome::Failed, door.and_then(|d| self.door_spot(d))) {
                (true, Some(spot)) => go(spot),
                _ => path,
            }
        })
    }
}

impl Region {
    /// The info a point of `space` is on: the mesh `resolve` picks among the space's candidates (the engine's location resolver, `FUN_141102C20`).
    fn info_at(&self, space: u32, p: [f32; 3]) -> Option<u32> {
        let forms: Vec<u32> = match super::sknav::world_of(&self.store.worlds, space) {
            Some(world) => self.candidates(world, p),
            None => self.store.of_cell(space).to_vec(),
        };
        let set = self.store.set_of(&forms);
        let cands: Vec<usize> = (0..set.meshes.len()).collect();
        let at = resolve(&set, &cands, p)?;
        let form = set.meshes[at.mesh].form;
        self.store.infos.contains_key(&form).then_some(form)
    }

    /// The doors of the engine's info search from `from` to `to` (different spaces): `infos::route_hops` with the load-door branch.
    pub fn door_chain_by_infos(&self, from: (u32, [f32; 3]), to: (u32, [f32; 3]), locked: &dyn Fn(u32) -> bool) -> Option<Vec<u32>> {
        let (s, g) = (self.info_at(from.0, from.1)?, self.info_at(to.0, to.1)?);
        let dest = |d: &super::sknav::LoadDoor| self.info_at(d.dest_cell, d.dest_pos);
        let penalty = |d: u32| if locked(d) { LOCKED_DOOR_COST } else { 0.0 };
        let near = |d: &super::sknav::LoadDoor| self.door_spot(d.door).unwrap_or(d.pos);
        let ctx = infos::DoorCtx { doors: &self.store.doors, dest_info: &dest, near: &near, penalty: &penalty };
        let hops = infos::route_hops(&self.store.infos, Some(&ctx), s, from.1, g, to.1, false)?;
        Some(hops.into_iter().filter_map(|(_, via)| via).collect())
    }

    /// Where a load door stands on the navmesh: the centroid of its door triangle (the mesh's door list), if the NAVI info says which
    /// mesh holds it.
    pub fn door_spot(&self, door: u32) -> Option<[f32; 3]> {
        let (form, _) = self.store.infos.iter().find(|(_, i)| i.doors.contains(&door))?;
        let m = self.store.mesh(*form)?;
        let t = m.doors.iter().find(|d| d.door == door)?;
        Some(m.centroid(t.tri))
    }
}
