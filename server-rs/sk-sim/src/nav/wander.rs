//! The wander search (docs/re/AI.md 7.3.5): `PathingRequestClosePoint`, the request the Wander exec state (SE 28689/28690, `FUN_140442DF0`) builds, answered by
//! `PathBuilderClosePointPath` (`FUN_1404A53C0`) with `FUN_1404939A0` (SE 30177): a triangle search that does not look for a goal but for *a place to wander
//! to*. It is the same A* machinery as the path search (the 20-bucket list, here with range -1 so one list ordered by f, the cost filter `Filter::edge_cost`
//! on 2D centroid distances, heuristic 0 without an avoid region), over a different expansion and goal:
//!
//! * it starts in the triangle of the **centre** (the Location the wander circles: the request's +0x10), not the actor's;
//! * each expansion draws once from the engine's Mersenne Twister (`FUN_1401766A0` / `FUN_140C43030`, bound 0xFFFFFFFF = the raw u32) and visits the
//!   three edges in that order: start edge `(r % 6) / 2`, then forwards (`r % 6` even) or backwards (odd) (`FUN_140493F50`);
//! * a triangle is the goal (`FUN_140494280`, the mode the Wander state sets: request +0x139 = 1) when, optionally only if it is a preferred triangle
//!   (+0x138, the procedure's PreferredPathOnly), a random point of it (`FUN_141145CB0`: two draws u, v, reflected into the triangle when u + v >= 1, point =
//!   A + (B - A) u + (C - A) v) lies within `max` of the centre and, unless the request flag +0x12A bit 1 says the actor is not to be avoided, at least
//!   `min(min, max / 2)` from the actor, and has room to stand (`FUN_141109840`: no boundary edge of the triangle's mesh within the request radius of it). The
//!   triangle is tried 10 times for each of its four points (centroid and corners) that is far enough from the actor, 20 times when the actor is not avoided;
//!   every try draws two numbers whether it is accepted or not.
//!
//! The answer is the accepted point and its triangle (the request's result location, +0x58); the Wander state then travels there as to any destination. NOT
//! ported: the avoid regions (+0x98: none in a static world), mode 0 (+0x139 = 0: a distance drawn between min and max, used by the combat close-point requests),
//! the loaded-navmesh test of the filter's first lines.
use super::astar::Place;
use super::cost::{Filter, Req};
use super::mesh::NavSet;
use std::collections::BTreeMap;

/// What the Wander exec state puts in the request.
#[derive(Clone, Copy, Debug)]
pub struct Wander {
    /// the Location the actor wanders round (+0x10)
    pub centre: [f32; 3],
    /// the actor's own position (+0x100)
    pub actor: [f32; 3],
    /// +0x130: the procedure's minimum wander distance (`fAIWanderDefaultMinDist` 200 or the parameter); the request default is 128
    pub min: f32,
    /// +0x134: the wander radius (the Location's radius, at least `DAT_141E96F10`); the request default is 2048
    pub max: f32,
    /// +0x138: only preferred triangles (the procedure's PreferredPathOnly)
    pub preferred_only: bool,
    /// +0x12A bit 1: do not keep away from the actor
    pub ignore_actor: bool,
}

impl Default for Wander {
    fn default() -> Wander {
        Wander { centre: [0.0; 3], actor: [0.0; 3], min: 128.0, max: 2048.0, preferred_only: false, ignore_actor: false }
    }
}

/// Where to wander to: the triangle and the point.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Spot {
    pub place: Place,
    /// triangles expanded before it was found
    pub expanded: u32,
}

struct Node {
    g: f32,
    mesh: usize,
    tri: u16,
    pos: [f32; 3],
    parent: Option<usize>,
    next: Option<usize>,
    prev: Option<usize>,
    in_open: bool,
}

struct Open<'a> {
    nodes: Vec<Node>,
    by_key: BTreeMap<u32, usize>,
    head: Option<usize>,
    set: &'a NavSet,
}

impl Open<'_> {
    /// `0x140495880` with every node in one bucket: before the first node whose f (= g, h is 0) is >= ours.
    fn insert(&mut self, n: usize) {
        let f = self.nodes[n].g;
        let (mut prev, mut at) = (None, self.head);
        while let Some(x) = at {
            if f <= self.nodes[x].g {
                break;
            }
            prev = Some(x);
            at = self.nodes[x].next;
        }
        self.nodes[n].next = at;
        self.nodes[n].prev = prev;
        if let Some(x) = at {
            self.nodes[x].prev = Some(n);
        }
        match prev {
            Some(p) => self.nodes[p].next = Some(n),
            None => self.head = Some(n),
        }
        self.nodes[n].in_open = true;
    }
    fn unlink(&mut self, n: usize) {
        if !self.nodes[n].in_open {
            return;
        }
        let (p, nx) = (self.nodes[n].prev, self.nodes[n].next);
        match p {
            Some(p) => self.nodes[p].next = nx,
            None => self.head = nx,
        }
        if let Some(x) = nx {
            self.nodes[x].prev = p;
        }
        self.nodes[n].next = None;
        self.nodes[n].prev = None;
        self.nodes[n].in_open = false;
    }
    fn pop(&mut self) -> Option<usize> {
        let n = self.head?;
        self.unlink(n);
        Some(n)
    }
    fn key(&self, mesh: usize, tri: u16) -> u32 {
        self.set.meshes[mesh].form.wrapping_shl(16) | tri as u32
    }
}

/// `FUN_141145CB0`: a random point of a triangle (two draws, reflected back in when u + v >= 1).
pub fn random_point(a: [f32; 3], b: [f32; 3], c: [f32; 3], draw: &mut dyn FnMut() -> u32) -> [f32; 3] {
    let mut u = draw() as f32 * 2.328_306_4e-10;
    let mut v = draw() as f32 * 2.328_306_4e-10;
    if 1.0 <= v + u {
        v = 1.0 - v;
        u = 1.0 - u;
    }
    let mut p = a;
    for i in 0..3 {
        p[i] = (b[i] - a[i]) * u + (c[i] - a[i]) * v + p[i];
    }
    p
}

fn seg_dist2(p: [f32; 3], a: [f32; 3], b: [f32; 3]) -> f32 {
    // FUN_141145150: the squared distance to the closest point of the segment (3D)
    let d = [b[0] - a[0], b[1] - a[1], b[2] - a[2]];
    let t = (p[1] - a[1]) * d[1] + (p[0] - a[0]) * d[0] + (p[2] - a[2]) * d[2];
    let q = if t > 0.0 {
        let l2 = d[1] * d[1] + d[0] * d[0] + d[2] * d[2];
        if t < l2 {
            let f = t / l2;
            [d[0] * f + a[0], d[1] * f + a[1], d[2] * f + a[2]]
        } else {
            b
        }
    } else {
        a
    };
    let (dy, dx, dz) = (p[1] - q[1], p[0] - q[0], p[2] - q[2]);
    dy * dy + dx * dx + dz * dz
}

/// `FUN_141109840`: room to stand at `p` on `mesh`: no boundary edge (an edge slot of -1) of a triangle near it within `radius`.
pub fn room_to_stand(set: &NavSet, mesh: usize, p: [f32; 3], radius: f32) -> bool {
    let m = &set.meshes[mesh];
    let reach = radius * 1.414_213_5;
    for t in &m.tris {
        let vs = [m.verts[t.v[0] as usize], m.verts[t.v[1] as usize], m.verts[t.v[2] as usize]];
        if vs.iter().all(|v| v[0] < p[0] - reach) || vs.iter().all(|v| v[0] > p[0] + reach) || vs.iter().all(|v| v[1] < p[1] - reach) || vs.iter().all(|v| v[1] > p[1] + reach) {
            continue;
        }
        for k in 0..3 {
            if t.e[k] == -1 && seg_dist2(p, vs[k], vs[(k + 1) % 3]) < radius * radius {
                return false;
            }
        }
    }
    true
}

/// Pick a place to wander to. `start` is the centre's triangle (resolve the centre first); `draw` is the engine's MT (one raw u32 per call). None: the search ran out of triangles.
pub fn pick(set: &NavSet, req: &Req, w: &Wander, start: Place, draw: &mut dyn FnMut() -> u32) -> Option<Spot> {
    let filter = Filter::new(req, None, None, &[]);
    let mut s = Open { nodes: Vec::new(), by_key: BTreeMap::new(), head: None, set };
    let c0 = set.meshes[start.mesh].centroid(start.tri);
    s.nodes.push(Node { g: 0.0, mesh: start.mesh, tri: start.tri, pos: c0, parent: None, next: None, prev: None, in_open: false });
    let k0 = s.key(start.mesh, start.tri);
    s.by_key.insert(k0, 0);
    s.insert(0);
    let mut cur = s.pop();
    let mut expanded = 0;
    let near_r = w.min.min(w.max * 0.5);
    let near2 = near_r * near_r;
    while let Some(c) = cur {
        // the goal test
        let (cm, ct, cpos, cg) = (s.nodes[c].mesh, s.nodes[c].tri, s.nodes[c].pos, s.nodes[c].g);
        let mesh = &set.meshes[cm];
        let tri = &mesh.tris[ct as usize];
        if !w.preferred_only || tri.flags >> 6 & 1 != 0 {
            let vs = [mesh.verts[tri.v[0] as usize], mesh.verts[tri.v[1] as usize], mesh.verts[tri.v[2] as usize]];
            let far = |p: [f32; 3]| { let (dx, dy) = (w.actor[0] - p[0], w.actor[1] - p[1]); dx * dx + dy * dy >= near2 };
            let tries = if w.ignore_actor {
                20
            } else {
                [cpos, vs[0], vs[1], vs[2]].iter().map(|p| if far(*p) { 10 } else { 0 }).sum()
            };
            for _ in 0..tries {
                let p = random_point(vs[0], vs[1], vs[2], draw);
                let inside = { let (dx, dy) = (w.centre[0] - p[0], w.centre[1] - p[1]); dx * dx + dy * dy <= w.max * w.max };
                if inside && (w.ignore_actor || far(p)) && room_to_stand(set, cm, p, req.radius) {
                    return Some(Spot { place: Place { mesh: cm, tri: ct, pos: p }, expanded });
                }
            }
        }
        // the expansion: the three edges, from a random one, forwards or backwards
        let r = draw();
        let (start_edge, back) = (((r % 6) / 2) as usize, (r % 6) & 1);
        let mut e = start_edge;
        let mut succ = Vec::with_capacity(3);
        for _ in 0..3 {
            if let Some((nm, nt)) = set.neighbour(cm, ct, e) {
                let npos = set.meshes[nm].centroid(nt);
                let (dx, dy) = (npos[0] - cpos[0], npos[1] - cpos[1]);
                let d = (dx * dx + dy * dy).sqrt();
                if let Some(cost) = filter.edge_cost(set, cm, ct, e, nm, nt, cpos, npos, d) {
                    let g = cost + cg;
                    let key = s.key(nm, nt);
                    match s.by_key.get(&key).copied() {
                        None => {
                            let i = s.nodes.len();
                            s.nodes.push(Node { g, mesh: nm, tri: nt, pos: npos, parent: None, next: None, prev: None, in_open: false });
                            s.by_key.insert(key, i);
                            succ.push(i);
                        }
                        Some(i) if g < s.nodes[i].g => {
                            s.unlink(i);
                            s.nodes[i].g = g;
                            succ.push(i);
                        }
                        Some(_) => {}
                    }
                }
            }
            e = (e + back as usize + 1) % 3;
        }
        expanded += 1;
        for i in succ {
            let g0 = s.nodes[i].g;
            s.unlink(i);
            if g0 < s.nodes[c].g {
                s.nodes[i].g = s.nodes[c].g;
            }
            if s.nodes[c].parent == Some(i) {
                break;
            }
            s.nodes[i].parent = Some(c);
            s.insert(i);
        }
        cur = s.pop();
    }
    None
}
