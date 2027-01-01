//! The high-level search over navmesh infos (docs/re/AI.md 7.3.2): `FUN_14110BB90` -> `FUN_141113950` on the `AStarSearch<BSNavmeshInfo*>`
//! template, expansion `FUN_141113270`, the open list `FUN_141114B30` (the same 20-bucket list as the triangle search, but its range is
//! -1, so every node is in the last bucket: one list ordered by f, a new node going in front of the first node whose f is >= its own),
//! the node relaxation `FUN_141113DF0` (a node is re-queued when its g improves), the path out of the best or goal node `FUN_141113F40`.
//!
//! Costs. A step from info C to its neighbour N costs `|P(N) - P(C)| x max(1 - C.discount, 0.1) x (3 if N is in list A else 1)` where P
//! of the start info is the start point and of the goal info the goal point, else the info's centre. h of a new node is
//! `|goal point - N.centre| x 0.1` when the start and goal are in the same space, else 1.0; the start's h is the same measured from the
//! start info's centre. The goal is the goal info. The load-door branch of the expansion (`DoorCtx`): an info lists its load doors;
//! stepping through one costs `3 x |door - P(C)| + 3 x |P(N) - far side| + the door filter's penalty` (locked: 409600), N = the info
//! on the far side. `route.rs`'s TeleportDoorSearch is the engine's fallback (`FUN_140485BF0`) when this finds nothing. NOT ported: the precomputed NVPP path map (the join of a forward and a reverse search, `FUN_14113A610` and
//! friends, only used when the goal test is satisfied by a precomputed path's last info), the dynamic-obstacle handler.
use super::sknav::{Info, LoadDoor, NavData};
use std::collections::BTreeMap;

const HEURISTIC: f32 = 0.1;
/// The REFR record flag 0x800 (initially disabled): `FUN_1404911C0` skips such a door (`form flags >> 11 & 1`) until something enables it.
pub const INITIALLY_DISABLED: u32 = 0x800;

struct Node {
    g: f32,
    h: f32,
    info: u32,
    parent: Option<usize>,
    next: Option<usize>,
    prev: Option<usize>,
    in_open: bool,
    /// the load door this node was reached through (door steps of the expansion), None for a neighbour step
    via: Option<u32>,
}

/// The load-door branch of `FUN_141113270`: what the search needs to step through the doors an info lists.
pub struct DoorCtx<'a> {
    pub doors: &'a BTreeMap<u32, LoadDoor>,
    /// the info on the far side of a door (the engine resolves the door's far location, `FUN_141102C20`)
    pub dest_info: &'a dyn Fn(&LoadDoor) -> Option<u32>,
    /// where the door is entered on the near side: its door triangle's centroid when the mesh lists one, else its position
    pub near: &'a dyn Fn(&LoadDoor) -> [f32; 3],
    /// the filter's penalty for a door (`+0x10` of the door filter): `fMinimalUsePathingCost` when locked
    pub penalty: &'a dyn Fn(u32) -> f32,
}

struct Search<'a> {
    d: &'a BTreeMap<u32, Info>,
    nodes: Vec<Node>,
    by_info: BTreeMap<u32, usize>,
    head: Option<usize>,
    start: u32,
    start_pos: [f32; 3],
    goal: u32,
    goal_pos: [f32; 3],
    same_space: bool,
    door_ctx: Option<&'a DoorCtx<'a>>,
    cur: Option<usize>,
    best: usize,
}

fn dist(a: [f32; 3], b: [f32; 3]) -> f32 {
    let (x, y, z) = (a[0] - b[0], a[1] - b[1], a[2] - b[2]);
    (x * x + y * y + z * z).sqrt()
}

impl Search<'_> {
    fn f(&self, n: usize) -> f32 {
        self.nodes[n].g + self.nodes[n].h
    }

    fn insert(&mut self, n: usize) {
        let f = self.f(n);
        let mut prev: Option<usize> = None;
        let mut at = self.head;
        while let Some(x) = at {
            if f <= self.f(x) {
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

    fn pos(&self, info: u32) -> [f32; 3] {
        if info == self.start {
            self.start_pos
        } else if info == self.goal {
            self.goal_pos
        } else {
            self.d[&info].centre
        }
    }

    fn h_of(&self, centre: [f32; 3]) -> f32 {
        if self.same_space {
            dist(self.goal_pos, centre) * HEURISTIC
        } else {
            1.0
        }
    }

    /// `FUN_141113270`: the neighbours of `cur` in list order (A then B), with relaxation (`FUN_141113DF0`).
    fn expand(&mut self, cur: usize, out: &mut Vec<usize>) {
        let ci = self.nodes[cur].info;
        let info = &self.d[&ci];
        let factor = (1.0 - info.discount).max(0.1);
        let cg = self.nodes[cur].g;
        let cpos = if ci == self.start { self.start_pos } else { info.centre };
        let na = info.a.len();
        let all: Vec<(u32, f32)> = info.a.iter().map(|&n| (n, 3.0f32)).chain(info.b.iter().map(|&n| (n, 1.0f32))).collect();
        let _ = na;
        for (nb, mult) in all {
            let Some(ninfo) = self.d.get(&nb) else { continue };
            let npos = if nb == self.goal { self.goal_pos } else { ninfo.centre };
            let g = dist(npos, cpos) * factor * mult + cg;
            match self.by_info.get(&nb).copied() {
                None => {
                    let h = self.h_of(ninfo.centre);
                    let i = self.nodes.len();
                    self.nodes.push(Node { g, h, info: nb, parent: None, next: None, prev: None, in_open: false, via: None });
                    self.by_info.insert(nb, i);
                    out.push(i);
                }
                Some(i) => {
                    if g < self.nodes[i].g {
                        self.unlink(i);
                        self.nodes[i].g = g;
                        self.nodes[i].via = None;
                        out.push(i);
                    }
                }
            }
        }
        // the load doors the info lists (list +0x10, count +0x20): step = 3 x |door - P(C)| + 3 x |P(N) - far side| + the filter's penalty
        if let Some(ctx) = self.door_ctx {
            let doors: Vec<u32> = self.d[&ci].doors.clone();
            for dref in doors {
                let Some(door) = ctx.doors.get(&dref) else { continue };
                if door.flags & INITIALLY_DISABLED != 0 {
                    continue;
                }
                let Some(nb) = (ctx.dest_info)(door) else { continue };
                let Some(ninfo) = self.d.get(&nb) else { continue };
                let npos = if nb == self.goal { self.goal_pos } else { ninfo.centre };
                let g = dist((ctx.near)(door), cpos) * 3.0 + cg + dist(npos, door.dest_pos) * 3.0 + (ctx.penalty)(dref);
                match self.by_info.get(&nb).copied() {
                    None => {
                        let h = self.h_of(ninfo.centre);
                        let i = self.nodes.len();
                        self.nodes.push(Node { g, h, info: nb, parent: None, next: None, prev: None, in_open: false, via: Some(dref) });
                        self.by_info.insert(nb, i);
                        out.push(i);
                    }
                    Some(i) => {
                        if g < self.nodes[i].g {
                            self.unlink(i);
                            self.nodes[i].g = g;
                            self.nodes[i].via = Some(dref);
                            out.push(i);
                        }
                    }
                }
            }
        }
        let _ = self.pos(ci);
    }

    /// `FUN_141114B30` one step; true when the search is over.
    fn step(&mut self) -> bool {
        let Some(cur) = self.cur else { return true };
        if self.nodes[cur].info == self.goal {
            return true;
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
        self.cur.is_none()
    }
}

/// The infos from `start` to `goal` (both included), or None when the search does not reach the goal info. Both infos must be in
/// `d.infos`. `same_space`: the start and goal infos are in the same space (the worldspace, or the interior cell).
pub fn route(d: &NavData, start: u32, start_pos: [f32; 3], goal: u32, goal_pos: [f32; 3], same_space: bool) -> Option<Vec<u32>> {
    route_in(&d.infos, start, start_pos, goal, goal_pos, same_space)
}

/// `route` over a bare infos map (the streaming store keeps one).
pub fn route_in(d: &BTreeMap<u32, Info>, start: u32, start_pos: [f32; 3], goal: u32, goal_pos: [f32; 3], same_space: bool) -> Option<Vec<u32>> {
    route_hops(d, None, start, start_pos, goal, goal_pos, same_space).map(|h| h.into_iter().map(|(i, _)| i).collect())
}

/// The search with the load-door branch: the infos from `start` to `goal`, each with the door it was entered through (None for a
/// neighbour step). `same_space` is false when the two are in different spaces (h = 1.0).
pub fn route_hops(d: &BTreeMap<u32, Info>, doors: Option<&DoorCtx>, start: u32, start_pos: [f32; 3], goal: u32, goal_pos: [f32; 3], same_space: bool) -> Option<Vec<(u32, Option<u32>)>> {
    let si = d.get(&start)?;
    d.get(&goal)?;
    let h0 = if same_space { dist(goal_pos, si.centre) * HEURISTIC } else { 1.0 };
    let mut s = Search { d, nodes: Vec::new(), by_info: BTreeMap::new(), head: None, start, start_pos, goal, goal_pos, same_space, door_ctx: doors, cur: None, best: 0 };
    s.nodes.push(Node { g: 0.0, h: h0, info: start, parent: None, next: None, prev: None, in_open: false, via: None });
    s.by_info.insert(start, 0);
    s.insert(0);
    s.cur = s.pop();
    s.best = 0;
    while !s.step() {}
    let end = s.cur.filter(|&c| s.nodes[c].info == goal)?;
    let mut out = Vec::new();
    let mut n = Some(end);
    while let Some(i) = n {
        out.push((s.nodes[i].info, s.nodes[i].via));
        n = s.nodes[i].parent;
    }
    out.reverse();
    Some(out)
}
