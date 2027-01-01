//! The path smoother: `FUN_14110A6C0` (SE 88050) over one section of the triangle path. docs/re/AI.md 7.2.
//!
//! The triangle strip's portal edges give two chains of corner vertices (left and right). Each corner that the path may
//! have to turn round becomes a node: a circle of radius (actor radius + 5) at the vertex. An A* over those nodes (the
//! start, the goal and the corners; bucket list of one bucket: `fMaxFitness` is -1) links two nodes by a tangent between
//! their circles; a link is real when the arc round the first circle and the thick ray along the tangent
//! (`ray::thick` with the smoother's cost-accumulating centre walker) stay on the navmesh. The cost of a link is the
//! arc (angle x radius) plus the ray's cost; the heuristic is 0.1 x the distance to the goal.
//!
//! Ported: portal chains (`FUN_14117E800`, `FUN_14117F0C0`), the expansion (`FUN_14117E3C0`, `FUN_141181990`,
//! `FUN_141181270`), tangents (`FUN_141145790`, `FUN_141184940`), the arc walk (`FUN_141155F60`, `FUN_141146680`,
//! `FUN_141153B60`), the validity tests (`FUN_1411868C0`, `FUN_141186930`), the search (`FUN_141183A30`), the result
//! (`FUN_141182A40`, `FUN_141180DA0`'s points) and the failure bookkeeping (`FUN_141180F20`).
//! NOT ported: the extra nodes near a start or goal that is close to a boundary edge (`FUN_141180060`: kinds 6-9), the
//! dynamic obstacle nodes (kinds 4, 5; none in a static world), and the path sections that break at a link of type 2 or
//! at water (`FUN_14110C070`): such a path is not smoothed. Deviation: the engine's `atan2f`, `cosf` and `sinf` (the CRT)
//! are dmath's deterministic ones here; they differ in the last ulps, which can only matter where two costs tie.
use super::astar::Place;
use super::ends;
use super::cost::Req;
use super::mesh::NavSet;
use super::ray::{self, At, Caster, Centre, Rules};
use crate::dmath;

const NONE: u32 = 0xFFFF_FFFF;
/// `fDefaultPreferredFactor:Pathfinding` (0x141ED30D0), request +0xB0.
pub const PREFERRED_FACTOR: f32 = 0.5;
/// `fSmoothingStepHeight:Pathfinding` (0x141ED3080).
const STEP_HEIGHT: f32 = 25.0;
const TAU_F: f32 = 6.2831855;
/// Radii of the caster: (r + 5) * 0.990099 (0x1418B2000/4).
const CASTER_MUL: f32 = 0.990099;
const CASTER_ADD: f32 = 4.9504952;

#[derive(Clone, Copy, Debug, PartialEq)]
struct Pov {
    kind: u32,
    pos: [f32; 3],
    radius: f32,
    /// index in its chain (A or B), and the index in the other chain of the first corner at or after the same portal
    idx: u32,
    other: u32,
}

#[derive(Clone, Copy, Debug)]
struct Entry {
    mesh: usize,
    vert: u16,
    /// the other chain's length when this was pushed
    other_n: u32,
    pov: Option<usize>,
}

#[allow(dead_code)]
#[derive(Clone, Copy, Debug)]
struct Link {
    ax: f32,
    ay: f32,
    bx: f32,
    by: f32,
    dep: At,
    arr: At,
}

#[derive(Clone, Debug)]
struct SNode {
    g: f32,
    h: f32,
    pov: usize,
    orient: u32,
    parent: Option<usize>,
    link: Link,
    next: Option<usize>,
    prev: Option<usize>,
    in_open: bool,
}

struct Smoother<'a> {
    set: &'a NavSet,
    caster: Caster,
    r5: f32,
    start: At,
    goal_pos: [f32; 3],
    povs: Vec<Pov>,
    a: Vec<usize>,
    b: Vec<usize>,
    /// helper nodes near the start (kinds 8, 6) and near the goal (kinds 9, 7)
    near_start: Vec<usize>,
    near_goal: Vec<usize>,
    start_pov: usize,
    goal_pov: usize,
    nodes: Vec<SNode>,
    keys: std::collections::BTreeMap<(usize, u32), usize>,
    head: Option<usize>,
    cur: Option<usize>,
    best: usize,
}

fn vert(set: &NavSet, mesh: usize, v: u16) -> [f32; 3] {
    set.meshes[mesh].verts[v as usize]
}

/// `FUN_141144BC0`: the two points where the tangents from `p` touch the circle (c, r).
pub fn tangent_points(p: [f32; 3], r: f32, c: [f32; 3]) -> Option<([f32; 2], [f32; 2])> {
    let f5 = c[1] - p[1];
    let f6 = c[0] - p[0];
    let d2 = f5 * f5 + f6 * f6;
    if r * r <= d2 {
        let inv = 1.0 / d2;
        let s = (d2 - r * r).sqrt();
        let f3 = f5 * s;
        let f2 = f6 * s;
        let o1 = [(f6 * r - f3) * r * inv + p[0], (f5 * r + f2) * r * inv + p[1]];
        let o2 = [(f3 + f6 * r) * r * inv + p[0], (f5 * r - f2) * r * inv + p[1]];
        Some((o1, o2))
    } else {
        None
    }
}

/// `FUN_141145790`: tangents between circles c1 and c2 (x, y, z, r): up to 4 as (type, ax, ay, bx, by).
pub fn circle_tangents(c1: [f32; 4], c2: [f32; 4], orient: u32) -> Vec<(u32, f32, f32, f32, f32)> {
    let mut f7 = c2[3];
    let mut f5 = c1[3];
    let mut f8 = c2[0] - c1[0];
    let mut f9 = c2[1] - c1[1];
    let mut scale: Option<f32> = None;
    if f7 == 0.0 {
        if f5 != 0.0 {
            let f10 = 1.0f32;
            let f3 = 1.0 / f5;
            let f6 = f3 * f7;
            scale = Some(f3);
            f7 = f6;
            f5 = f10;
        }
    } else {
        let f6 = 1.0f32;
        let f3 = 1.0 / f7;
        let f10 = f3 * f5;
        scale = Some(f3);
        f7 = f6;
        f5 = f10;
    }
    if let Some(f3) = scale {
        f9 *= f3;
        f8 *= f3;
    }
    let d2 = f9 * f9 + f8 * f8;
    let mut out = Vec::new();
    if d2 == 0.0 {
        return out;
    }
    let f6 = f5 - f7;
    if f6 * f6 <= d2 {
        let f10 = (d2 - f6 * f6).sqrt();
        let (t, f4, f6b) = if orient == 0 { (0, f9 * f10 + f8 * f6, f9 * f6 - f8 * f10) } else { (1, f8 * f6 - f9 * f10, f8 * f10 + f9 * f6) };
        let x = f4 * (1.0 / d2);
        let y = f6b * (1.0 / d2);
        out.push((t, x, y, x, y));
    }
    let f7s = f7 + f5;
    if f7s * f7s <= d2 {
        let f5b = (d2 - f7s * f7s).sqrt();
        let (t, f6c, f7c) = if orient == 0 { (1, f5b * f9 + f7s * f8, f7s * f9 - f5b * f8) } else { (0, f7s * f8 - f5b * f9, f7s * f9 + f5b * f8) };
        let x = f6c * (1.0 / d2);
        let y = f7c * (1.0 / d2);
        out.push((t, x, y, -x, -y));
    }
    out
}

impl<'a> Smoother<'a> {
    fn kind(&self, p: usize) -> u32 {
        self.povs[p].kind
    }

    /// `FUN_1411868C0`: the height step between two nodes is walkable.
    fn valid(&self, cur: usize, tgt: usize) -> bool {
        let (c, t) = (&self.povs[cur], &self.povs[tgt]);
        let dz = t.pos[2] - c.pos[2];
        let dx = t.pos[0] - c.pos[0];
        let dy = t.pos[1] - c.pos[1];
        // DAT_141ED3080 (25); for a goal the object's own +8: the request's +0x88 (180)
        let lim = if t.kind == 3 { 180.0 } else { STEP_HEIGHT };
        let f3 = (dy * dy + dx * dx) * 1.2 * 1.2;
        let f1 = lim * lim;
        let f1 = if lim * lim <= f3 { f3 } else { f1 };
        dz * dz <= f1
    }

    /// `FUN_141184940`: the tangents from `cur` (reached with incoming direction `inc`) to `tgt`, filtered.
    fn tangents(&self, cur: &SNode, tgt: usize) -> Vec<(f32, f32, f32, f32, u32)> {
        let cp = &self.povs[cur.pov];
        let tp = &self.povs[tgt];
        if (cp.kind == 2 || cp.kind == 8) && (tp.kind == 3 || tp.kind == 9) {
            return vec![(0.0, 1.0, 0.0, 1.0, 0)];
        }
        let list = circle_tangents([cp.pos[0], cp.pos[1], cp.pos[2], cp.radius], [tp.pos[0], tp.pos[1], tp.pos[2], tp.radius], cur.orient);
        let dir = if cp.kind == 2 { (0.0f32, 1.0f32) } else { (cur.link.bx, cur.link.by) };
        let mut out = Vec::new();
        for (t, ax, ay, bx, by) in list {
            let pass = match tp.kind {
                0 => t == 0,
                1 => t == 1,
                _ => true,
            };
            if !pass {
                continue;
            }
            if cp.kind < 2 {
                let mut u: u32 = 0;
                if ay * dir.0 - dir.1 * ax < 0.0 {
                    u = 3;
                }
                if ay * dir.1 + ax * dir.0 < 0.0 {
                    u ^= 1;
                }
                if cur.orient == 1 {
                    u = u.wrapping_sub(2);
                }
                if u > 1 {
                    continue;
                }
            }
            out.push((ax, ay, bx, by, t));
        }
        out
    }

    /// `FUN_141146680`: has the rotating direction `d` reached the target tangent? (true = keep rotating)
    pub(crate) fn keep_turning(dirs: &[f32; 5], d: [f32; 2]) -> bool {
        let (a, b) = if dirs[4] == 0.0 { ([dirs[0], dirs[1]], [dirs[2], dirs[3]]) } else { ([dirs[2], dirs[3]], [dirs[0], dirs[1]]) };
        let f6 = a[0] * b[1] - b[0] * a[1];
        let f7 = a[0] * d[1] - a[1] * d[0];
        let mut u4: u32 = 0;
        if f7 < 0.0 {
            u4 = 3;
        }
        if a[0] * d[0] + a[1] * d[1] < 0.0 {
            u4 ^= 1;
        }
        let mut u3: u32 = 0;
        if f6 < 0.0 {
            u3 = 3;
        }
        if a[0] * b[0] + a[1] * b[1] < 0.0 {
            u3 ^= 1;
        }
        let stop = u3 <= u4 && (u4 != u3 || (((u4 != 0 && u4 != 3) || f6 < f7) && (1 < u4.wrapping_sub(1) || f7 < f6)));
        !stop
    }

    /// `FUN_141155F60`: walk the circle round from the arrival direction to the tangent's, 15 degrees at a time.
    fn arc(&self, place: At, c: [f32; 4], dirs: &[f32; 5]) -> Option<At> {
        let step = if dirs[4] == 0.0 { 0.2617994f32 } else { -0.2617994f32 };
        let (cs, sn) = (dmath::cos(step), dmath::sin(step));
        let side = &self.caster.side;
        let rot = |d: [f32; 2]| [d[0] * cs - d[1] * sn, d[1] * cs + d[0] * sn];
        let (mut cx, mut cy, mut cz) = (c[0], c[1], c[2]);
        let r = c[3];
        let mut at = At { mesh: place.mesh, tri: place.tri, entered: NONE, pos: place.pos };
        let mut d = rot([dirs[0], dirs[1]]);
        let mut p = [d[0] * r + cx, d[1] * r + cy, cz];
        let mut n = 0u32;
        if Self::keep_turning(dirs, d) {
            loop {
                if n > 0x17 {
                    break;
                }
                let w = ray::walk(self.set, At { entered: NONE, ..at }, p, side);
                match w {
                    Err(_) => return None,
                    Ok(o) => {
                        let (dx, dy) = (p[0] - o.pos[0], p[1] - o.pos[1]);
                        if 0.0001 < dy * dy + dx * dx {
                            cx += dx;
                            cy += dy;
                            cz += p[2] - o.pos[2];
                        }
                        n += 1;
                        at = o;
                        let nd = [d[0] * cs - d[1] * sn, d[1] * cs + d[0] * sn];
                        d = nd;
                        p = [d[0] * r + cx, d[1] * r + cy, cz];
                    }
                }
                if !Self::keep_turning(dirs, d) {
                    break;
                }
            }
            if n == 0x18 {
                return None;
            }
        }
        let end = [r * dirs[2] + cx, r * dirs[3] + cy, cz];
        ray::walk(self.set, At { entered: NONE, ..at }, end, side).ok()
    }

    /// `FUN_141153B60`: both concentric samples of the arrival circle are reachable.
    fn arrival_ok(&self, place: At, c: [f32; 4], dirs: &[f32; 5]) -> bool {
        let r2 = self.caster.radius;
        let go = |rad: f32| -> bool {
            let to = [c[0] + dirs[0] * rad, c[1] + dirs[1] * rad, c[2]];
            let start = At { mesh: place.mesh, tri: place.tri, entered: NONE, pos: place.pos };
            let w = ray::walk(self.set, start, to, &self.caster.side);
            match w {
                Err(_) => false,
                Ok(o) => rad < 1.0 || self.arc(o, c, dirs).is_some(),
            }
        };
        let r_in = if dirs[4] == 0.0 { c[3] - r2 } else { r2 + c[3] };
        if !go(r_in) {
            return false;
        }
        let r_out = if dirs[4] == 0.0 { r2 + c[3] } else { c[3] - r2 };
        go(r_out)
    }

    fn insert(&mut self, n: usize) {
        let f = self.nodes[n].h + self.nodes[n].g;
        let mut prev: Option<usize> = None;
        let mut at = self.head;
        while let Some(x) = at {
            if f <= self.nodes[x].h + self.nodes[x].g {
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

    /// `FUN_141181270`: try the link cur -> tgt. Returns the engine's flag (false: tangents existed and none worked).
    fn link(&mut self, cur: usize, tgt: usize, succ: &mut Vec<usize>) -> bool {
        let c = self.nodes[cur].clone();
        let cp = self.povs[c.pov];
        let tp = self.povs[tgt];
        let parent_pov = c.parent.map(|p| self.nodes[p].pov);
        let is_start = cp.kind == 2;
        if tgt == c.pov || Some(tgt) == parent_pov {
            return true;
        }
        if !self.valid(c.pov, tgt) {
            return true;
        }
        let tans = self.tangents(&c, tgt);
        let mut ret = tans.is_empty();
        for (ax, ay, bx, by, typ) in tans {
            let inc = if is_start { (1.0f32, 0.0f32) } else { (c.link.bx, c.link.by) };
            let dirs = [inc.0, inc.1, ax, ay, if c.orient == 0 { 0.0 } else { 1.0 }];
            let a0 = c.link.arr;
            let a1: At;
            if is_start {
                let mut s = self.start;
                if let Some(z) = plane_z(self.set, s.mesh, s.tri, s.pos[0], s.pos[1]) {
                    s.pos[2] = z;
                }
                s.entered = NONE;
                a1 = s;
            } else {
                match self.arc(a0, [cp.pos[0], cp.pos[1], cp.pos[2], cp.radius], &dirs) {
                    Some(o) if (o.pos[2] - cp.pos[2]).abs() < 180.0 => a1 = o,
                    _ => {
                        continue;
                    }
                }
            }
            let e = [tp.pos[0] + bx * tp.radius, tp.pos[1] + by * tp.radius, tp.pos[2]];
            let special = (cp.kind == 2 && tp.kind == 6) || (cp.kind == 7 && tp.kind == 3);
            let (skip_left, skip_right) = if special { if typ == 0 { (true, false) } else { (false, true) } } else { (false, false) };
            let Some((out, tcost)) = ray::thick(self.set, &self.caster, a1, e, is_start, tp.kind == 3, skip_left, skip_right) else {
                continue;
            };
            if (out.pos[2] - tp.pos[2]).abs() >= 180.0 {
                continue;
            }
            if !is_start && !self.arrival_ok(a0, [cp.pos[0], cp.pos[1], cp.pos[2], cp.radius], &dirs) {
                continue;
            }
            // the turn round cur's circle, from the incoming direction to the tangent's
            let y = ay * inc.0 - inc.1 * ax;
            let x = ay * inc.1 + ax * inc.0;
            let mut ang = dmath::atan2(y, x);
            if c.orient == 0 {
                if ang < 0.0 {
                    ang += TAU_F;
                }
            } else if 0.0 <= ang {
                ang = TAU_F - ang;
            } else {
                ang = -ang;
            }
            let g = ang * cp.radius * 1.0 + c.g + tcost * 1.0;
            let key = (tgt, typ);
            let node = match self.keys.get(&key).copied() {
                None => {
                    let gp = self.povs[self.goal_pov].pos;
                    let (fx, fy, fz) = (tp.pos[0] - gp[0], tp.pos[1] - gp[1], tp.pos[2] - gp[2]);
                    let h = (fy * fy + fx * fx + fz * fz).sqrt() * 0.1;
                    let i = self.nodes.len();
                    self.nodes.push(SNode { g, h, pov: tgt, orient: typ, parent: None, link: Link { ax, ay, bx, by, dep: a1, arr: out }, next: None, prev: None, in_open: false });
                    self.keys.insert(key, i);
                    Some(i)
                }
                Some(i) if g < self.nodes[i].g => {
                    self.unlink(i);
                    self.nodes[i].g = g;
                    self.nodes[i].link = Link { ax, ay, bx, by, dep: a1, arr: out };
                    Some(i)
                }
                Some(_) => None,
            };
            if let Some(i) = node {
                succ.push(i);
            }
            ret = true;
        }
        ret
    }

    /// `FUN_141181990`: link `cur` to the nodes of a list from `from`, stopping after `cap` failures.
    fn link_list(&mut self, list: Vec<usize>, from: u32, cur: usize, succ: &mut Vec<usize>, cap: u32) {
        let mut fails = 0u32;
        let mut i = from as usize;
        while i < list.len() {
            if cap <= fails {
                return;
            }
            if !self.link(cur, list[i], succ) {
                fails += 1;
            }
            i += 1;
        }
    }
    fn link_chain(&mut self, chain_a: bool, from: u32, cur: usize, succ: &mut Vec<usize>, cap: u32) {
        let list = if chain_a { self.a.clone() } else { self.b.clone() };
        self.link_list(list, from, cur, succ, cap);
    }

    /// `FUN_14117E3C0`.
    fn expand(&mut self, cur: usize, succ: &mut Vec<usize>) {
        let goal = self.goal_pov;
        self.link(cur, goal, succ);
        let p = self.povs[self.nodes[cur].pov];
        match p.kind {
            0 => {
                self.link_chain(true, p.idx + 1, cur, succ, 4);
                self.link_chain(false, p.other, cur, succ, 4);
            }
            1 => {
                self.link_chain(false, p.idx + 1, cur, succ, 4);
                self.link_chain(true, p.other, cur, succ, 4);
            }
            2 => {
                self.link_chain(false, 0, cur, succ, 4);
                self.link_chain(true, 0, cur, succ, 4);
                let l = self.near_start.clone();
                self.link_list(l, 0, cur, succ, u32::MAX);
            }
            _ => {
                self.link_chain(false, 0, cur, succ, u32::MAX);
                self.link_chain(true, 0, cur, succ, u32::MAX);
            }
        }
        // every node: the nodes near the goal (the lists at +0x260 and +0x2C0 hold obstacle nodes: none here)
        let l = self.near_goal.clone();
        self.link_list(l, 0, cur, succ, u32::MAX);
    }

    /// `FUN_141183A30`: the search. Returns the goal node, or None (the best node is `self.best`).
    fn search(&mut self) -> Option<usize> {
        // the start node
        let sp = self.povs[self.start_pov];
        let gp = self.povs[self.goal_pov];
        let (fz, fy, fx) = (gp.pos[2] - sp.pos[2], gp.pos[1] - sp.pos[1], gp.pos[0] - sp.pos[0]);
        let h = (fx * fx + fy * fy + fz * fz).sqrt();
        let link = Link { ax: 0.0, ay: 0.0, bx: 0.0, by: 0.0, dep: self.start, arr: self.start };
        self.nodes.push(SNode { g: 0.0, h, pov: self.start_pov, orient: 0, parent: None, link, next: None, prev: None, in_open: false });
        self.keys.insert((self.start_pov, 0), 0);
        self.insert(0);
        self.cur = self.pop();
        self.best = 0;
        loop {
            let Some(cur) = self.cur else { return None };
            if self.kind(self.nodes[cur].pov) == 3 {
                self.best = cur;
                return Some(cur);
            }
            let mut succ = Vec::new();
            self.expand(cur, &mut succ);
            for s in succ {
                let (g0, h0) = (self.nodes[s].g, self.nodes[s].h);
                self.unlink(s);
                if g0 < self.nodes[cur].g {
                    self.nodes[s].g = self.nodes[cur].g;
                }
                if self.nodes[cur].parent == Some(s) {
                    self.cur = None;
                    break;
                }
                self.nodes[s].parent = Some(cur);
                self.insert(s);
                if h0 < self.nodes[self.best].h {
                    self.best = s;
                }
            }
            self.cur = self.pop();
            if self.cur.is_none() {
                return None;
            }
        }
    }
}

fn plane_z(set: &NavSet, mesh: usize, tri: u16, x: f32, y: f32) -> Option<f32> {
    let m = &set.meshes[mesh];
    let t = m.tris.get(tri as usize)?;
    let (a, b, c) = (m.verts[t.v[0] as usize], m.verts[t.v[1] as usize], m.verts[t.v[2] as usize]);
    let f12 = (b[0] - a[0]) * (c[1] - a[1]) - (c[0] - a[0]) * (b[1] - a[1]);
    if f12.abs() <= 0.01 {
        return None;
    }
    let (f14, f15, f13, f16) = (b[0] - x, c[0] - x, c[1] - y, b[1] - y);
    let inv = 1.0 / f12;
    Some(((a[1] - y) * f15 - (a[0] - x) * f13) * inv * b[2] + (f13 * f14 - f16 * f15) * inv * a[2] + ((a[0] - x) * f16 - (a[1] - y) * f14) * inv * c[2])
}

/// What one smoothing attempt gave.
pub enum Smoothed {
    /// the smoothed points: the start, then for each corner the point where the path meets its circle and where it leaves it,
    /// then the end
    Path(Vec<At>),
    /// no path through the corners; the narrow portal edges of the triangle path to penalise in the next search
    Failed(Vec<(usize, u16, u32)>),
}

/// The vertices of edge `k` of triangle `t` of mesh `mi` (`FUN_141129300`).
fn edge_verts(set: &NavSet, mi: usize, t: u16, k: u32) -> (u16, u16) {
    let tri = &set.meshes[mi].tris[t as usize];
    (tri.v[k as usize], tri.v[(k as usize + 1) % 3])
}

/// `FUN_141129D40` over `ray::across`.
fn across_edge(set: &NavSet, mi: usize, t: u16, k: u32) -> Option<(usize, u16, u32)> {
    ray::across(set, mi, t, k as usize)
}

/// Build the two corner chains from the portal edges (`FUN_14117E800`).
fn chains(set: &NavSet, edges: &[(usize, u16, u32)]) -> (Vec<Entry>, Vec<Entry>) {
    let mut a: Vec<Entry> = Vec::new();
    let mut b: Vec<Entry> = Vec::new();
    for (i, &(mesh, tri, k)) in edges.iter().enumerate() {
        let (s, e) = edge_verts(set, mesh, tri, k);
        let (an, bn) = (a.len() as u32, b.len() as u32);
        if i == 0 {
            a.push(Entry { mesh, vert: e, other_n: bn, pov: None });
            b.push(Entry { mesh, vert: s, other_n: a.len() as u32, pov: None });
            continue;
        }
        let (al, bl) = (*a.last().unwrap(), *b.last().unwrap());
        // same mesh as the chain ends: compare vertex indices
        if mesh == al.mesh && s == al.vert {
            b.push(Entry { mesh, vert: e, other_n: an, pov: None });
        } else if mesh == bl.mesh && s == bl.vert {
            a.push(Entry { mesh, vert: e, other_n: bn, pov: None });
        } else if mesh == al.mesh && e == al.vert {
            b.push(Entry { mesh, vert: s, other_n: an, pov: None });
        } else if mesh == bl.mesh && e == bl.vert {
            a.push(Entry { mesh, vert: s, other_n: bn, pov: None });
        } else if let Some((nm, nt, ne)) = across_edge(set, edges[i - 1].0, edges[i - 1].1, edges[i - 1].2) {
            // the previous portal seen from this side of a link: its vertices in this mesh's numbering
            let (ps, pe) = edge_verts(set, nm, nt, ne);
            let _ = nm;
            if s == ps {
                b.push(Entry { mesh, vert: e, other_n: an, pov: None });
            } else if s == pe {
                a.push(Entry { mesh, vert: e, other_n: bn, pov: None });
            } else if e == ps {
                b.push(Entry { mesh, vert: s, other_n: an, pov: None });
            } else if e == pe {
                a.push(Entry { mesh, vert: s, other_n: bn, pov: None });
            }
        }
    }
    (a, b)
}

/// Smooth the triangle path. `edges` are its crossings (`Found::edges`), `start`/`goal` the end places (the goal's `pos` is the
/// goal point).
pub fn smooth(set: &NavSet, req: &Req, edges: &[(usize, u16, u32)], start: Place, goal: Place) -> Smoothed {
    let r5 = req.radius + 5.0;
    let side = Rules::from_req(req, false);
    let caster = Caster { side, radius: req.radius * CASTER_MUL + CASTER_ADD, centre: Centre::Costed { rules: side, factor: PREFERRED_FACTOR } };
    let st = At { mesh: start.mesh, tri: start.tri, entered: NONE, pos: start.pos };
    let (mut ea, mut eb) = chains(set, edges);
    let mut povs: Vec<Pov> = Vec::new();
    let mut a: Vec<usize> = Vec::new();
    let mut b: Vec<usize> = Vec::new();
    // FUN_14117F0C0 for each corner of A, then of B
    for is_a in [true, false] {
        let n = if is_a { ea.len() } else { eb.len() };
        for idx in 0..n {
            let ent = if is_a { ea[idx] } else { eb[idx] };
            let p = vert(set, ent.mesh, ent.vert);
            let prev: [f32; 2] = if idx == 0 {
                match tangent_points(start.pos, r5, p) {
                    Some((o1, o2)) => if is_a { o1 } else { o2 },
                    None => [start.pos[0], start.pos[1]],
                }
            } else {
                let pe = if is_a { ea[idx - 1] } else { eb[idx - 1] };
                let q = vert(set, pe.mesh, pe.vert);
                [q[0], q[1]]
            };
            let (v1x, v1y) = (prev[0] - p[0], prev[1] - p[1]);
            let next: [f32; 2] = if idx + 1 == n {
                match tangent_points(goal.pos, r5, p) {
                    Some((o1, o2)) => if is_a { o2 } else { o1 },
                    None => [goal.pos[0], goal.pos[1]],
                }
            } else {
                let ne = if is_a { ea[idx + 1] } else { eb[idx + 1] };
                let q = vert(set, ne.mesh, ne.vert);
                [q[0], q[1]]
            };
            let (v2x, v2y) = (next[0] - p[0], next[1] - p[1]);
            let norm = |x: f32, y: f32| -> (f32, f32) {
                let l = (x * x + y * y).sqrt();
                if l <= 1e-6 { (0.0, 0.0) } else { let inv = 1.0 / l; (x * inv, y * inv) }
            };
            let (n1x, n1y) = norm(v1x, v1y);
            let (n2x, n2y) = norm(v2x, v2y);
            let cross = if is_a { n1x * n2y - n2x * n1y } else { n2x * n1y - n1x * n2y };
            let dot = n2x * n1x + n2y * n1y + 0.0;
            let keep = (idx == 0 && n == 1) || if dot > 0.0 { cross < 0.02 } else { !(-0.02 <= cross) };
            if keep {
                let id = povs.len();
                let list_idx = if is_a { a.len() } else { b.len() } as u32;
                povs.push(Pov { kind: if is_a { 0 } else { 1 }, pos: p, radius: r5, idx: list_idx, other: 0 });
                if is_a {
                    a.push(id);
                    ea[idx].pov = Some(list_idx as usize);
                } else {
                    b.push(id);
                    eb[idx].pov = Some(list_idx as usize);
                }
            }
        }
    }
    // the matching index in the other chain (the loops at the end of FUN_14117E800)
    for i in 0..ea.len() {
        if let Some(pi) = ea[i].pov {
            for u in ea[i].other_n as usize..eb.len() {
                if let Some(bj) = eb[u].pov {
                    povs[a[pi]].other = bj as u32;
                    break;
                }
            }
        }
    }
    for i in 0..eb.len() {
        if let Some(pi) = eb[i].pov {
            for u in eb[i].other_n as usize..ea.len() {
                if let Some(aj) = ea[u].pov {
                    povs[b[pi]].other = aj as u32;
                    break;
                }
            }
        }
    }
    // FUN_141180060: the helper nodes where the start or the goal is close to a boundary edge
    let (mut near_start, mut near_goal) = (Vec::new(), Vec::new());
    for (is_start, place) in [(true, &start), (false, &goal)] {
        let mut pz = place.pos;
        if let Some(z) = plane_z(set, place.mesh, place.tri, pz[0], pz[1]) {
            pz[2] = z;
        }
        let bound = ends::boundary_edges(set, place.mesh, pz, r5, 64.0, 180.0);
        if bound.is_empty() {
            continue;
        }
        let (k_decoy, k_side) = if is_start { (8, 6) } else { (9, 7) };
        let list = if is_start { &mut near_start } else { &mut near_goal };
        if let Some(d) = ends::free_direction(set, &bound, pz, r5) {
            for i in 1..=3u32 {
                let f = i as f32 * r5 * 0.333_333_34;
                povs.push(Pov { kind: k_decoy, pos: [d[0] * f + pz[0], pz[1] + d[1] * f, pz[2]], radius: 0.0, idx: 0, other: 0 });
                list.push(povs.len() - 1);
            }
        }
        let e = bound[0].cp;
        let (vx, vy, vz) = (place.pos[0] - e[0], place.pos[1] - e[1], place.pos[2] - e[2]);
        let (ux, uy, uz) = (0.0f32, 0.0f32, 1.0f32);
        let (mut cz, mut cy, mut cx) = (vy * ux - vx * uy, vx * uz - vz * ux, vz * uy - vy * uz);
        let l = (cx * cx + cy * cy + cz * cz).sqrt();
        if l <= 1e-6 {
            cx = 0.0;
            cy = 0.0;
            cz = 0.0;
        } else {
            let i = 1.0 / l;
            cz *= i;
            cy *= i;
            cx *= i;
        }
        let (sz, sy, sx) = (cz * r5 * 1.01, cy * r5 * 1.01, cx * r5 * 1.01);
        povs.push(Pov { kind: k_side, pos: [sx + e[0] + vx * 0.01, e[1] + sy + vy * 0.01, e[2] + sz + vz * 0.01], radius: r5, idx: 0, other: 0 });
        list.push(povs.len() - 1);
        povs.push(Pov { kind: k_side, pos: [(e[0] - sx) + vx * 0.01, (e[1] - sy) + vy * 0.01, (e[2] - sz) + vz * 0.01], radius: r5, idx: 0, other: 0 });
        list.push(povs.len() - 1);
    }
    let start_pov = povs.len();
    povs.push(Pov { kind: 2, pos: start.pos, radius: 0.0, idx: 0, other: 0 });
    let goal_pov = povs.len();
    povs.push(Pov { kind: 3, pos: goal.pos, radius: 0.0, idx: 0, other: 0 });
    let mut sm = Smoother { set, caster, r5, start: st, goal_pos: goal.pos, povs, a, b, near_start, near_goal, start_pov, goal_pov, nodes: Vec::new(), keys: Default::default(), head: None, cur: None, best: 0 };
    let _ = (sm.r5, sm.goal_pos);
    let found = sm.search();
    match found {
        Some(g) => {
            // FUN_141182A40: root to goal
            let mut chain = Vec::new();
            let mut n = Some(g);
            while let Some(i) = n {
                chain.push(i);
                n = sm.nodes[i].parent;
            }
            chain.reverse();
            // FUN_141180DA0: the first record is the start; each later record's arrival is on its corner, its departure leaves
            // the corner it came from (the previous node's)
            let mut pts = vec![st];
            for w in chain.windows(2) {
                let (prev, this) = (&sm.nodes[w[0]], &sm.nodes[w[1]]);
                let _ = prev;
                pts.push(this.link.dep);
                pts.push(this.link.arr);
            }
            pts.dedup_by(|x, y| x.pos == y.pos);
            Smoothed::Path(pts)
        }
        None => {
            // FUN_141180F20: the narrow crossings go on the bad-edge list
            let lim = req.radius * 2.0 + 10.0;
            let mut bad = Vec::new();
            for &(m, t, k) in edges {
                let (s, e) = edge_verts(set, m, t, k);
                let (pa, pb) = (vert(set, m, s), vert(set, m, e));
                let d2 = (pa[1] - pb[1]) * (pa[1] - pb[1]) + (pa[0] - pb[0]) * (pa[0] - pb[0]) + (pa[2] - pb[2]) * (pa[2] - pb[2]);
                if d2 < lim * lim && !bad.contains(&(m, t, k)) {
                    bad.push((m, t, k));
                }
            }
            Smoothed::Failed(bad)
        }
    }
}

pub(crate) fn keep_turning_pub(dirs: &[f32; 5], d: [f32; 2]) -> bool {
    Smoother::keep_turning(dirs, d)
}

/// The length of the portal edge `k` of triangle `t` (the crossing width the smoother's bad-edge rule compares with 2r+10).
pub fn edge_width(set: &NavSet, m: usize, t: u16, k: u32) -> f32 {
    let (s, e) = edge_verts(set, m, t, k);
    let (a, b) = (vert(set, m, s), vert(set, m, e));
    ((a[0] - b[0]) * (a[0] - b[0]) + (a[1] - b[1]) * (a[1] - b[1]) + (a[2] - b[2]) * (a[2] - b[2])).sqrt()
}
