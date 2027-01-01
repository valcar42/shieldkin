//! A path request on the loaded navmeshes: what `FUN_14114D170` (build, SE n/a) does for two points on the navmesh.
//! docs/re/AI.md 7.2.
//!
//! Decompiled and ported here: resolving a point to a triangle (`locate`), the triangle A* with the request's cost filter
//! (`astar`, `cost`), and the incomplete-path rule (the best node by heuristic). The path nodes are the triangle centres
//! the engine falls back to when smoothing fails (`FUN_141153410`).
//!
//! NOT ported yet (each is marked where it would go): the straight-line check (`FUN_1411523C0`, the thick ray, tried first
//! by the engine), the path smoother (`FUN_14110A6C0`), a start or goal that is off the navmesh (`FUN_141104F00`), the
//! high-level search over navmesh infos and doors, and the multi-pass choice of which navmeshes the search may use.
use super::astar::{self, Place};
use super::cost::{Filter, Req};
use super::locate;
use super::ray;
use super::sections;
use super::smooth;
use super::mesh::NavSet;
use super::probe::{close_point, End, Probe};

/// How a request ended (`FUN_14114F2B0`'s result: 0 success, 1 incomplete, 2 failed).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Outcome {
    Success,
    Incomplete,
    Failed,
}

/// How the nodes were found.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Method {
    /// The thick ray reached the goal triangle (`FUN_1411523C0`): the path is the segment.
    StraightLine,
    /// The triangle A*, with the triangle centres as nodes. The engine smooths these (`FUN_14110A6C0`, not ported); the
    /// smoothed path would be a subset of corner points and the goal.
    TriangleCentres,
    /// The smoother's points (`FUN_14110A6C0`): the start, then where the path meets and leaves each corner's circle, then the goal.
    Smoothed,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Node {
    pub pos: [f32; 3],
    /// The navmesh form and triangle the node sits on.
    pub mesh: u32,
    pub tri: u16,
}

#[derive(Clone, Debug)]
pub struct Path {
    pub outcome: Outcome,
    pub method: Method,
    pub nodes: Vec<Node>,
    pub expanded: u32,
}

/// `bUseStraightLineCheckFirst` (0x141ED2638): the engine's default is on.
pub const STRAIGHT_LINE_FIRST: bool = true;

/// `FUN_141102C20`, the candidate-list branch: scan `candidates` (mesh indices, in order) for the triangle under `p`; the first mesh with a
/// triangle within 40 units (`FUN_14112CB90`) wins. Otherwise the second step: among the meshes that have a triangle under `p` at all, the one whose
/// closest point is nearest in 3D (`FUN_141136130`), taken if that squared distance is under 16384 (128 units), on its closest triangle. Else
/// (see the end) the old smallest-|dz| answer. (Meshes with no triangle under `p` stay out of the second step: taking the 128-unit-near mesh for a point off every triangle would
/// make the bed marker, 52 units from the inn's mesh, a path end, and the engine's furniture entry point exists because it is not. nav_furniture.)
pub fn resolve(set: &NavSet, candidates: &[usize], p: [f32; 3]) -> Option<Place> {
    let mut under: Vec<(usize, u16, f32)> = Vec::new();
    for &mi in candidates {
        if let Some((t, dz)) = locate::find_tri(&set.meshes[mi], p) {
            if dz < locate::SNAP_Z {
                return Some(Place { mesh: mi, tri: t, pos: p });
            }
            under.push((mi, t, dz));
        }
    }
    const NEAREST_D2: f32 = 16384.0;
    let mut best: Option<(usize, u16, f32)> = None;
    for &(mi, _, _) in &under {
        if let Some((t, d2)) = locate::nearest_tri(&set.meshes[mi], p) {
            if best.map_or(true, |b| d2 < b.2) {
                best = Some((mi, t, d2));
            }
        }
    }
    if let Some((mi, t, _)) = best.filter(|b| b.2 < NEAREST_D2) {
        return Some(Place { mesh: mi, tri: t, pos: p });
    }
    // Beyond 128 the engine's next steps (`FUN_141104050`, `FUN_1411030F0`) are not ported; the sim keeps what it always did there: the mesh with a triangle under the point
    // and the smallest height difference (a bot standing on collision well above the navmesh, as the Helgen keep scenes start, still has a start).
    under.into_iter().min_by(|a, b| a.2.partial_cmp(&b.2).unwrap()).map(|(mi, t, _)| Place { mesh: mi, tri: t, pos: p })
}

/// `FUN_141105070` (via `FUN_141104F00`): the boundary edges of the candidate meshes within `fFindClosestEdgesRadius`
/// (512) of `p`, each with the closest point on it pulled 10% toward its triangle's centre, ordered as the engine's
/// comparator (`FUN_14110C920`) does: entries with -64 < dz < 180 first, then by the 2D squared distance; at most `max`.
/// Ties are left in scan order (the engine's `qsort` is not stable; its tie order is not reproduced).
pub fn closest_edges(set: &NavSet, candidates: &[usize], p: [f32; 3], max: usize) -> Vec<(Place, f32, f32)> {
    const RADIUS: f32 = 512.0; // fFindClosestEdgesRadius (0x141ED21A8)
    let r2 = RADIUS * RADIUS;
    let mut out: Vec<(Place, f32, f32)> = Vec::new();
    for &mi in candidates {
        let m = &set.meshes[mi];
        for (t, tri) in m.tris.iter().enumerate() {
            for k in 0..3usize {
                if tri.e[k] != -1 {
                    continue;
                }
                let a = m.verts[tri.v[k] as usize];
                let b = m.verts[tri.v[(k + 1) % 3] as usize];
                // FUN_1411422A0: closest point on the segment, 3D
                let (f5, f6) = (b[1] - a[1], b[2] - a[2]);
                let f4 = b[0] - a[0];
                let dot = (p[1] - a[1]) * f5 + (p[0] - a[0]) * f4 + (p[2] - a[2]) * f6;
                let cp = if dot <= 0.0 {
                    a
                } else {
                    let len2 = f4 * f4 + f5 * f5 + f6 * f6;
                    if len2 <= dot {
                        b
                    } else {
                        let u = dot / len2;
                        [f4 * u + a[0], f5 * u + a[1], f6 * u + a[2]]
                    }
                };
                let d2 = (p[1] - cp[1]) * (p[1] - cp[1]) + (p[0] - cp[0]) * (p[0] - cp[0]);
                if d2 < r2 {
                    let c = m.centroid(t as u16);
                    let pos = [cp[0] + (c[0] - cp[0]) * 0.1, cp[1] + (c[1] - cp[1]) * 0.1, cp[2] + (c[2] - cp[2]) * 0.1];
                    out.push((Place { mesh: mi, tri: t as u16, pos }, d2, p[2] - cp[2]));
                }
            }
        }
    }
    let inband = |dz: f32| dz > -64.0 && dz < 180.0;
    out.sort_by(|x, y| match (inband(x.2), inband(y.2)) {
        (true, false) => std::cmp::Ordering::Less,
        (false, true) => std::cmp::Ordering::Greater,
        _ => x.1.partial_cmp(&y.1).unwrap_or(std::cmp::Ordering::Equal),
    });
    out.truncate(max);
    out
}

/// A goal that is not on the navmesh (`FUN_141150170`): the first of the closest edges whose point is within the
/// arrival radius and the vertical band. Beyond that the engine runs a close-point search (`FUN_141150480`), not ported.
fn goal_off_mesh(set: &NavSet, req: &Req, candidates: &[usize], p: [f32; 3]) -> Option<Place> {
    for (pl, _, _) in closest_edges(set, candidates, p, 10) {
        let (dx, dy, dz) = (p[0] - pl.pos[0], p[1] - pl.pos[1], p[2] - pl.pos[2]);
        if dx * dx + dy * dy < req.arrive * req.arrive && -64.0 < dz && dz < 180.0 {
            return Some(pl);
        }
    }
    None
}

fn node(set: &NavSet, p: &Place) -> Node {
    Node { pos: p.pos, mesh: set.meshes[p.mesh].form, tri: p.tri }
}

/// Find a path between two points of the given candidate meshes (`FUN_14114F2B0` for a start and a goal that are on the
/// navmesh, with every candidate mesh allowed in the search). `probe` is the collision world for the close-point search
/// (a start or goal off the navmesh); without it such requests fail.
pub fn find_path(set: &NavSet, req: &Req, candidates: &[usize], from: [f32; 3], to: [f32; 3]) -> Path {
    find_path_with(set, req, candidates, from, to, None)
}

pub fn find_path_with(set: &NavSet, req: &Req, candidates: &[usize], from: [f32; 3], to: [f32; 3], probe: Option<&dyn Probe>) -> Path {
    let _w = crate::worklog::span("path search", || format!("{:08X}", crate::worklog::actor())); // (bosgame tick-cost: a measure)
    let path = find_path_inner(set, req, candidates, from, to, probe);
    crate::worklog::work(super::slice::fresh(path.expanded) as u64);
    path
}

fn find_path_inner(set: &NavSet, req: &Req, candidates: &[usize], from: [f32; 3], to: [f32; 3], probe: Option<&dyn Probe>) -> Path {
    between(set, req, candidates, from, to, probe, &mut |s, g| solve(set, req, s, g))
}

/// (r988, 12-23, `SK_PATH_REACH_FIRST`) default on; 0: a search that finds no way inside its own window (route.rs `SK_PATH_OWN_WINDOW`) is free over every
/// mesh the region holds, as before, also when there is no way at all. Origin: section 560-30's 1.8 s ticks: Helgen's wall guard 000654FA is
/// bound for a marker on a piece of navmesh joined to nothing, and the free search ran the region's whole window out (614,000 triangles, twice
/// in one pass) to give him the same nearest place. The engine never looks that far: its last pass is over the navmeshes that are loaded
/// (`FUN_14114F2B0`, region.rs `last_pass`). On: the free search runs only where the goal can be reached (reach.rs), and else his path is the
/// own window's incomplete one. The reach test is ours, not the engine's.
pub fn reach_first_on() -> bool {
    static ENV: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    REACH_FIRST_SET.get().unwrap_or_else(|| *ENV.get_or_init(|| std::env::var("SK_PATH_REACH_FIRST").map_or(true, |v| v != "0")))
}
thread_local! {
    static REACH_FIRST_SET: std::cell::Cell<Option<bool>> = const { std::cell::Cell::new(None) };
}
/// (r988) Tests: `SK_PATH_REACH_FIRST` for this thread alone (None: the environment's).
pub fn set_reach_first(v: Option<bool>) {
    REACH_FIRST_SET.set(v);
}

/// (r988) `req`'s path, first held to `own` (the same request with its search-radius limit), then free: not when the goal cannot be reached.
pub fn find_path_own_first(set: &NavSet, req: &Req, own: &Req, candidates: &[usize], from: [f32; 3], to: [f32; 3], probe: Option<&dyn Probe>) -> Path {
    let _w = crate::worklog::span("path search", || format!("{:08X}", crate::worklog::actor())); // (a measure)
    let path = between(set, req, candidates, from, to, probe, &mut |s, g| {
        let first = solve(set, own, s, g);
        if first.outcome == Outcome::Success && !first.nodes.is_empty() {
            return first;
        }
        if super::slice::out() {
            return first; // (thrown away: slice.rs)
        }
        if first.outcome == Outcome::Incomplete && !super::slice::reach((s, g, req.limit, 0), || super::reach::reachable(set, &Filter::new(req, None, None, &[]), s, g)) {
            return first;
        }
        let free = solve(set, req, s, g);
        Path { expanded: first.expanded + free.expanded, ..free }
    });
    crate::worklog::work(super::slice::fresh(path.expanded) as u64);
    path
}

/// The path between two points by `go`, the search between the places they resolve to.
fn between(set: &NavSet, req: &Req, candidates: &[usize], from: [f32; 3], to: [f32; 3], probe: Option<&dyn Probe>, go: &mut dyn FnMut(Place, Place) -> Path) -> Path {
    let fail = || Path { outcome: Outcome::Failed, method: Method::TriangleCentres, nodes: Vec::new(), expanded: 0 };
    // FUN_14114FF60: a start off the navmesh is walked to the closest edge point the collision lets it reach
    let mut head: Option<Node> = None;
    let s = match resolve(set, candidates, from) {
        Some(s) => s,
        None => match probe.and_then(|p| close_point(set, candidates, p, req.radius, from, End::Start)) {
            Some(pl) => {
                head = Some(Node { pos: from, mesh: set.meshes[pl.mesh].form, tri: pl.tri });
                pl
            }
            None => return fail(),
        },
    };
    // FUN_141150170: a goal off the navmesh: within the arrival radius, else the close-point search
    let mut tail: Option<Node> = None;
    let g = match resolve(set, candidates, to).or_else(|| goal_off_mesh(set, req, candidates, to)) {
        Some(g) => g,
        None => match probe.and_then(|p| close_point(set, candidates, p, req.radius, to, End::Goal)) {
            Some(pl) => {
                tail = Some(Node { pos: to, mesh: set.meshes[pl.mesh].form, tri: pl.tri });
                pl
            }
            None => return fail(),
        },
    };
    let mut path = go(s, g);
    if let Some(h) = head {
        path.nodes.insert(0, h);
    }
    if let (Some(t), true) = (tail, path.outcome == Outcome::Success) {
        path.nodes.push(t);
    }
    path
}

/// `FUN_14110A7F0`: the smoother over a triangle path that may break into sections (docs/re/AI.md 7.3.2). Each type-2 link or water/land
/// crossing that has a standing point on both sides (`sections::section_break`) ends a section; each section is smoothed from the previous
/// break's far point to this break's near point, and the results are joined. One section failing fails the lot.
pub(super) fn smooth_sections(set: &NavSet, req: &Req, found: &astar::Found, s: Place, g: Place) -> smooth::Smoothed {
    let mut cuts: Vec<(usize, sections::Break)> = Vec::new();
    for (i, &(_, _, k)) in found.edges.iter().enumerate() {
        let (a, b) = (&found.steps[i], &found.steps[i + 1]);
        if let Some(br) = sections::section_break(set, (a.mesh, a.tri), k, (b.mesh, b.tri), req.radius) {
            cuts.push((i, br));
        }
    }
    if cuts.is_empty() {
        return smooth::smooth(set, req, &found.edges, s, g);
    }
    let place = |a: ray::At| Place { mesh: a.mesh, tri: a.tri, pos: a.pos };
    let mut pts: Vec<ray::At> = Vec::new();
    let (mut start, mut from) = (s, 0usize);
    let n = cuts.len();
    for idx in 0..=n {
        let (end, upto) = if idx < n { (place(cuts[idx].1.a), cuts[idx].0) } else { (g, found.edges.len()) };
        let slice = &found.edges[from..upto];
        if slice.is_empty() {
            let at = |p: Place| ray::At { mesh: p.mesh, tri: p.tri, entered: 0xFFFF_FFFF, pos: p.pos };
            pts.push(at(start));
            pts.push(at(end));
        } else {
            match smooth::smooth(set, req, slice, start, end) {
                smooth::Smoothed::Path(p) => pts.extend(p),
                f @ smooth::Smoothed::Failed(_) => return f,
            }
        }
        if idx < n {
            start = place(cuts[idx].1.b);
            from = cuts[idx].0 + 1;
        }
    }
    smooth::Smoothed::Path(pts)
}

/// Why the last `solve` on this thread did not give a smoothed path (diagnostics only; nothing reads it in the sim).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Fail {
    /// the triangle search found no complete route
    NoRoute,
    /// the smoother failed and found no narrow crossing to penalise, so a second search would repeat it
    SmootherNoNarrow,
    /// the smoother failed after the passes had penalised narrow crossings
    SmootherPasses(u32),
}

thread_local! {
    static LAST_FAIL: std::cell::Cell<Option<Fail>> = const { std::cell::Cell::new(None) };
}

/// The reason the last `find_path` on this thread did not end in a smoothed path (None: it did, or went straight).
pub fn last_fail() -> Option<Fail> {
    LAST_FAIL.with(|c| c.get())
}

fn solve(set: &NavSet, req: &Req, s: Place, g: Place) -> Path {
    LAST_FAIL.with(|c| c.set(None));
    if STRAIGHT_LINE_FIRST {
        let a = ray::At { mesh: s.mesh, tri: s.tri, entered: 0xFFFF_FFFF, pos: s.pos };
        let b = ray::At { mesh: g.mesh, tri: g.tri, entered: 0xFFFF_FFFF, pos: g.pos };
        if ray::straight_line(set, req, a, b) {
            return Path { outcome: Outcome::Success, method: Method::StraightLine, nodes: vec![node(set, &s), node(set, &g)], expanded: 0 };
        }
    }
    // FUN_14114F2B0: the search, then the smoother; a smoothing failure penalises the narrow crossings and searches again
    let mut bad: Vec<(usize, u16, u32)> = Vec::new();
    let mut expanded = 0;
    let centres = |found: &astar::Found, expanded: u32| {
        let mut nodes: Vec<Node> = found.steps.iter().map(|st| Node { pos: st.pos, mesh: set.meshes[st.mesh].form, tri: st.tri }).collect();
        if found.complete {
            nodes.push(node(set, &g));
        }
        Path { outcome: if found.complete { Outcome::Success } else { Outcome::Incomplete }, method: Method::TriangleCentres, nodes, expanded }
    };
    let mut last: Option<astar::Found> = None;
    for _pass in 0..req.passes.max(1) {
        let filter = Filter::new(req, None, None, &bad);
        let found = astar::search(set, &filter, s, g);
        expanded += found.expanded;
        if !found.complete {
            LAST_FAIL.with(|c| c.set(Some(Fail::NoRoute)));
            return centres(&found, expanded);
        }
        let res = smooth_sections(set, req, &found, s, g);
        last = Some(found);
        match res {
            smooth::Smoothed::Path(pts) => {
                let nodes = pts.iter().map(|a| Node { pos: a.pos, mesh: set.meshes[a.mesh].form, tri: a.tri }).collect();
                return Path { outcome: Outcome::Success, method: Method::Smoothed, nodes, expanded };
            }
            smooth::Smoothed::Failed(new_bad) => {
                let before = bad.len();
                for b in new_bad {
                    if !bad.contains(&b) {
                        bad.push(b);
                    }
                }
                if bad.len() == before {
                    LAST_FAIL.with(|c| c.set(Some(if before == 0 { Fail::SmootherNoNarrow } else { Fail::SmootherPasses(_pass + 1) })));
                    break; // the same search would give the same failure
                }
                LAST_FAIL.with(|c| c.set(Some(Fail::SmootherPasses(_pass + 1))));
            }
        }
    }
    if req.centres_fallback {
        if let Some(f) = &last {
            return centres(f, expanded);
        }
    }
    Path { outcome: Outcome::Failed, method: Method::Smoothed, nodes: Vec::new(), expanded }
}
