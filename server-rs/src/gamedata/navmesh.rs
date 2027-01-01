//! Navmeshes (NAVM/NVNM): the walkable surface the game's AI paths over, read from the operator's
//! plugins into the server's cache (navmesh.bin), so the server can place players where a script moves
//! "the player": on the walkable surface, clear of walls, and reachable from the spot the script chose
//! by walking (not just in a straight line through a wall). Layout from the public format notes
//! (UESP "NVNM Field"); the cross-cell link stride (10 or 11 bytes) is detected per record.

use super::esm::{f32_at, i16_at, subrecords, u16_at, u32_at, Plugin};
use std::collections::{BTreeMap, BinaryHeap, HashMap};
use std::path::Path;

#[derive(Clone, Copy, Debug, Default)]
pub struct Tri {
    pub v: [u16; 3],
    pub edge: [i16; 3], // neighbour across v0-v1, v1-v2, v2-v0 (-1: none); a link index if `flags` bit k
    pub flags: u16,
}

#[derive(Clone, Debug, Default)]
pub struct Mesh {
    pub form: u32,
    pub world: u32,       // 0: interior
    pub cell: u32,        // interior: the cell
    pub grid: (i16, i16), // exterior: the cell grid (x, y)
    pub verts: Vec<[f32; 3]>,
    pub tris: Vec<Tri>,
    pub links: Vec<(u32, i16)>, // (navmesh, triangle) in another cell
}

/// Parses one NVNM subrecord. `rid` maps a plugin-local form id to its runtime id.
fn parse(d: &[u8], rid: &dyn Fn(u32) -> u32) -> Option<Mesh> {
    let need = |o: usize, n: usize| (o + n <= d.len()).then_some(());
    need(0, 16)?;
    let mut m = Mesh { world: rid(u32_at(d, 8)), ..Default::default() };
    if m.world != 0 {
        m.grid = (i16_at(d, 14), i16_at(d, 12)); // stored y then x
    } else {
        m.cell = rid(u32_at(d, 12));
    }
    let mut o = 16;
    let nv = u32_at(d, o) as usize;
    o += 4;
    need(o, nv * 12)?;
    m.verts = (0..nv).map(|k| [f32_at(d, o + k * 12), f32_at(d, o + k * 12 + 4), f32_at(d, o + k * 12 + 8)]).collect();
    o += nv * 12;
    need(o, 4)?;
    let nt = u32_at(d, o) as usize;
    o += 4;
    need(o, nt * 16)?;
    for k in 0..nt {
        let b = o + k * 16;
        let t = Tri {
            v: [u16_at(d, b), u16_at(d, b + 2), u16_at(d, b + 4)],
            edge: [i16_at(d, b + 6), i16_at(d, b + 8), i16_at(d, b + 10)],
            flags: u16_at(d, b + 12),
        };
        if t.v.iter().any(|&v| v as usize >= nv) {
            return None;
        }
        m.tris.push(t);
    }
    o += nt * 16;
    need(o, 4)?;
    let nl = u32_at(d, o) as usize;
    o += 4;
    // Each link: type (u32), navmesh (form), triangle (i16), and in later versions an edge index (u8).
    // Pick the stride whose entries all look like links (a navmesh form, a sane triangle).
    let valid = |stride: usize| {
        (o + nl * stride <= d.len()) && (0..nl).all(|k| i16_at(d, o + k * stride + 8) >= 0 && u32_at(d, o + k * stride + 4) != 0)
    };
    let stride = if nl == 0 || valid(11) && !valid(10) { 11 } else if valid(10) { 10 } else { 11 };
    for k in 0..nl {
        let b = o + k * stride;
        if b + 10 > d.len() {
            break;
        }
        m.links.push((rid(u32_at(d, b + 4)), i16_at(d, b + 8)));
    }
    Some(m)
}

/// Every navmesh in the load order (later plugins' overrides replace earlier ones).
pub fn extract(data_dir: &Path, order: &[String]) -> Result<BTreeMap<u32, Mesh>, String> {
    let mut out = BTreeMap::new();
    for name in order {
        let path = data_dir.join(name);
        if !path.exists() {
            continue;
        }
        let pl = Plugin::open(&path, order).map_err(|e| format!("{name}: {e}"))?;
        pl.walk(&mut |r| {
            if &r.typ != b"NAVM" {
                return;
            }
            let form = pl.runtime_id(r.fid);
            if let Some((_, d)) = subrecords(&r.data).into_iter().find(|(t, _)| t == b"NVNM") {
                if let Some(mut m) = parse(d, &|f| pl.runtime_id(f)) {
                    m.form = form;
                    if m.world == 0 && m.cell == 0 {
                        m.cell = r.cell;
                    }
                    out.insert(form, m);
                }
            }
        })?;
    }
    Ok(out)
}

const MAGIC: &[u8; 4] = b"SKNV";

pub fn write(meshes: &BTreeMap<u32, Mesh>) -> Vec<u8> {
    let mut b = Vec::new();
    b.extend_from_slice(MAGIC);
    b.extend_from_slice(&(meshes.len() as u32).to_le_bytes());
    for m in meshes.values() {
        for v in [m.form, m.world, m.cell, m.grid.0 as u16 as u32 | (m.grid.1 as u16 as u32) << 16, m.verts.len() as u32, m.tris.len() as u32, m.links.len() as u32] {
            b.extend_from_slice(&v.to_le_bytes());
        }
        for v in &m.verts {
            for c in v {
                b.extend_from_slice(&c.to_le_bytes());
            }
        }
        for t in &m.tris {
            for v in t.v {
                b.extend_from_slice(&v.to_le_bytes());
            }
            for e in t.edge {
                b.extend_from_slice(&e.to_le_bytes());
            }
            b.extend_from_slice(&t.flags.to_le_bytes());
        }
        for (f, t) in &m.links {
            b.extend_from_slice(&f.to_le_bytes());
            b.extend_from_slice(&t.to_le_bytes());
        }
    }
    b
}

/// The navmesh's water triangles.
pub const WATER: u16 = 0x200;

/// The navmeshes of a game, indexed for placement.
#[derive(Default)]
pub struct Navmeshes {
    pub meshes: Vec<Mesh>,
    by_form: HashMap<u32, usize>,
    by_cell: HashMap<u32, Vec<usize>>,             // interiors
    by_grid: HashMap<(u32, i16, i16), Vec<usize>>, // exteriors
    /// (r990, SK_ROUTE_PIECES) which triangles are joined at all (`Pieces`); worked out as the cache is read
    pieces: std::sync::OnceLock<Pieces>,
}

/// (r990) The navmesh's pieces: two triangles of different pieces have no way between them, over any ground (`any`) or over dry ground
/// alone (`dry`). A step that goes one way only joins its two triangles here, so a piece never says "no way" where there is one.
struct Pieces {
    first: Vec<u32>,
    any: Vec<u32>,
    dry: Vec<u32>,
}

/// (r990, 12-24, `SK_ROUTE_PIECES`) default on; 0: a grid route between two places nothing joins searches everything its start is joined to (up
/// to its 4000 triangles) before it says there is none, as before. The answer is the same none. Origin: r990's counted census of Act 1's
/// passes (out/reports/r990/NOTES.md).
pub fn route_pieces_on() -> bool {
    static ENV: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    ROUTE_PIECES_SET.get().unwrap_or_else(|| *ENV.get_or_init(|| std::env::var("SK_ROUTE_PIECES").map_or(true, |v| v != "0")))
}
thread_local! {
    static ROUTE_PIECES_SET: std::cell::Cell<Option<bool>> = const { std::cell::Cell::new(None) };
}
/// (r990) Tests: `SK_ROUTE_PIECES` for this thread alone (None: the environment's).
pub fn set_route_pieces(v: Option<bool>) {
    ROUTE_PIECES_SET.set(v);
}

/// (r995, 12-24, `SK_ROUTE_ONE_SEARCH`) default on; 0: every route asked from one place is its own search, as before. A walker's way over the
/// ground asks up to twelve routes for each point of its line from the place it has got to; in Helgen's town the first point has no way within
/// a search's 4000 triangles, nor has any after it, and each of 553 routes looked at 4000 to say so (`RoutesFrom`). The answers are the same.
pub fn route_one_search_on() -> bool {
    static ENV: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    ROUTE_ONE_SEARCH_SET.get().unwrap_or_else(|| *ENV.get_or_init(|| std::env::var("SK_ROUTE_ONE_SEARCH").map_or(true, |v| v != "0"))) // (r995, 12-24) default on; 0: off
}
/// (r995) Tests: `SK_ROUTE_ONE_SEARCH` for this thread alone (None: the environment's).
pub fn set_route_one_search(v: Option<bool>) {
    ROUTE_ONE_SEARCH_SET.set(v);
}

/// (bench tick-cost, 12-23, `SK_GROUND_OFF_MESH`) default on; 0: a walker's way over the ground asks for every point on its line, as before.
/// A walker's way over the ground (storyactors.rs `over_ground`, r977) asks, for each point a grid cell on, up to twelve routes from where
/// its way has got to. From a place that is on no navmesh triangle every one of them is "none" before any search (`route_by` finds no
/// start), and the place cannot change, so the points between are not asked for: the same way, found without the asking. Origin: the
/// test bench's pass-cost table of legs 00-06 (.agent/out/tick-cost.md): 8,362 of leg 06's 9,639 route requests were of this kind (Delphine
/// 00013485's walk to Kynesgrove, planned 41 times). No rule of the engine's and no stand-in: the same answers.
pub fn ground_off_mesh_on() -> bool {
    static ENV: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    GROUND_OFF_MESH_SET.get().unwrap_or_else(|| *ENV.get_or_init(|| std::env::var("SK_GROUND_OFF_MESH").map_or(true, |v| v != "0")))
}
thread_local! {
    static GROUND_OFF_MESH_SET: std::cell::Cell<Option<bool>> = const { std::cell::Cell::new(None) };
    static ROUTE_ONE_SEARCH_SET: std::cell::Cell<Option<bool>> = const { std::cell::Cell::new(None) };
    /// (routes asked, triangles their searches looked at) on this thread: counted work, for the tests
    static ROUTE_WORK: std::cell::Cell<(u64, u64)> = const { std::cell::Cell::new((0, 0)) };
}
/// (bench tick-cost) Tests: `SK_GROUND_OFF_MESH` for this thread alone (None: the environment's).
pub fn set_ground_off_mesh(v: Option<bool>) {
    GROUND_OFF_MESH_SET.set(v);
}
/// (bench tick-cost) This thread's counted route work so far: (routes asked of `route` and its kin, triangles their searches looked at).
pub fn route_work_here() -> (u64, u64) {
    ROUTE_WORK.get()
}

impl Navmeshes {
    pub fn read(b: &[u8]) -> Result<Navmeshes, String> {
        if b.len() < 8 || &b[..4] != MAGIC {
            return Err("not a navmesh cache".into());
        }
        let n = u32_at(b, 4) as usize;
        let mut o = 8;
        let mut nm = Navmeshes::default();
        let short = || "truncated navmesh cache".to_string();
        for _ in 0..n {
            if o + 28 > b.len() {
                return Err(short());
            }
            let h: Vec<u32> = (0..7).map(|k| u32_at(b, o + k * 4)).collect();
            o += 28;
            let (nv, nt, nl) = (h[4] as usize, h[5] as usize, h[6] as usize);
            if o + nv * 12 + nt * 14 + nl * 6 > b.len() {
                return Err(short());
            }
            let mut m = Mesh { form: h[0], world: h[1], cell: h[2], grid: (h[3] as u16 as i16, (h[3] >> 16) as u16 as i16), ..Default::default() };
            m.verts = (0..nv).map(|k| [f32_at(b, o + k * 12), f32_at(b, o + k * 12 + 4), f32_at(b, o + k * 12 + 8)]).collect();
            o += nv * 12;
            m.tris = (0..nt)
                .map(|k| {
                    let p = o + k * 14;
                    Tri { v: [u16_at(b, p), u16_at(b, p + 2), u16_at(b, p + 4)], edge: [i16_at(b, p + 6), i16_at(b, p + 8), i16_at(b, p + 10)], flags: u16_at(b, p + 12) }
                })
                .collect();
            o += nt * 14;
            m.links = (0..nl).map(|k| (u32_at(b, o + k * 6), i16_at(b, o + k * 6 + 4))).collect();
            o += nl * 6;
            nm.add(m);
        }
        if route_pieces_on() {
            nm.pieces(); // (r990: here, as the server starts, never in a tick)
        }
        Ok(nm)
    }

    pub fn add(&mut self, m: Mesh) {
        let k = self.meshes.len();
        self.by_form.insert(m.form, k);
        if m.world == 0 {
            self.by_cell.entry(m.cell).or_default().push(k);
        } else {
            self.by_grid.entry((m.world, m.grid.0, m.grid.1)).or_default().push(k);
        }
        self.meshes.push(m);
    }

    fn tri_points(&self, mesh: usize, tri: usize) -> [[f32; 3]; 3] {
        let m = &self.meshes[mesh];
        let t = &m.tris[tri];
        [m.verts[t.v[0] as usize], m.verts[t.v[1] as usize], m.verts[t.v[2] as usize]]
    }

    /// The triangle under a point: its xy inside the triangle and its height closest to the point's
    /// (within `max_dz`). `world` 0 = interior `cell`; otherwise the exterior cells around the point.
    pub fn locate(&self, world: u32, cell: u32, p: [f32; 3], max_dz: f32) -> Option<(usize, usize, f32)> {
        let candidates: Vec<usize> = if world == 0 {
            self.by_cell.get(&cell).cloned().unwrap_or_default()
        } else {
            let (gx, gy) = ((p[0] / 4096.0).floor() as i16, (p[1] / 4096.0).floor() as i16);
            let mut v = Vec::new();
            for dx in -1..=1 {
                for dy in -1..=1 {
                    v.extend(self.by_grid.get(&(world, gx + dx, gy + dy)).into_iter().flatten().copied());
                }
            }
            v
        };
        let mut best: Option<(usize, usize, f32)> = None;
        for mi in candidates {
            for ti in 0..self.meshes[mi].tris.len() {
                let q = self.tri_points(mi, ti);
                if let Some(z) = height_at(&q, p[0], p[1]) {
                    let dz = (z - p[2]).abs();
                    if dz <= max_dz && best.is_none_or(|b| dz < (b.2 - p[2]).abs()) {
                        best = Some((mi, ti, z));
                    }
                }
            }
        }
        best
    }

    /// (r1158) The nearest place on the navmesh to `p`, at most `reach` from it (3D, the triangles' closest points), pulled a tenth toward its
    /// triangle's middle as the engine pulls its own (docs/re/AI.md 7.2). For a place on no triangle: a seat, a marker behind a table.
    pub fn nearest_place(&self, world: u32, cell: u32, p: [f32; 3], reach: f32) -> Option<[f32; 3]> {
        let d2 = |a: [f32; 3]| (a[0] - p[0]).powi(2) + (a[1] - p[1]).powi(2) + (a[2] - p[2]).powi(2);
        // (outdoors a triangle's middle may be further off than its edge: the middles within 2,048, then the edges)
        self.triangles_near(world, cell, p, 2048.0)
            .into_iter()
            .map(|(m, t, c)| (closest_on(&self.tri_points(m, t), p), c))
            .min_by(|a, b| d2(a.0).total_cmp(&d2(b.0)))
            .filter(|(q, _)| d2(*q) <= reach * reach)
            .map(|(q, c)| std::array::from_fn(|k| q[k] + (c[k] - q[k]) * 0.1))
    }

    /// Neighbours of a triangle: across its edges, inside the mesh or through a link to another cell's.
    fn neighbours(&self, mi: usize, ti: usize) -> Vec<(usize, usize)> {
        let m = &self.meshes[mi];
        let t = &m.tris[ti];
        let mut out = Vec::new();
        for k in 0..3 {
            let e = t.edge[k];
            if e < 0 {
                continue;
            }
            if t.flags & (1 << k) != 0 {
                if let Some(&(f, lt)) = m.links.get(e as usize) {
                    if let Some(&om) = self.by_form.get(&f) {
                        if lt >= 0 && (lt as usize) < self.meshes[om].tris.len() {
                            out.push((om, lt as usize));
                        }
                    }
                }
            } else if (e as usize) < m.tris.len() {
                out.push((mi, e as usize));
            }
        }
        out
    }

    /// Edges with nothing across them (walls, ledges) of a triangle.
    fn walls(&self, mi: usize, ti: usize) -> Vec<([f32; 3], [f32; 3])> {
        let q = self.tri_points(mi, ti);
        let t = &self.meshes[mi].tris[ti];
        (0..3).filter(|&k| t.edge[k] < 0).map(|k| (q[k], q[(k + 1) % 3])).collect()
    }

    /// Where `count` players stand when a script moves "the player" to `at`: the first on the spot, the
    /// rest around it, each on the walkable surface, at least `clearance` from any wall edge and `spacing`
    /// from one another, and reachable from the spot by walking a path at most `detour` times the straight
    /// line (so never through or behind a wall). Ideal spots are a ring of `radius`; a spot that fails moves
    /// to the closest one that passes. None when the spot has no navmesh (the caller keeps the marker).
    #[allow(clippy::too_many_arguments)]
    pub fn spread(&self, world: u32, cell: u32, at: [f32; 3], count: usize, radius: f32, spacing: f32, clearance: f32, detour: f32) -> Option<Vec<[f32; 3]>> {
        let (m0, t0, z0) = self.locate(world, cell, at, 200.0)?;
        let start = [at[0], at[1], z0];
        // Walking distance to every triangle near the spot (Dijkstra over triangle centroids).
        let reach = 2.5 * radius + 3.0 * spacing;
        // (round 468, one clock: a BTreeMap, so the candidates below come in triangle order and `min_by`'s tie keeps the same one every run)
        let mut dist: BTreeMap<(usize, usize), f32> = BTreeMap::new();
        let mut heap = BinaryHeap::new();
        dist.insert((m0, t0), 0.0);
        heap.push(Node(0.0, m0, t0, start));
        while let Some(Node(d, mi, ti, p)) = heap.pop() {
            if d > dist.get(&(mi, ti)).copied().unwrap_or(f32::MAX) || d > reach * detour {
                continue;
            }
            for (nm, nt) in self.neighbours(mi, ti) {
                let c = centroid(&self.tri_points(nm, nt));
                let nd = d + dist3(p, c);
                if nd < dist.get(&(nm, nt)).copied().unwrap_or(f32::MAX) {
                    dist.insert((nm, nt), nd);
                    heap.push(Node(nd, nm, nt, c));
                }
            }
        }
        // Candidate spots: a grid over the reached triangles, each with its walking distance.
        let mut candidates: Vec<([f32; 3], f32)> = Vec::new();
        let walls: Vec<([f32; 3], [f32; 3])> = dist.keys().flat_map(|&(mi, ti)| self.walls(mi, ti)).collect();
        for (&(mi, ti), &d) in &dist {
            let q = self.tri_points(mi, ti);
            let (lo_x, hi_x) = (q.iter().map(|v| v[0]).fold(f32::MAX, f32::min), q.iter().map(|v| v[0]).fold(f32::MIN, f32::max));
            let (lo_y, hi_y) = (q.iter().map(|v| v[1]).fold(f32::MAX, f32::min), q.iter().map(|v| v[1]).fold(f32::MIN, f32::max));
            let step = 10.0;
            let mut y = (lo_y / step).ceil() * step;
            while y <= hi_y {
                let mut x = (lo_x / step).ceil() * step;
                while x <= hi_x {
                    if let Some(z) = height_at(&q, x, y) {
                        let p = [x, y, z];
                        let walk = d + dist3(centroid(&q), p);
                        let straight = dist3(start, p);
                        let clear = walls.iter().map(|(a, b)| seg_dist_xy(p, *a, *b)).fold(f32::MAX, f32::min);
                        if clear >= clearance && walk <= detour * straight + spacing {
                            candidates.push((p, walk));
                        }
                    }
                    x += step;
                }
                y += step;
            }
        }
        let mut placed = vec![start];
        for k in 1..count {
            let a = std::f32::consts::TAU * (k - 1) as f32 / (count - 1).max(1) as f32;
            let ideal = [start[0] + radius * a.cos(), start[1] + radius * a.sin(), start[2]];
            let pick = candidates
                .iter()
                .filter(|(p, _)| placed.iter().all(|q| dist3(*p, *q) >= spacing))
                .min_by(|x, y| dist3(x.0, ideal).total_cmp(&dist3(y.0, ideal)));
            placed.push(pick.map_or(start, |c| c.0)); // nowhere valid left: the spot itself
        }
        Some(placed)
    }

    /// Whether any navmesh covers `p`'s place: the interior `cell` has one, or the exterior cell under `p` does (mq-run round 110: a
    /// respawn beside a mate validates its spot only where the server has the ground's data).
    pub fn covers(&self, world: u32, cell: u32, p: [f32; 3]) -> bool {
        if world == 0 {
            self.by_cell.get(&cell).is_some_and(|v| !v.is_empty())
        } else {
            let (gx, gy) = ((p[0] / 4096.0).floor() as i16, (p[1] / 4096.0).floor() as i16);
            self.by_grid.get(&(world, gx, gy)).is_some_and(|v| !v.is_empty())
        }
    }

    /// How far (in xy) the navmesh walks on from `p`: the farthest triangle centre reached over shared edges and cell links, stopped
    /// once it reaches `cap` or has visited `max_nodes` triangles; 0 with no navmesh under `p`. A scrap of mesh on a rock or a roof
    /// (an island a body could stand on and never leave) walks a few hundred at most (mq-run round 145: party travel's landing spot).
    pub fn island_extent(&self, world: u32, cell: u32, p: [f32; 3], cap: f32, max_nodes: usize) -> f32 {
        let Some((m0, t0, _)) = self.locate(world, cell, p, 200.0) else { return 0.0 };
        let mut seen = std::collections::HashSet::from([(m0, t0)]);
        let mut todo = std::collections::VecDeque::from([(m0, t0)]);
        let mut far = 0.0f32;
        while let Some((mi, ti)) = todo.pop_front() {
            let c = centroid(&self.tri_points(mi, ti));
            far = far.max(((c[0] - p[0]).powi(2) + (c[1] - p[1]).powi(2)).sqrt());
            if far >= cap || seen.len() >= max_nodes {
                break;
            }
            for n in self.neighbours(mi, ti) {
                if seen.insert(n) {
                    todo.push_back(n);
                }
            }
        }
        far
    }

    /// (r761) Whether a body at `from` can walk to `to` over the navmesh (shared edges and the cells' links, as `route`; no off-mesh
    /// jump or drop): Some(true) `to`'s triangle was reached; Some(false) every triangle walkable from `from`'s (its island) was visited
    /// and `to`'s is not one of them: no walking way exists; None: not known (no navmesh within `max_dz` under an end, or the island
    /// is larger than `max_nodes` triangles). A breadth-first walk, no distances: the answer is the same every run.
    pub fn walkable_to(&self, world: u32, cell: u32, from: [f32; 3], to: [f32; 3], max_dz: f32, max_nodes: usize) -> Option<bool> {
        let (m0, t0, _) = self.locate(world, cell, from, max_dz)?;
        let (m1, t1, _) = self.locate(world, cell, to, max_dz)?;
        if (m0, t0) == (m1, t1) {
            return Some(true);
        }
        let mut seen = std::collections::HashSet::from([(m0, t0)]);
        let mut todo = std::collections::VecDeque::from([(m0, t0)]);
        while let Some((mi, ti)) = todo.pop_front() {
            for n in self.neighbours(mi, ti) {
                if n == (m1, t1) {
                    return Some(true);
                }
                if seen.insert(n) {
                    if seen.len() > max_nodes {
                        return None;
                    }
                    todo.push_back(n);
                }
            }
        }
        Some(false)
    }

    /// A triangle's flags (NVNM: 0x200 water, xEdit's TES5 triangle flags).
    pub fn tri_flags(&self, mesh: usize, tri: usize) -> u16 {
        self.meshes[mesh].tris[tri].flags
    }

    /// How far `p` is (in xy) from the nearest navmesh edge with nothing across it (a wall or a ledge) within `radius`; `radius` when
    /// none is nearer. Only edges whose height is within 200 of `p`'s count (another floor's edges are not this one's).
    pub fn edge_clearance(&self, world: u32, cell: u32, p: [f32; 3], radius: f32) -> f32 {
        let mut best = radius;
        for (mi, ti, c) in self.triangles_near(world, cell, p, radius + 400.0) {
            if (c[2] - p[2]).abs() > 200.0 || ((c[0] - p[0]).powi(2) + (c[1] - p[1]).powi(2)).sqrt() > radius + 400.0 {
                continue;
            }
            for (a, b) in self.walls(mi, ti) {
                best = best.min(seg_dist_xy(p, a, b));
            }
        }
        best
    }

    /// Triangles to walk to near a point: their centroids, for picking goals (exterior: the cells
    /// within `radius`; interior: the whole cell).
    pub fn triangles_near(&self, world: u32, cell: u32, at: [f32; 3], radius: f32) -> Vec<(usize, usize, [f32; 3])> {
        let meshes: Vec<usize> = if world == 0 {
            self.by_cell.get(&cell).cloned().unwrap_or_default()
        } else {
            let r = (radius / 4096.0).ceil() as i16;
            let (gx, gy) = ((at[0] / 4096.0).floor() as i16, (at[1] / 4096.0).floor() as i16);
            let mut v = Vec::new();
            for dx in -r..=r {
                for dy in -r..=r {
                    v.extend(self.by_grid.get(&(world, gx + dx, gy + dy)).into_iter().flatten().copied());
                }
            }
            v
        };
        let mut out = Vec::new();
        for mi in meshes {
            for ti in 0..self.meshes[mi].tris.len() {
                let c = centroid(&self.tri_points(mi, ti));
                if world == 0 || ((c[0] - at[0]).powi(2) + (c[1] - at[1]).powi(2)).sqrt() <= radius {
                    out.push((mi, ti, c));
                }
            }
        }
        out
    }

    /// A walking route from `from` to `to` over the navmesh (A* over triangles, then the funnel: the
    /// shortest line through the triangles' shared edges), densified every `step` units with the ground's
    /// height, so a body following it stays on the walkable surface. None when either end has no navmesh
    /// under it, or they aren't connected within `max_nodes` triangles. No off-mesh jumps or drops (the
    /// game's AI doesn't take those either).
    pub fn route(&self, world: u32, cell: u32, from: [f32; 3], to: [f32; 3], step: f32, max_nodes: usize) -> Option<Vec<[f32; 3]>> {
        self.route_preferring(world, cell, from, to, step, max_nodes, None)
    }

    /// `route` with the engine's preferred-triangle cost (r860; docs/re/AI.md 7.2, sk-sim nav/cost.rs): with `prefer` = Some(mask), a
    /// step into a triangle with a flag of `mask` costs `PREFERRED_TRIANGLE_MULTIPLIER` (0.01) of its length, any other step its whole
    /// length, and the heuristic is weighted by the same 0.01 (the engine's search constructor copies the multiplier in as its weight:
    /// near Dijkstra). The engine's default request prefers 0x40, the triangles its roads are made of. None: `route`'s plain distance.
    #[allow(clippy::too_many_arguments)]
    pub fn route_preferring(&self, world: u32, cell: u32, from: [f32; 3], to: [f32; 3], step: f32, max_nodes: usize, prefer: Option<u16>) -> Option<Vec<[f32; 3]>> {
        self.route_by(world, cell, from, to, step, max_nodes, prefer, 0, None)
    }

    /// (r977) `route` over dry ground alone: it enters no water triangle (0x200), as the engine's search for an actor whose race does not
    /// swim (docs/re/AI.md 7.2, sk-sim nav/cost.rs `Req::flags`: a Nord's request).
    pub fn route_dry(&self, world: u32, from: [f32; 3], to: [f32; 3], step: f32, max_nodes: usize) -> Option<Vec<[f32; 3]>> {
        self.route_by(world, 0, from, to, step, max_nodes, None, WATER, None)
    }

    #[allow(clippy::too_many_arguments)]
    fn route_by(&self, world: u32, cell: u32, from: [f32; 3], to: [f32; 3], step: f32, max_nodes: usize, prefer: Option<u16>, avoid: u16, mut seen: Option<&mut Option<Seen>>) -> Option<Vec<[f32; 3]>> {
        let _w = sk_sim::worklog::span("grid route", || format!("{:08X}", sk_sim::worklog::actor())); // (bench tick-cost: a measure)
        ROUTE_WORK.set((ROUTE_WORK.get().0 + 1, ROUTE_WORK.get().1));
        let ends = {
            let _w = sk_sim::worklog::span("grid route ends", || format!("{:08X}", sk_sim::worklog::actor()));
            self.locate(world, cell, from, 200.0).and_then(|a| Some((a, self.locate(world, cell, to, 200.0)?)))
        };
        let ((m0, t0, z0), (m1, t1, z1)) = ends?;
        let (start, goal) = ([from[0], from[1], z0], [to[0], to[1], z1]);
        if route_pieces_on() && self.apart((m0, t0), (m1, t1), avoid) {
            return None;
        }
        if let Some(Some(s)) = seen.as_deref_mut() {
            if s.surely_none(self, (m1, t1), goal, max_nodes) {
                return None; // (r995, SK_ROUTE_ONE_SEARCH)
            }
        }
        let corridor = self.corridor((m0, t0), (m1, t1), start, goal, max_nodes, prefer, avoid, seen)?;
        // Portals: the shared edge between each pair of triangles, as (left, right) seen walking through.
        let mut portals: Vec<([f32; 3], [f32; 3])> = vec![(start, start)];
        for w in corridor.windows(2) {
            let (a, b) = (w[0], w[1]);
            let q = self.tri_points(a.0, a.1);
            let k = (0..3).find(|&k| self.across(a.0, a.1, k) == Some(b))?;
            let (p0, p1) = (q[k], q[(k + 1) % 3]);
            let c = centroid(&q);
            // p1 counter-clockwise of p0 seen from inside `a`: p1 is on the left
            if cross2(sub2(p0, c), sub2(p1, c)) > 0.0 {
                portals.push((p1, p0));
            } else {
                portals.push((p0, p1));
            }
        }
        portals.push((goal, goal));
        let corners = funnel(&portals);
        // Densify with the ground's height from the corridor's triangles (the funnel's straight lines
        // cross slopes; the corners alone would float over or sink into a hill).
        let tris: Vec<[[f32; 3]; 3]> = corridor.iter().map(|&(mi, ti)| self.tri_points(mi, ti)).collect();
        let mut out = vec![corners[0]];
        for w in corners.windows(2) {
            let (a, b) = (w[0], w[1]);
            let n = (dist3(a, b) / step).ceil().max(1.0) as usize;
            for i in 1..=n {
                let f = i as f32 / n as f32;
                let mut p = [a[0] + (b[0] - a[0]) * f, a[1] + (b[1] - a[1]) * f, a[2] + (b[2] - a[2]) * f];
                if i < n {
                    let ground = tris.iter().filter_map(|q| height_at(q, p[0], p[1])).min_by(|x, y| (x - p[2]).abs().total_cmp(&(y - p[2]).abs()));
                    if let Some(z) = ground {
                        p[2] = z;
                    }
                }
                out.push(p);
            }
        }
        Some(out)
    }

    /// The triangle across edge `k` (v[k] to v[k+1]) of a triangle, in this mesh or a linked one.
    fn across(&self, mi: usize, ti: usize, k: usize) -> Option<(usize, usize)> {
        let m = &self.meshes[mi];
        let t = &m.tris[ti];
        let e = t.edge[k];
        if e < 0 {
            return None;
        }
        if t.flags & (1 << k) != 0 {
            let &(f, lt) = m.links.get(e as usize)?;
            let &om = self.by_form.get(&f)?;
            (lt >= 0 && (lt as usize) < self.meshes[om].tris.len()).then_some((om, lt as usize))
        } else {
            ((e as usize) < m.tris.len()).then_some((mi, e as usize))
        }
    }

    fn pieces(&self) -> &Pieces {
        self.pieces.get_or_init(|| {
            fn root(p: &mut [u32], mut i: u32) -> u32 {
                while p[i as usize] != i {
                    p[i as usize] = p[p[i as usize] as usize];
                    i = p[i as usize];
                }
                i
            }
            let mut first = Vec::with_capacity(self.meshes.len());
            let mut n = 0u32;
            for m in &self.meshes {
                first.push(n);
                n += m.tris.len() as u32;
            }
            let mut any: Vec<u32> = (0..n).collect();
            let mut dry = any.clone();
            for (mi, m) in self.meshes.iter().enumerate() {
                for ti in 0..m.tris.len() {
                    let me = first[mi] + ti as u32;
                    for (nm, nt) in self.neighbours(mi, ti) {
                        let to = first[nm] + nt as u32;
                        let (a, b) = (root(&mut any, me), root(&mut any, to));
                        any[a.max(b) as usize] = a.min(b);
                        if (m.tris[ti].flags | self.meshes[nm].tris[nt].flags) & WATER == 0 {
                            let (a, b) = (root(&mut dry, me), root(&mut dry, to));
                            dry[a.max(b) as usize] = a.min(b);
                        }
                    }
                }
            }
            for i in 0..n {
                any[i as usize] = root(&mut any, i);
                dry[i as usize] = root(&mut dry, i);
            }
            Pieces { first, any, dry }
        })
    }

    /// (r990, SK_ROUTE_PIECES) Is there surely no way from `a` to `b` (entering no triangle of `avoid`)? False says nothing.
    fn apart(&self, a: (usize, usize), b: (usize, usize), avoid: u16) -> bool {
        let p = self.pieces();
        let at = |x: (usize, usize)| p.first[x.0] as usize + x.1;
        if a == b {
            return false;
        }
        if p.any[at(a)] != p.any[at(b)] {
            return true;
        }
        // (a search over dry ground may begin in the water, and leave it: only its goal must be dry)
        let wet = |x: (usize, usize)| self.meshes[x.0].tris[x.1].flags & WATER != 0;
        avoid & WATER != 0 && (wet(b) || !wet(a) && p.dry[at(a)] != p.dry[at(b)])
    }

    /// The triangles a route passes through, start to goal (A* over centroids). (r995) `seen`: what a search that found none saw is left there
    /// (the first such search's; a search with `prefer` leaves none).
    #[allow(clippy::too_many_arguments)]
    fn corridor(&self, a: (usize, usize), b: (usize, usize), start: [f32; 3], goal: [f32; 3], max_nodes: usize, prefer: Option<u16>, avoid: u16, seen: Option<&mut Option<Seen>>) -> Option<Vec<(usize, usize)>> {
        // (r860) the engine's cost table entry for its preferred triangles (a = 0.01 entering one, b = 1 otherwise, c = 1) and its
        // heuristic weight (the same 0.01); without `prefer`, plain distance and weight 1
        const PREFERRED: f32 = 0.01;
        let w = if prefer.is_some() { PREFERRED } else { 1.0 };
        let step_cost = |nm: usize, nt: usize, d: f32| match prefer {
            Some(mask) if self.meshes[nm].tris[nt].flags & mask != 0 => d * PREFERRED,
            _ => d,
        };
        let mut g: HashMap<(usize, usize), f32> = HashMap::new();
        let mut came: HashMap<(usize, usize), (usize, usize)> = HashMap::new();
        let mut heap = BinaryHeap::new();
        g.insert(a, 0.0);
        heap.push(Node(w * dist3(start, goal), a.0, a.1, start));
        let mut expanded = 0;
        // (r995) the triangles in the order they were first met, those whose neighbours were looked at, and the goal's own cost by its middle
        let keep = seen.filter(|s| s.is_none() && prefer.is_none());
        let (mut met, mut done, mut goal_g) = (vec![a], std::collections::HashSet::new(), f32::MAX);
        while let Some(Node(f, mi, ti, p)) = heap.pop() {
            if (mi, ti) == b {
                let mut path = vec![b];
                let mut cur = b;
                while let Some(&prev) = came.get(&cur) {
                    path.push(prev);
                    cur = prev;
                }
                path.reverse();
                return Some(path);
            }
            let d = g[&(mi, ti)];
            if f > d + w * dist3(p, goal) + 1e-3 {
                continue; // a stale entry
            }
            expanded += 1;
            ROUTE_WORK.set((ROUTE_WORK.get().0, ROUTE_WORK.get().1 + 1));
            sk_sim::worklog::work(1);
            if expanded > max_nodes {
                break;
            }
            if keep.is_some() {
                done.insert((mi, ti));
            }
            for (nm, nt) in self.neighbours(mi, ti) {
                if self.meshes[nm].tris[nt].flags & avoid != 0 {
                    continue;
                }
                let c = if (nm, nt) == b { goal } else { centroid(&self.tri_points(nm, nt)) };
                let nd = d + step_cost(nm, nt, dist3(p, c));
                if keep.is_some() {
                    if (nm, nt) == b {
                        goal_g = goal_g.min(d + dist3(p, centroid(&self.tri_points(nm, nt))));
                    }
                    if !g.contains_key(&(nm, nt)) {
                        met.push((nm, nt));
                    }
                }
                if nd < g.get(&(nm, nt)).copied().unwrap_or(f32::MAX) {
                    g.insert((nm, nt), nd);
                    came.insert((nm, nt), (mi, ti));
                    heap.push(Node(nd + w * dist3(c, goal), nm, nt, c));
                }
            }
        }
        if let Some(k) = keep {
            let tris: Vec<SeenTri> = met.iter().map(|&t| SeenTri {
                tri: t,
                at: if t == a { start } else { centroid(&self.tri_points(t.0, t.1)) },
                g: if t == b { goal_g } else { g[&t] },
                done: done.contains(&t),
            }).collect();
            *k = Some(Seen { of: tris.iter().enumerate().map(|(k, t)| (t.tri, k)).collect(), tris, avoid });
        }
        None
    }

    /// (r995) The routes from one place, asked one after another.
    pub fn routes_from(&self, world: u32, from: [f32; 3]) -> RoutesFrom<'_> {
        RoutesFrom { nav: self, world, from, on: route_one_search_on(), dry: None, any: None }
    }
}

/// (r995, SK_ROUTE_ONE_SEARCH) `route` and `route_dry` from one place outdoors to many: the same answers, point for point. The first search
/// that finds none leaves what it saw (`Seen`), and a later goal is answered from that where it says surely none; any other is searched as before.
pub struct RoutesFrom<'a> {
    nav: &'a Navmeshes,
    world: u32,
    from: [f32; 3],
    on: bool,
    dry: Option<Seen>,
    any: Option<Seen>,
}

impl RoutesFrom<'_> {
    pub fn from(&self) -> [f32; 3] {
        self.from
    }

    pub fn route(&mut self, to: [f32; 3], step: f32, max_nodes: usize) -> Option<Vec<[f32; 3]>> {
        self.nav.route_by(self.world, 0, self.from, to, step, max_nodes, None, 0, self.on.then_some(&mut self.any))
    }

    pub fn route_dry(&mut self, to: [f32; 3], step: f32, max_nodes: usize) -> Option<Vec<[f32; 3]>> {
        self.nav.route_by(self.world, 0, self.from, to, step, max_nodes, None, WATER, self.on.then_some(&mut self.dry))
    }
}

struct SeenTri {
    tri: (usize, usize),
    /// its middle (the start's: the start itself)
    at: [f32; 3],
    /// the way's length to it: the shortest there is once `done`, else the shortest over the done ones
    g: f32,
    /// its neighbours were looked at
    done: bool,
}

/// (r995) What the searches from one start have seen: the triangles they went through, each with its shortest way's length (a search whose
/// estimate never exceeds the way left takes each triangle at its shortest, whatever the goal), and the rim of those met beyond them.
struct Seen {
    tris: Vec<SeenTri>,
    of: HashMap<(usize, usize), usize>,
    avoid: u16,
}

/// The lengths are sums of up to thousands of f32: two that differ by less than this say nothing.
const SURE: f32 = 32.0;
/// The most triangles one goal's question adds to what is seen before it is searched as before.
const SEEN_MORE: usize = 2000;

impl Seen {
    /// Surely no way from the start to `goal` (in triangle `b`) for a search of `max_nodes` triangles. Every way there leaves the seen ones
    /// over their rim, so it is at least as long as the least of (the way to a rim triangle, and the line from it to the goal); and the search
    /// goes through every triangle whose way and line come to less than that before it gets to the goal. More of those than `max_nodes`: it
    /// gives up first. Fewer: the rim's nearest is looked at in turn, as that search would, up to `SEEN_MORE`. False says nothing.
    fn surely_none(&mut self, nav: &Navmeshes, b: (usize, usize), goal: [f32; 3], max_nodes: usize) -> bool {
        // (a search's last step goes to the goal itself, not to its triangle's middle)
        let off = dist3(centroid(&nav.tri_points(b.0, b.1)), goal);
        let by = |t: &SeenTri| if t.tri == b { t.g - off } else { t.g + dist3(t.at, goal) };
        let mut rim: BinaryHeap<Node> = self.tris.iter().filter(|t| !t.done).map(|t| Node(by(t), t.tri.0, t.tri.1, t.at)).collect();
        let mut more = 0;
        loop {
            while rim.peek().is_some_and(|n| self.tris[self.of[&(n.1, n.2)]].done) {
                rim.pop();
            }
            let there = self.of.get(&b).map(|&k| &self.tris[k]).filter(|t| t.done).map(by);
            let Some(least) = rim.peek().map(|n| n.0).into_iter().chain(there).reduce(f32::min) else { return true }; // (all the start is joined to was seen)
            if self.tris.iter().filter(|t| t.done && by(t) < least - SURE).count() > max_nodes {
                return true;
            }
            if there.is_some() || more >= SEEN_MORE || rim.peek().is_some_and(|n| (n.1, n.2) == b) {
                return false; // (there is a way, or it is not known: how far the search gets is the search's to say)
            }
            for _ in 0..64 {
                let Some(Node(_, mi, ti, p)) = rim.pop() else { break };
                if (mi, ti) == b {
                    rim.push(Node(self.tris[self.of[&b]].g - off, mi, ti, p));
                    break;
                }
                let k = self.of[&(mi, ti)];
                if self.tris[k].done {
                    continue;
                }
                self.tris[k].done = true;
                more += 1;
                ROUTE_WORK.set((ROUTE_WORK.get().0, ROUTE_WORK.get().1 + 1));
                sk_sim::worklog::work(1);
                let d = self.tris[k].g;
                for (nm, nt) in nav.neighbours(mi, ti) {
                    if nav.meshes[nm].tris[nt].flags & self.avoid != 0 {
                        continue;
                    }
                    let c = centroid(&nav.tri_points(nm, nt));
                    let nd = d + dist3(p, c);
                    let j = *self.of.entry((nm, nt)).or_insert_with(|| {
                        self.tris.push(SeenTri { tri: (nm, nt), at: c, g: f32::MAX, done: false });
                        self.tris.len() - 1
                    });
                    if !self.tris[j].done && nd < self.tris[j].g {
                        self.tris[j].g = nd;
                        rim.push(Node(by(&self.tris[j]), nm, nt, c));
                    }
                }
            }
        }
    }
}

fn sub2(a: [f32; 3], b: [f32; 3]) -> [f32; 2] {
    [a[0] - b[0], a[1] - b[1]]
}

fn cross2(u: [f32; 2], v: [f32; 2]) -> f32 {
    u[0] * v[1] - u[1] * v[0]
}

/// The string pull ("simple stupid funnel", Mononen): the corners of the shortest line through
/// `portals` (left, right), the first and last being the start and goal as zero-width portals.
fn funnel(portals: &[([f32; 3], [f32; 3])]) -> Vec<[f32; 3]> {
    // > 0: c is to the left of the line a->b
    let side = |a: [f32; 3], b: [f32; 3], c: [f32; 3]| cross2(sub2(b, a), sub2(c, a));
    let same = |a: [f32; 3], b: [f32; 3]| (a[0] - b[0]).abs() < 1e-3 && (a[1] - b[1]).abs() < 1e-3;
    let mut out = vec![portals[0].0];
    let (mut apex, mut left, mut right) = (portals[0].0, portals[0].0, portals[0].1);
    let (mut left_i, mut right_i) = (0usize, 0usize);
    let mut i = 1;
    while i < portals.len() {
        let (l, r) = portals[i];
        // the right edge closes in (r not right of it)
        if side(apex, right, r) >= 0.0 {
            if same(apex, right) || side(apex, left, r) < 0.0 {
                right = r;
                right_i = i;
            } else {
                // it crossed the left edge: the left is a corner
                if !same(*out.last().unwrap(), left) {
                    out.push(left);
                }
                apex = left;
                let k = left_i;
                (left, right, left_i, right_i) = (apex, apex, k, k);
                i = k + 1;
                continue;
            }
        }
        // the left edge closes in
        if side(apex, left, l) <= 0.0 {
            if same(apex, left) || side(apex, right, l) > 0.0 {
                left = l;
                left_i = i;
            } else {
                if !same(*out.last().unwrap(), right) {
                    out.push(right);
                }
                apex = right;
                let k = right_i;
                (left, right, left_i, right_i) = (apex, apex, k, k);
                i = k + 1;
                continue;
            }
        }
        i += 1;
    }
    let last = portals[portals.len() - 1].0;
    if !same(*out.last().unwrap(), last) {
        out.push(last);
    }
    out
}

#[derive(PartialEq)]
struct Node(f32, usize, usize, [f32; 3]);
impl Eq for Node {}
impl PartialOrd for Node {
    fn partial_cmp(&self, o: &Self) -> Option<std::cmp::Ordering> {
        Some(self.cmp(o))
    }
}
impl Ord for Node {
    fn cmp(&self, o: &Self) -> std::cmp::Ordering {
        o.0.total_cmp(&self.0) // min-heap
    }
}

fn dist3(a: [f32; 3], b: [f32; 3]) -> f32 {
    ((a[0] - b[0]).powi(2) + (a[1] - b[1]).powi(2) + (a[2] - b[2]).powi(2)).sqrt()
}

/// (r1158) The point of triangle `q` closest to `p`.
fn closest_on(q: &[[f32; 3]; 3], p: [f32; 3]) -> [f32; 3] {
    let sub = |a: [f32; 3], b: [f32; 3]| [a[0] - b[0], a[1] - b[1], a[2] - b[2]];
    let dot = |a: [f32; 3], b: [f32; 3]| a[0] * b[0] + a[1] * b[1] + a[2] * b[2];
    let at = |a: [f32; 3], d: [f32; 3], t: f32| [a[0] + d[0] * t, a[1] + d[1] * t, a[2] + d[2] * t];
    let (u, v, w) = (sub(q[1], q[0]), sub(q[2], q[0]), sub(p, q[0]));
    let (uu, uv, vv, wu, wv) = (dot(u, u), dot(u, v), dot(v, v), dot(w, u), dot(w, v));
    let det = uu * vv - uv * uv;
    if det > 1e-3 {
        let (s, t) = ((vv * wu - uv * wv) / det, (uu * wv - uv * wu) / det);
        if s >= 0.0 && t >= 0.0 && s + t <= 1.0 {
            return at(at(q[0], u, s), v, t);
        }
    }
    let edge = |k: usize| {
        let (a, d) = (q[k], sub(q[(k + 1) % 3], q[k]));
        at(a, d, (dot(sub(p, a), d) / dot(d, d).max(1e-6)).clamp(0.0, 1.0))
    };
    let far = |a: [f32; 3]| dot(sub(a, p), sub(a, p));
    (0..3).map(edge).min_by(|a, b| far(*a).total_cmp(&far(*b))).unwrap()
}

fn centroid(q: &[[f32; 3]; 3]) -> [f32; 3] {
    [(q[0][0] + q[1][0] + q[2][0]) / 3.0, (q[0][1] + q[1][1] + q[2][1]) / 3.0, (q[0][2] + q[1][2] + q[2][2]) / 3.0]
}

/// The triangle's height at (x, y) if the point is inside it (seen from above).
fn height_at(q: &[[f32; 3]; 3], x: f32, y: f32) -> Option<f32> {
    let (a, b, c) = (q[0], q[1], q[2]);
    let det = (b[1] - c[1]) * (a[0] - c[0]) + (c[0] - b[0]) * (a[1] - c[1]);
    if det.abs() < 1e-6 {
        return None;
    }
    let l1 = ((b[1] - c[1]) * (x - c[0]) + (c[0] - b[0]) * (y - c[1])) / det;
    let l2 = ((c[1] - a[1]) * (x - c[0]) + (a[0] - c[0]) * (y - c[1])) / det;
    let l3 = 1.0 - l1 - l2;
    const E: f32 = -1e-4;
    (l1 >= E && l2 >= E && l3 >= E).then(|| l1 * a[2] + l2 * b[2] + l3 * c[2])
}

fn seg_dist_xy(p: [f32; 3], a: [f32; 3], b: [f32; 3]) -> f32 {
    let (dx, dy) = (b[0] - a[0], b[1] - a[1]);
    let len2 = dx * dx + dy * dy;
    let t = if len2 < 1e-6 { 0.0 } else { (((p[0] - a[0]) * dx + (p[1] - a[1]) * dy) / len2).clamp(0.0, 1.0) };
    ((p[0] - a[0] - t * dx).powi(2) + (p[1] - a[1] - t * dy).powi(2)).sqrt()
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A corridor of two rooms joined by a doorway, with a wall between their near halves: a spot in the
    /// left room must not place anyone just across the wall in the right room (straight-line close, far
    /// to walk), nor inside the wall's clearance.
    fn two_rooms() -> Navmeshes {
        // Grid of 10x4 squares, 100 units each (x 0..1000, y 0..400); the wall at x=500 for y 0..300:
        // squares on either side of it are not neighbours, except in the top row (the doorway).
        let (nx, ny, s) = (10usize, 4usize, 100.0f32);
        let mut m = Mesh { form: 1, cell: 7, ..Default::default() };
        for j in 0..=ny {
            for i in 0..=nx {
                m.verts.push([i as f32 * s, j as f32 * s, 0.0]);
            }
        }
        let vid = |i: usize, j: usize| (j * (nx + 1) + i) as u16;
        let tid = |i: usize, j: usize, up: bool| (2 * (j * nx + i) + up as usize) as i16;
        let blocked = |i: usize, j: usize| i == 4 && j < 3; // the wall is on the right side of column 4
        for j in 0..ny {
            for i in 0..nx {
                // lower: (i,j) (i+1,j) (i+1,j+1); upper: (i,j) (i+1,j+1) (i,j+1)
                let right = if i + 1 < nx && !blocked(i, j) { tid(i + 1, j, true) } else { -1 };
                let below = if j > 0 { tid(i, j - 1, true) } else { -1 };
                m.tris.push(Tri { v: [vid(i, j), vid(i + 1, j), vid(i + 1, j + 1)], edge: [below, right, tid(i, j, true)], flags: 0 });
                let above = if j + 1 < ny { tid(i, j + 1, false) } else { -1 };
                let left = if i > 0 && !blocked(i - 1, j) { tid(i - 1, j, false) } else { -1 };
                m.tris.push(Tri { v: [vid(i, j), vid(i + 1, j + 1), vid(i, j + 1)], edge: [tid(i, j, false), above, left], flags: 0 });
            }
        }
        let mut nm = Navmeshes::default();
        nm.add(m);
        nm
    }

    #[test]
    fn spread_stays_on_this_side_of_the_wall_and_clear_of_it() {
        let nm = two_rooms();
        let at = [440.0, 150.0, 0.0]; // left room, 60 units from the wall
        let spots = nm.spread(0, 7, at, 8, 80.0, 45.0, 20.0, 1.6).unwrap();
        assert_eq!(spots.len(), 8);
        assert!(spots.iter().filter(|p| dist3(**p, at) > 1.0).count() >= 6, "room for most of the party on this side: {spots:?}");
        for (k, p) in spots.iter().enumerate() {
            assert!(p[0] < 500.0 - 19.0 || p[1] > 300.0, "player {k} at {p:?}: across or inside the wall");
            for q in &spots[k + 1..] {
                assert!(dist3(*p, *q) >= 45.0 || dist3(*p, at) < 1.0 && dist3(*q, at) < 1.0, "players stacked at {p:?}");
            }
        }
        // Nothing to stand on: no spread (the caller keeps the script's marker).
        assert!(nm.spread(0, 99, at, 3, 80.0, 45.0, 20.0, 1.6).is_none());
    }

    #[test]
    fn route_goes_round_the_wall_through_the_doorway() {
        let nm = two_rooms();
        let (a, b) = ([100.0, 100.0, 0.0], [900.0, 100.0, 0.0]);
        let r = nm.route(0, 7, a, b, 50.0, 10_000).expect("connected through the doorway");
        assert!(dist3(r[0], a) < 1.0 && dist3(*r.last().unwrap(), b) < 1.0);
        // never through the wall (x = 500, y < 300): each step that crosses x = 500 does it above y = 300
        for w in r.windows(2) {
            let (p, q) = (w[0], w[1]);
            if (p[0] - 500.0) * (q[0] - 500.0) < 0.0 {
                let t = (500.0 - p[0]) / (q[0] - p[0]);
                assert!(p[1] + t * (q[1] - p[1]) >= 299.0, "through the wall between {p:?} and {q:?}");
            }
        }
        // near the shortest (2 x hypot(400, 200) = 894; the corridor is A*'s over centroids, so a corner can
        // stay), not the zigzag through edge midpoints
        let len: f32 = r.windows(2).map(|w| dist3(w[0], w[1])).sum();
        assert!(r.windows(2).all(|w| dist3(w[0], w[1]) > 1e-3), "repeated points: {r:?}");
        assert!(len < 960.0, "route {len:.0} units: {r:?}");
        // open floor in one room: one straight line
        let s = nm.route(0, 7, [50.0, 50.0, 0.0], [450.0, 350.0, 0.0], 1000.0, 10_000).unwrap();
        assert_eq!(s.len(), 2, "{s:?}");
        assert!(nm.route(0, 7, a, [2000.0, 0.0, 0.0], 50.0, 10_000).is_none(), "off the navmesh");
    }

    /// (r860, owncarts.rs) The engine's preferred-triangle cost: on open ground a plain route goes straight; with 0x40 preferred it goes
    /// by the 0x40 strip ("the road") along the far side, as the engine's AI walks a road (docs/re/AI.md 7.2: a = 0.01 entering one).
    #[test]
    fn a_route_preferring_the_road_flag_keeps_to_the_road() {
        let (nx, ny, s) = (12usize, 6usize, 100.0f32);
        let mut m = Mesh { form: 3, cell: 8, ..Default::default() };
        for j in 0..=ny {
            for i in 0..=nx {
                m.verts.push([i as f32 * s, j as f32 * s, 0.0]);
            }
        }
        let vid = |i: usize, j: usize| (j * (nx + 1) + i) as u16;
        let tid = |i: usize, j: usize, up: bool| (2 * (j * nx + i) + up as usize) as i16;
        for j in 0..ny {
            // the top row is the road
            let flags = if j == ny - 1 { 0x40 } else { 0 };
            for i in 0..nx {
                let right = if i + 1 < nx { tid(i + 1, j, true) } else { -1 };
                let below = if j > 0 { tid(i, j - 1, true) } else { -1 };
                m.tris.push(Tri { v: [vid(i, j), vid(i + 1, j), vid(i + 1, j + 1)], edge: [below, right, tid(i, j, true)], flags });
                let above = if j + 1 < ny { tid(i, j + 1, false) } else { -1 };
                let left = if i > 0 { tid(i - 1, j, false) } else { -1 };
                m.tris.push(Tri { v: [vid(i, j), vid(i + 1, j + 1), vid(i, j + 1)], edge: [tid(i, j, false), above, left], flags });
            }
        }
        let mut nm = Navmeshes::default();
        nm.add(m);
        let (a, b) = ([50.0, 50.0, 0.0], [1150.0, 50.0, 0.0]);
        let on_road = |r: &[[f32; 3]]| r.iter().filter(|p| p[1] >= 500.0).count() as f32 / r.len() as f32;
        let plain = nm.route(0, 8, a, b, 50.0, 10_000).expect("open ground");
        assert!(plain.iter().all(|p| p[1] < 200.0), "the plain route goes straight: {plain:?}");
        assert_eq!(nm.route_preferring(0, 8, a, b, 50.0, 10_000, None), Some(plain.clone()), "None is the plain route");
        let road = nm.route_preferring(0, 8, a, b, 50.0, 10_000, Some(0x40)).expect("open ground");
        assert!(dist3(road[0], a) < 1.0 && dist3(*road.last().unwrap(), b) < 1.0);
        // it climbs to the road, runs along it, and comes back down to the goal (the funnel's points: the climb and the descent count too)
        let along: Vec<f32> = road.iter().filter(|p| p[1] >= 500.0).map(|p| p[0]).collect();
        let span = along.iter().copied().fold(f32::MIN, f32::max) - along.iter().copied().fold(f32::MAX, f32::min);
        assert!(on_road(&road) > 0.3 && span > 800.0, "the preferring route keeps to the road: {:.0}% of its points on it, along {span:.0} units: {road:?}", on_road(&road) * 100.0);
    }

    /// (r761, story.rs `nav_reach_of`, SK_SCENE_WAIT_REACH) Walking reach: round the wall through the doorway is a way; a floor of its own
    /// (an island: here a square 300 below, in the same cell, linked to nothing) has none; a walk past the cap or off the navmesh is not known.
    #[test]
    fn walkable_to_tells_a_way_no_way_and_not_known() {
        let mut nm = two_rooms();
        let mut low = Mesh { form: 2, cell: 7, ..Default::default() };
        low.verts = vec![[100.0, 100.0, -300.0], [300.0, 100.0, -300.0], [300.0, 300.0, -300.0], [100.0, 300.0, -300.0]];
        low.tris = vec![Tri { v: [0, 1, 2], edge: [-1, -1, 1], flags: 0 }, Tri { v: [0, 2, 3], edge: [0, -1, -1], flags: 0 }];
        nm.add(low);
        let (left, right, below) = ([100.0, 100.0, 0.0], [900.0, 100.0, 0.0], [200.0, 150.0, -300.0]);
        assert_eq!(nm.walkable_to(0, 7, left, right, 50.0, 10_000), Some(true), "round the wall through the doorway");
        assert_eq!(nm.walkable_to(0, 7, below, left, 50.0, 10_000), Some(false), "the floor below is an island: no walking way up");
        assert_eq!(nm.walkable_to(0, 7, left, below, 50.0, 10_000), Some(false), "nor down (the drop is no walk)");
        assert_eq!(nm.walkable_to(0, 7, left, right, 50.0, 3), None, "past the cap: not known");
        assert_eq!(nm.walkable_to(0, 7, [2000.0, 0.0, 0.0], left, 50.0, 10_000), None, "off the navmesh: not known");
        assert_eq!(nm.walkable_to(0, 7, left, [101.0, 101.0, 0.0], 50.0, 10_000), Some(true), "the same triangle");
    }
}
