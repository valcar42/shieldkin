//! The flee path request: `PathingRequestFlee` (vtable 0x141697778) built by `PathBuilderFleePath` (0x1404A5F40) on `NavMeshSearchFlee` (vtable 0x141696C00;
//! expansion 0x140498C50, goal test 0x140499250, start 0x1404988E0, node heuristic 0x140498B50). docs/re/AI.md 7.3.6.
//!
//! It is the engine's triangle search with a different rule set: the open list has one bucket (the range is -1), a neighbour's cost is the 2D distance between the
//! centroids plus the avoid penalty at its centroid plus a million times how directly the step heads at the threat, a node's heuristic is how much of the flee distance
//! is left between it and the threat point, and the search ends at the first triangle that is at least the flee distance from the start (2D), outside every
//! avoid shape (and, with a goal point, no further from it than the start was). With no such triangle the best node by heuristic is the result if it got
//! at least min(distance / 2, 256) away. The path is then the smoother's over the start point and the last triangle's centroid, as for any request.
//!
//! The avoid list is the request's (+0x98): spheres and capsules, each with a weight (`Avoid`). What fills it for an enemy (bound + 256, enemies within 3072) is
//! the procedure's (AI.md 21), not this file's.
//!
//! Not ported: the final clamp of the goal centroid to the request radius (`FUN_141105540` then a rescale, only when the centroid is within the radius of a navmesh
//! edge), and the extra fix-up of the second-last node of a long path when request +0x3B is 1.
use super::astar::{self, key, Place, Search};
use super::cost::{DoorHandler, Filter, Req};
use super::mesh::NavSet;
use super::path::{smooth_sections, Node, Outcome, Path};
use super::{ray, smooth};
use std::collections::BTreeMap;

/// One element of the avoid list (0x24 bytes): `kind` 0 and 2 a sphere at `a`, 1 a capsule from `a` to `b`; inside `radius` the penalty is `weight * (1 - d^2 / r^2)`.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Avoid {
    pub a: [f32; 3],
    pub b: [f32; 3],
    pub radius: f32,
    pub weight: f32,
    pub kind: u32,
}

/// What the flee request carries (`PathingRequestFlee`).
#[derive(Clone, Debug)]
pub struct FleeReq {
    /// +0x10: where the actor is
    pub start: [f32; 3],
    /// +0x100: how far to flee
    pub distance: f32,
    /// +0x98: the avoid list; None for a request without one
    pub avoid: Option<Vec<Avoid>>,
    /// +0x58 with request flags bit 1 clear: a point to flee toward, and its triangle
    pub toward: Option<Place>,
    /// +0xBA bit 0: take the best node when no triangle qualifies
    pub allow_best: bool,
}

/// `FUN_141147780`: one element's penalty at `p`.
pub fn penalty_one(e: &Avoid, p: [f32; 3]) -> f32 {
    let r2 = e.radius * e.radius;
    if r2 <= 0.0 {
        return 0.0;
    }
    let d2 = match e.kind {
        1 => {
            let (dx, dy, dz) = (e.b[0] - e.a[0], e.b[1] - e.a[1], e.b[2] - e.a[2]);
            let (px, py, pz) = (p[0] - e.a[0], p[1] - e.a[1], p[2] - e.a[2]);
            let len2 = dy * dy + dx * dx + dz * dz;
            let t = py * dy + px * dx + pz * dz;
            if t >= 0.0 {
                if t <= len2 {
                    (py * py + px * px + pz * pz) - (t * t) / len2
                } else {
                    let (qx, qz) = (p[0] - e.b[0], p[2] - e.b[2]);
                    let qy = p[1] - e.b[1];
                    qy * qy + qx * qx + qz * qz
                }
            } else {
                py * py + px * px + pz * pz
            }
        }
        0 | 2 => (e.a[0] - p[0]) * (e.a[0] - p[0]) + (e.a[1] - p[1]) * (e.a[1] - p[1]) + (e.a[2] - p[2]) * (e.a[2] - p[2]),
        _ => f32::MAX,
    };
    if r2 <= d2 {
        0.0
    } else {
        (1.0 - d2 / r2) * e.weight
    }
}

/// `FUN_141147AE0`: the sum over the list.
pub fn penalty(list: &[Avoid], p: [f32; 3]) -> f32 {
    list.iter().fold(0.0, |s, e| s + penalty_one(e, p))
}

/// `FUN_141147B50`: the weighted mean of the closest point of each element to `p` (the threat point). Zero for an empty list.
pub fn threat_point(list: &[Avoid], p: [f32; 3]) -> [f32; 3] {
    let (mut sx, mut sy, mut sz, mut w) = (0.0f32, 0.0f32, 0.0f32, 0.0f32);
    for e in list {
        let (mut x, mut y, mut z) = (e.a[0], e.a[1], e.a[2]);
        if e.kind == 1 {
            let (dx, dy, dz) = (e.b[0] - x, e.b[1] - y, e.b[2] - z);
            let t = (p[1] - e.a[1]) * dy + (p[0] - e.a[0]) * dx + (p[2] - e.a[2]) * dz;
            if t >= 0.0 {
                let len2 = dy * dy + dx * dx + dz * dz;
                if t <= len2 {
                    let mut len = len2.sqrt();
                    let (ux, uy, uz) = if len <= 1e-6 {
                        len = 0.0;
                        (0.0, 0.0, 0.0)
                    } else {
                        let inv = 1.0 / len;
                        (dx * inv, dy * inv, dz * inv)
                    };
                    let inv = 1.0 / len;
                    x = ux * t * inv + x;
                    y = uy * t * inv + y;
                    z = uz * t * inv + z;
                } else {
                    x = e.b[0];
                    y = e.b[1];
                    z = e.b[2];
                }
            }
        }
        sx = x * e.weight + sx;
        sy += y * e.weight;
        sz += z * e.weight;
        w += e.weight;
    }
    if list.is_empty() {
        return [0.0; 3];
    }
    let inv = 1.0 / w;
    [sx * inv, sy * inv, sz * inv]
}

struct Flee<'a> {
    set: &'a NavSet,
    req: &'a Req,
    fr: &'a FleeReq,
    door: Option<&'a dyn DoorHandler>,
    threat: [f32; 3],
    s: Search<'a>,
}

impl Flee<'_> {
    /// `FUN_140498B50`: the node's triangle, its centroid and its heuristic: the flee distance left, clamped to [0, distance].
    fn place(&mut self, i: usize, mesh: usize, tri: u16) {
        let c = self.set.meshes[mesh].centroid(tri);
        let (dx, dy, dz) = (c[0] - self.threat[0], c[1] - self.threat[1], c[2] - self.threat[2]);
        let r = self.fr.distance;
        let left = r - (dy * dy + dx * dx + dz * dz).sqrt();
        let n = &mut self.s.nodes[i];
        n.mesh = mesh;
        n.tri = tri;
        n.pos = c;
        n.h = if r < left {
            r
        } else if left < 0.0 {
            0.0
        } else {
            left
        };
    }

    /// `FUN_140498C50`: the neighbours across edges 0, 1, 2 with their costs.
    fn expand(&mut self, cur: usize, out: &mut Vec<usize>) {
        let (cm, ct, cpos) = {
            let n = &self.s.nodes[cur];
            (n.mesh, n.tri, n.pos)
        };
        let have_avoid = self.fr.avoid.is_some();
        // the unit vector from the node to the threat point (zero without an avoid list)
        let mut dir = [0.0f32; 3];
        if have_avoid {
            let (dx, dy, dz) = (self.threat[0] - cpos[0], self.threat[1] - cpos[1], self.threat[2] - cpos[2]);
            let l = (dy * dy + dx * dx + dz * dz).sqrt();
            if l > 1e-6 {
                let inv = 1.0 / l;
                dir = [dx * inv, dy * inv, dz * inv];
            }
        }
        if !self.s.nodes[cur].g.is_finite() {
            self.s.nodes[cur].g = 0.0;
        }
        let cg = self.s.nodes[cur].g;
        for k in 0..3usize {
            let Some((nm, nt)) = self.set.neighbour(cm, ct, k) else { continue };
            // a link of kind 1 on this edge is not crossed
            let tri = &self.set.meshes[cm].tris[ct as usize];
            if tri.flags >> k & 1 != 0 {
                if let Some(l) = self.set.meshes[cm].links.get(tri.e[k] as usize) {
                    if l.kind == 1 {
                        continue;
                    }
                }
            }
            let to = self.set.meshes[nm].tris[nt as usize].bits();
            if to >> 12 & 1 != 0 {
                // a door-gated triangle: only where doors are allowed and the actor can open them
                if self.req.flags & 0xC == 8 || !self.door.is_some_and(|h| h.passes(self.set.meshes[nm].form, nt).is_some()) {
                    continue;
                }
            }
            if super::cost::settings::PATHING_LARGE_ACTOR_RADIUS < self.req.radius && to >> 4 & 1 != 0 {
                continue;
            }
            let c = self.set.meshes[nm].centroid(nt);
            let (dx, dy, dz) = (c[0] - cpos[0], c[1] - cpos[1], c[2] - cpos[2]);
            let d2 = dy * dy + dx * dx;
            let mut g = d2.sqrt() + cg;
            if let Some(list) = &self.fr.avoid {
                let pen = penalty(list, c);
                let l3 = (dz * dz + d2).sqrt();
                let (ux, uy, uz) = if l3 <= 1e-6 {
                    (0.0, 0.0, 0.0)
                } else {
                    let inv = 1.0 / l3;
                    (dx * inv, inv * dy, inv * dz)
                };
                let mut dot = uy * dir[1] + ux * dir[0] + uz * dir[2];
                if dot < 0.0 {
                    dot = 0.0;
                }
                g = g + pen + dot * 1_000_000.0;
            }
            if let Some(t) = &self.fr.toward {
                let (ey, ex) = (c[1] - t.pos[1], c[0] - t.pos[0]);
                g += (ey * ey + ex * ex).sqrt() * 10.0;
            }
            let kk = key(self.set, nm, nt);
            if let Some((i, new)) = self.s.add(kk, g) {
                if new {
                    self.place(i, nm, nt);
                }
                let n = &mut self.s.nodes[i];
                n.from_mesh = cm;
                n.from_tri = ct;
                n.edge = k as u32;
                out.push(i);
            }
        }
    }

    /// `FUN_140499250`: the goal test.
    fn is_goal(&self, cur: usize, start_node: usize) -> bool {
        let n = &self.s.nodes[cur];
        if let Some(t) = &self.fr.toward {
            if n.mesh == t.mesh && n.tri == t.tri {
                return true;
            }
        }
        if cur == start_node {
            return false;
        }
        let (sx, sy) = (self.fr.start[0] - n.pos[0], self.fr.start[1] - n.pos[1]);
        if self.fr.distance * self.fr.distance > sy * sy + sx * sx {
            return false;
        }
        if let Some(t) = &self.fr.toward {
            let (a, b, c) = (t.pos[0] - n.pos[0], t.pos[1] - n.pos[1], t.pos[2] - n.pos[2]);
            let (d, e, f) = (self.fr.start[0] - t.pos[0], self.fr.start[1] - t.pos[1], self.fr.start[2] - t.pos[2]);
            if b * b + a * a + c * c > e * e + d * d + f * f {
                return false;
            }
        }
        let pen = self.fr.avoid.as_ref().map_or(0.0, |l| penalty(l, n.pos));
        pen <= 0.0
    }

    /// `FUN_140495C90` with this search's expansion and goal test.
    fn step(&mut self, start_node: usize) -> bool {
        let Some(cur) = self.s.cur else { return true };
        if self.is_goal(cur, start_node) {
            self.s.best = cur;
            return true;
        }
        let mut succ = Vec::with_capacity(3);
        self.expand(cur, &mut succ);
        self.s.expanded += 1;
        for s in succ {
            let (g0, h0) = (self.s.nodes[s].g, self.s.nodes[s].h);
            self.s.unlink(s);
            if g0 < self.s.nodes[cur].g {
                self.s.nodes[s].g = self.s.nodes[cur].g;
            }
            if self.s.nodes[cur].parent == Some(s) {
                self.s.cur = None;
                break;
            }
            self.s.nodes[s].parent = Some(cur);
            self.s.insert(s);
            if h0 < self.s.nodes[self.s.best].h {
                self.s.best = s;
            }
        }
        self.s.cur = self.s.pop();
        self.s.cur.is_none()
    }
}

/// The triangle search of a flee request from `start`: the path of triangles, whether a qualifying triangle was reached, and None when the search gave nothing usable.
pub fn search(set: &NavSet, req: &Req, door: Option<&dyn DoorHandler>, fr: &FleeReq, start: Place) -> Option<astar::Found> {
    let filter = Filter::new(req, None, door, &[]);
    let dummy = start;
    let s = Search {
        set,
        filter: &filter,
        nodes: Vec::new(),
        by_key: BTreeMap::new(),
        heads: [None; 20],
        open: astar::ordered_open_on().then(Default::default),
        range: -1.0, // never set for this search: every node goes in the last bucket, one sorted list
        goal: dummy,
        cur: None,
        best: 0,
        expanded: 0,
    };
    let threat = match &fr.avoid {
        Some(l) => threat_point(l, fr.start),
        None => [0.0; 3],
    };
    let mut f = Flee { set, req, fr, door, threat, s };
    // FUN_140495900: the start node (cost 0, heuristic 0 when it goes in the list), then FUN_140498B50 gives it its triangle and heuristic
    let k0 = key(set, start.mesh, start.tri);
    let (i0, _) = f.s.add(k0, 0.0)?;
    f.s.nodes[i0].mesh = start.mesh;
    f.s.nodes[i0].tri = start.tri;
    f.s.nodes[i0].h = 0.0;
    f.s.insert(i0);
    f.place(i0, start.mesh, start.tri);
    f.s.cur = f.s.pop();
    f.s.best = i0;
    while !f.step(i0) {}
    let goal = f.s.cur.filter(|&c| f.is_goal(c, i0));
    let (end, complete) = match goal {
        Some(c) => (c, true),
        None if fr.allow_best => (f.s.best, false),
        None => return None,
    };
    let found = astar::build_found(&f.s, end, complete);
    if !complete {
        // a partial result counts only if it got min(distance / 2, 256) away from the start
        let last = found.steps.last()?.pos;
        let mut lim = fr.distance * 0.5;
        if 256.0 <= lim {
            lim = 256.0;
        }
        let (dy, dx, dz) = (fr.start[1] - last[1], fr.start[0] - last[0], fr.start[2] - last[2]);
        if !(lim * lim < dx * dx + dy * dy + dz * dz) {
            return None;
        }
    }
    Some(found)
}

/// The whole request (`FUN_1404A5F40`): the search, then the smoother over the start point and the last triangle's centroid. The nodes are the smoothed path's, or
/// the triangle centres when smoothing fails and there are two or more (outcome Incomplete).
pub fn flee_path(set: &NavSet, req: &Req, door: Option<&dyn DoorHandler>, fr: &FleeReq, start: Place) -> Option<Path> {
    let found = search(set, req, door, fr, start)?;
    let last = found.steps.last()?;
    let goal = Place { mesh: last.mesh, tri: last.tri, pos: set.meshes[last.mesh].centroid(last.tri) };
    let s = Place { mesh: start.mesh, tri: start.tri, pos: fr.start };
    let _ = ray::At { mesh: 0, tri: 0, entered: 0, pos: [0.0; 3] };
    match smooth_sections(set, req, &found, s, goal) {
        smooth::Smoothed::Path(pts) => {
            let nodes = pts.iter().map(|a| Node { pos: a.pos, mesh: set.meshes[a.mesh].form, tri: a.tri }).collect();
            Some(Path { outcome: Outcome::Success, method: super::path::Method::Smoothed, nodes, expanded: found.expanded })
        }
        smooth::Smoothed::Failed(_) => {
            if found.steps.len() > 1 {
                let nodes = found.steps.iter().map(|st| Node { pos: st.pos, mesh: set.meshes[st.mesh].form, tri: st.tri }).collect();
                Some(Path { outcome: Outcome::Incomplete, method: super::path::Method::TriangleCentres, nodes, expanded: found.expanded })
            } else {
                None
            }
        }
    }
}

impl super::region::Region {
    /// A flee request in an exterior: the navmeshes of the cells within the flee distance of the start (at least one ring), the start resolved on them, then `flee_path`.
    /// Interiors flee over their own cell's meshes (`flee_in`).
    pub fn flee_path(&self, req: &Req, world: u32, fr: &FleeReq) -> Option<Path> {
        let (gx, gy) = super::region::grid_of(fr.start);
        let ring = ((fr.distance / 4096.0).ceil() as i16).max(1) + 1;
        let mut forms: Vec<u32> = Vec::new();
        for dx in -ring..=ring {
            for dy in -ring..=ring {
                forms.extend(self.store.of_grid(world, gx + dx, gy + dy).iter().copied());
            }
        }
        forms.sort_unstable();
        forms.dedup();
        let set = self.store.set_of(&forms);
        let own: Vec<usize> = self.candidates(world, fr.start).iter().filter_map(|f| set.index(*f)).collect();
        let s = super::path::resolve(&set, &own, fr.start)?;
        flee_path(&set, req, None, fr, s)
    }
}
