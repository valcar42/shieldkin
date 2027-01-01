//! The engine's triangle A*: `BSNavmeshSearch` (vtable 0x1418A8E20) on the generic `AStarSearch<BSFastNavmeshTriLocation,
//! BSFastNavmeshEdgeHandle>` template, with its 20-bucket sorted open list. docs/re/AI.md 7.2.
//!
//! - node keys are `(form << 16) | triangle` in 32 bits (0x141148560, 0x141148740): two meshes whose form ids differ
//!   only above bit 15 share nodes, as in the engine;
//! - the expansion visits edge 0, 1, 2 of the current triangle (0x141148740); a neighbour's cost is the 2D distance
//!   between the two centroids (the start node sits on the start *point*), run through the cost filter (`cost.rs`), plus
//!   the parent's cost; its heuristic is the 3D distance from its centroid to the goal point times
//!   `fPreferredTriangleMultiplier` (0.01, 0x141ED2510 is the weight the constructor 0x1411484F0 copies in);
//! - the open list has 20 buckets over [0, 2 x start-goal distance): bucket = (f * 19) / range, the last for f >= range;
//!   a node goes in before the first node of its bucket whose f is >= its own; the next node is the head of the first
//!   non-empty bucket (0x140495880, 0x140495C90);
//! - the search ends at the goal triangle, or when the open list empties (the best node by heuristic is then the partial
//!   result, `*(this + 0x118)`).
use super::cost::Filter;
use super::mesh::NavSet;
use std::collections::{BTreeMap, BTreeSet};

/// (r949) The open list as an ordered set (`SK_ASTAR_ORDERED`, default on; `0`: the engine's own linked lists). The lists' order is: by bucket,
/// then by f, and of two equal f the later one first (`insert` goes in before the first node whose f is >= its own), so the set keyed
/// (bucket, f, newest first) hands out the same nodes in the same order, and every path is the same, step for step
/// (tests/astar_ordered.rs). Only the cost differs: the list walks its bucket on every insert, so a search that runs out of a large set
/// costs the square of it. MQ201 205 (22 Dec): Malborn's cellar's window reached out over 8874 meshes of Tamriel for a prisoner's package,
/// the goal could not be reached, and one search held the server for over four minutes (out/reports/r949/freeze1.sample).
pub fn ordered_open_on() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var("SK_ASTAR_ORDERED").map_or(true, |v| v.trim() != "0"))
}

/// f as a number whose order is f's (no NaN comes here: distances and costs).
fn ord(f: f32) -> u32 {
    let b = (f + 0.0).to_bits(); // (-0.0 and 0.0 are one value to the list's `<=`)
    if b >> 31 == 1 { !b } else { b | 1 << 31 }
}

/// DAT_141ED25D8 `fMaxFitnessMultiplier`: the open list spans this many start-goal distances.
pub const MAX_FITNESS_MULTIPLIER: f32 = 2.0;
/// DAT_141ED2510 `fPreferredTriangleMultiplier`: the weight on the heuristic.
pub const HEURISTIC_WEIGHT: f32 = 0.01;
const BUCKETS: usize = 20;

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Place {
    pub mesh: usize,
    pub tri: u16,
    pub pos: [f32; 3],
}

#[derive(Clone, Debug)]
pub(super) struct Node {
    pub(super) g: f32,
    pub(super) h: f32,
    pub(super) mesh: usize,
    pub(super) tri: u16,
    pub(super) pos: [f32; 3],
    pub(super) from_mesh: usize,
    pub(super) from_tri: u16,
    pub(super) edge: u32,
    pub(super) parent: Option<usize>,
    pub(super) next: Option<usize>,
    pub(super) prev: Option<usize>,
    pub(super) in_open: bool,
    /// its place in the ordered open list (`ordered_open_on`)
    pub(super) at: (u32, u32, u32),
}

/// One step of the result: the triangle and the point the path passes through (the start point for the first, the
/// centroid for the rest), and how this triangle was entered.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Step {
    pub mesh: usize,
    pub tri: u16,
    pub pos: [f32; 3],
}

#[derive(Clone, Debug)]
pub struct Found {
    /// true: the goal triangle was reached; false: the best node by heuristic (an incomplete path)
    pub complete: bool,
    pub steps: Vec<Step>,
    /// For each step after the first: the edge it was entered by, as (mesh index, triangle, edge) of the triangle before it
    /// (`FUN_1404949D0`'s second list).
    pub edges: Vec<(usize, u16, u32)>,
    /// Nodes expanded (for tests and cost accounting).
    pub expanded: u32,
}

pub(super) struct Search<'a> {
    pub(super) set: &'a NavSet,
    pub(super) filter: &'a Filter<'a>,
    pub(super) nodes: Vec<Node>,
    pub(super) by_key: BTreeMap<u32, usize>,
    pub(super) heads: [Option<usize>; BUCKETS],
    /// the ordered open list, and how many inserts there were (None: the linked lists)
    pub(super) open: Option<(BTreeSet<((u32, u32, u32), usize)>, u32)>,
    pub(super) range: f32,
    pub(super) goal: Place,
    pub(super) cur: Option<usize>,
    pub(super) best: usize,
    pub(super) expanded: u32,
}

pub(super) fn key(set: &NavSet, mesh: usize, tri: u16) -> u32 {
    set.meshes[mesh].form.wrapping_shl(16) | tri as u32
}

impl<'a> Search<'a> {
    fn bucket(&self, f: f32) -> usize {
        if f < self.range {
            // (uint)(longlong)((f * 19.0) / range)
            (((f * 19.0) / self.range) as i64 as u32) as usize
        } else {
            BUCKETS - 1
        }
    }

    /// 0x140495880: insert before the first node of the bucket with f >= ours.
    pub(super) fn insert(&mut self, n: usize) {
        let f = self.nodes[n].h + self.nodes[n].g;
        let b = self.bucket(f).min(BUCKETS - 1);
        if let Some((open, seq)) = self.open.as_mut() {
            *seq += 1;
            let at = (b as u32, ord(f), u32::MAX - *seq);
            open.insert((at, n));
            self.nodes[n].at = at;
            self.nodes[n].in_open = true;
            return;
        }
        let mut prev: Option<usize> = None;
        let mut at = self.heads[b];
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
            None => self.heads[b] = Some(n),
        }
        self.nodes[n].in_open = true;
    }

    pub(super) fn unlink(&mut self, n: usize) {
        if !self.nodes[n].in_open {
            return;
        }
        if let Some((open, _)) = self.open.as_mut() {
            open.remove(&(self.nodes[n].at, n));
            self.nodes[n].in_open = false;
            return;
        }
        let (p, nx) = (self.nodes[n].prev, self.nodes[n].next);
        match p {
            Some(p) => self.nodes[p].next = nx,
            None => {
                // it is the head of its bucket: find which
                for b in 0..BUCKETS {
                    if self.heads[b] == Some(n) {
                        self.heads[b] = nx;
                        break;
                    }
                }
            }
        }
        if let Some(x) = nx {
            self.nodes[x].prev = p;
        }
        self.nodes[n].next = None;
        self.nodes[n].prev = None;
        self.nodes[n].in_open = false;
    }

    /// The head of the first non-empty bucket, removed (0x140495C20, the tail of 0x140495C90).
    pub(super) fn pop(&mut self) -> Option<usize> {
        if let Some((open, _)) = self.open.as_mut() {
            let (_, n) = open.pop_first()?;
            self.nodes[n].in_open = false;
            return Some(n);
        }
        for b in 0..BUCKETS {
            if let Some(n) = self.heads[b] {
                let nx = self.nodes[n].next;
                self.heads[b] = nx;
                if let Some(x) = nx {
                    self.nodes[x].prev = None;
                }
                self.nodes[n].next = None;
                self.nodes[n].prev = None;
                self.nodes[n].in_open = false;
                return Some(n);
            }
        }
        None
    }

    /// 0x140494880: the node for `key`, new (0), improved (1) or not improved (2, None).
    pub(super) fn add(&mut self, k: u32, g: f32) -> Option<(usize, bool)> {
        if let Some(&i) = self.by_key.get(&k) {
            if g < self.nodes[i].g {
                self.unlink(i);
                self.nodes[i].g = g;
                return Some((i, false));
            }
            return None;
        }
        let i = self.nodes.len();
        self.nodes.push(Node { g, h: 0.0, mesh: 0, tri: 0, pos: [0.0; 3], from_mesh: 0, from_tri: 0, edge: 0, parent: None, next: None, prev: None, in_open: false, at: (0, 0, 0) });
        self.by_key.insert(k, i);
        Some((i, true))
    }

    /// 0x141148740: the neighbours across edges 0, 1, 2 that the filter lets through.
    fn expand(&mut self, cur: usize, out: &mut Vec<usize>) {
        let (cm, ct, cpos, cg) = {
            let n = &self.nodes[cur];
            (n.mesh, n.tri, n.pos, n.g)
        };
        for k in 0..3usize {
            let (nm, nt) = match self.set.neighbour(cm, ct, k) {
                Some(x) => x,
                None => continue,
            };
            let npos = self.set.meshes[nm].centroid(nt);
            let dx = npos[0] - cpos[0];
            let dy = npos[1] - cpos[1];
            let d = (dx * dx + dy * dy).sqrt();
            let cost = match self.filter.edge_cost(self.set, cm, ct, k, nm, nt, cpos, npos, d) {
                Some(c) => c,
                None => continue,
            };
            let g = cost + cg;
            let kk = key(self.set, nm, nt);
            if let Some((i, new)) = self.add(kk, g) {
                if new {
                    let gx = npos[0] - self.goal.pos[0];
                    let gy = npos[1] - self.goal.pos[1];
                    let gz = npos[2] - self.goal.pos[2];
                    let h = (gx * gx + gy * gy + gz * gz).sqrt() * HEURISTIC_WEIGHT;
                    let n = &mut self.nodes[i];
                    n.mesh = nm;
                    n.tri = nt;
                    n.pos = npos;
                    n.h = h;
                }
                let n = &mut self.nodes[i];
                n.from_mesh = cm;
                n.from_tri = ct;
                n.edge = k as u32;
                out.push(i);
            }
        }
    }

    /// 0x140495C90.
    fn step(&mut self) -> bool {
        let cur = match self.cur {
            Some(c) => c,
            None => return true,
        };
        if self.nodes[cur].mesh == self.goal.mesh && self.nodes[cur].tri == self.goal.tri {
            self.best = cur;
            return true;
        }
        let mut succ = Vec::with_capacity(3);
        self.expand(cur, &mut succ);
        self.expanded += 1;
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
        self.cur.is_none()
    }
}

/// 0x141148560: search from `start` to `goal`. `filter` is the request's cost filter (cost.rs).
pub fn search(set: &NavSet, filter: &Filter, start: Place, goal: Place) -> Found {
    if super::slice::sliced() {
        let key = (start, goal, filter.limit, filter.bad_edges.len());
        let go = |from: Option<Saved>, left: u32| search_some(set, filter, start, goal, ordered_open_on(), from, left);
        return super::slice::search(key, go).expect("sliced");
    }
    search_open(set, filter, start, goal, ordered_open_on())
}

/// (r1122) A search as it stands between two steps, without what it borrows.
#[derive(Clone)]
pub struct Saved {
    nodes: Vec<Node>,
    by_key: BTreeMap<u32, usize>,
    heads: [Option<usize>; BUCKETS],
    open: Option<(BTreeSet<((u32, u32, u32), usize)>, u32)>,
    cur: Option<usize>,
    best: usize,
    expanded: u32,
}

/// `search` with the open list said: ordered, or the engine's linked lists (the tests compare the two).
pub fn search_open(set: &NavSet, filter: &Filter, start: Place, goal: Place, ordered: bool) -> Found {
    match search_some(set, filter, start, goal, ordered, None, u32::MAX).0 {
        Ok(f) => f,
        Err(_) => unreachable!("no limit"),
    }
}

/// The same for at most `left` triangles, begun or gone on with `from`: the result, or the search as it stands; and the triangles it looked at.
fn search_some(set: &NavSet, filter: &Filter, start: Place, goal: Place, ordered: bool, from: Option<Saved>, left: u32) -> (Result<Found, Saved>, u32) {
    let d = {
        let (x, y, z) = (start.pos[1] - goal.pos[1], start.pos[0] - goal.pos[0], start.pos[2] - goal.pos[2]);
        (y * y + x * x + z * z).sqrt()
    };
    let mut s = Search { set, filter, nodes: Vec::new(), by_key: BTreeMap::new(), heads: [None; BUCKETS], open: ordered.then(Default::default), range: MAX_FITNESS_MULTIPLIER * d, goal, cur: None, best: 0, expanded: 0 };
    if let Some(f) = from {
        (s.nodes, s.by_key, s.heads, s.open, s.cur, s.best, s.expanded) = (f.nodes, f.by_key, f.heads, f.open, f.cur, f.best, f.expanded);
        return go_on(s, left);
    }
    // the start node: the start point, g = 0, h = the plain distance (0x140495900)
    let k0 = key(set, start.mesh, start.tri);
    let (i0, _) = s.add(k0, 0.0).expect("empty search");
    {
        let n = &mut s.nodes[i0];
        n.mesh = start.mesh;
        n.tri = start.tri;
        n.pos = start.pos;
        n.h = d;
    }
    s.insert(i0);
    // 0x140495C20: pop the start node; it is the current and the best
    s.cur = s.pop();
    s.best = i0;
    go_on(s, left)
}

fn go_on(mut s: Search, left: u32) -> (Result<Found, Saved>, u32) {
    let (was, goal) = (s.expanded, s.goal);
    while !s.step() {
        if s.expanded - was >= left {
            let used = s.expanded - was;
            return (Err(Saved { nodes: s.nodes, by_key: s.by_key, heads: s.heads, open: s.open, cur: s.cur, best: s.best, expanded: s.expanded }), used);
        }
    }
    let complete = matches!(s.cur, Some(c) if s.nodes[c].mesh == goal.mesh && s.nodes[c].tri == goal.tri);
    let end = if complete { s.cur.unwrap() } else { s.best };
    (Ok(build_found(&s, end, complete)), s.expanded - was)
}

/// 0x1404949D0: the path from the root to `end`: the steps, and how each was entered.
pub(super) fn build_found(s: &Search, end: usize, complete: bool) -> Found {
    // 0x1404949D0: from the end node up to the root, then reversed
    let mut steps = Vec::new();
    let mut edges = Vec::new();
    let mut n = end;
    loop {
        let nd = &s.nodes[n];
        steps.push(Step { mesh: nd.mesh, tri: nd.tri, pos: nd.pos });
        if nd.parent.is_some() {
            edges.push((nd.from_mesh, nd.from_tri, nd.edge));
        }
        match nd.parent {
            Some(p) => n = p,
            None => break,
        }
    }
    steps.reverse();
    edges.reverse();
    Found { complete, steps, edges, expanded: s.expanded }
}
