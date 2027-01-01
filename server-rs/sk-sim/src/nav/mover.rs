//! The actor's path object behind Travel's path states (docs/re/AI.md 7.1): a request is made by Travel's update
//! (`PathTo`), it is computed (state `Computing`), then followed (`Following`) until the actor is at the end
//! (`Arrived`), or it failed (`Failed`). The solving is nav::route; what is *not* decompiled is the path manager's
//! scheduling (`bBackgroundPathing`, `iMaxQueuedPathingRequests`, `iMaxHavokRequestsPerFrame`) and the follower's steering
//! (`fMinDist`, `fMinTimeToNextPoint`), so: a request is answered after `LATENCY` updates, and the sim's motion layer steers toward `waypoint()` or, as the engine's
//! follower does (decoded: AI.md 7.3.7), along `heading()`.
use super::cost::Req;
use super::route::{route, Route};
use super::sknav::NavData;
use crate::ai::travel::PathState;
use crate::state::Vec3;

/// Updates between a request and its path (the engine computes on a worker thread, a frame or more; here: one update).
pub const LATENCY: u64 = 1;
/// Arrival (`FUN_141153240`): within the radius in 2D and |dz| < 180.
pub const ARRIVE_DZ: f32 = 180.0;

#[derive(Clone, Debug)]
pub struct Mover {
    route: Option<Route>,
    dest: Vec3,
    radius: f32,
    asked: u64,
    leg: usize,
    node: usize,
    failed: bool,
    arrived: bool,
    /// the navmesh space the actor is in and where it is
    space: u32,
    /// the engine's steering over the current leg's path (`heading`): (leg, state)
    pursuit: Option<(usize, super::follow::Pursuit)>,
    /// (r945) the point last given by `aim`, kept while it still lies along the steering
    aimed: Option<[f32; 3]>,
    /// (r1122) the request whose search is not done yet (slice.rs)
    searching: Option<Box<Searching>>,
}

/// (r1122) A request under way: what was asked, over the navmesh as it was then, and how far its searches are.
#[derive(Clone)]
struct Searching {
    work: super::slice::Work,
    nav: std::sync::Arc<NavData>,
    req: Req,
    from: (u32, [f32; 3]),
    to: (u32, [f32; 3]),
}
impl std::fmt::Debug for Searching {
    fn fmt(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
        write!(f, "searching {:?} -> {:?}", self.from, self.to) // (it is in the brain's digest)
    }
}

/// (r945, `SK_PATH_STEER`, default on; 0: as before, straight at the next node) A walker follows its path as the engine's follower does
/// (AI.md 7.3.7): along the path's tangent, and back to the path when it is off it. Origin: Act 1's patrols (0002123C, 0005CAC2,
/// 00033FA3 and others): aiming at the next node from 48 units before the last one they left the path at each corner, met the rock the path
/// goes round, and stood against it for good.
pub fn path_steer_on() -> bool {
    static ENV: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    PATH_STEER.get().unwrap_or_else(|| *ENV.get_or_init(|| std::env::var("SK_PATH_STEER").map_or(true, |v| v != "0")))
}
thread_local! {
    static PATH_STEER: std::cell::Cell<Option<bool>> = const { std::cell::Cell::new(None) };
}
/// (r945) Tests: `SK_PATH_STEER` for this thread alone, as its tests run beside others (None: the environment's).
pub fn set_path_steer(v: Option<bool>) {
    PATH_STEER.set(v);
}
/// (r945, `SK_PATH_AGAIN`, default on; 0: as before, never) A walker carried off its path asks for a new one to the same goal from where it
/// stands: the path manager's update (0x14111E9F0) asks its agents each frame, the follower's answer (0x1411187B0) is 3 when the actor is
/// further than 5 x the request's radius from the path's closest point, and 3 is a new request from the actor's place (0x14111EDB0).
/// Origin: 000D8C56, off his ramp and under his marker for good.
pub fn path_again_on() -> bool {
    static ENV: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    PATH_AGAIN.get().unwrap_or_else(|| *ENV.get_or_init(|| std::env::var("SK_PATH_AGAIN").map_or(true, |v| v != "0")))
}
thread_local! {
    static PATH_AGAIN: std::cell::Cell<Option<bool>> = const { std::cell::Cell::new(None) };
}
/// (r945) Tests: `SK_PATH_AGAIN` for this thread alone, as its tests run beside others (None: the environment's).
pub fn set_path_again(v: Option<bool>) {
    PATH_AGAIN.set(v);
}
/// (r977, 12-23, `SK_PATH_ROUND_WALLS`) default on; 0: a walker stopped by a wall his navmesh does not know stands at it for good, as before
/// (nav/around.rs has the origin and the stand-in).
pub fn round_walls_on() -> bool {
    static ENV: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    match ROUND_WALLS.load(std::sync::atomic::Ordering::Relaxed) {
        1 => false,
        2 => true,
        // (r977, 12-23) default on; `0`: he stands at the wall
        _ => *ENV.get_or_init(|| std::env::var("SK_PATH_ROUND_WALLS").map_or(true, |v| v != "0")),
    }
}
static ROUND_WALLS: std::sync::atomic::AtomicU8 = std::sync::atomic::AtomicU8::new(0);
/// (r977, tests) force `round_walls_on` (None: the environment's).
pub fn set_round_walls(v: Option<bool>) {
    ROUND_WALLS.store(match v { None => 0, Some(false) => 1, Some(true) => 2 }, std::sync::atomic::Ordering::Relaxed);
}
/// 0x141ED22F0 (exe): this many radii off the path and it is asked again.
pub const OFF_PATH_RADII: f32 = 5.0;

/// How far along the steering direction the aim is put (the sim walks at a point; the engine gives a direction each frame): the direction
/// is asked again at each brain update, and the point moved when it is no longer that way.
const AIM_AHEAD: f32 = 512.0;
/// The aim is moved when it lies further than this (the sine) off the steering direction: about 1 degree.
const AIM_OFF: f32 = 0.02;

impl Mover {
    pub fn new(space: u32) -> Mover {
        Mover { route: None, dest: Vec3::ZERO, radius: 0.0, asked: 0, leg: 0, node: 0, failed: false, arrived: false, space, pursuit: None, aimed: None, searching: None }
    }
    pub fn set_space(&mut self, space: u32) {
        self.space = space;
    }
    /// (r993) The spaces are called by other names now (`Brain::rename_spaces`): the actor's and its path's.
    pub fn rename_spaces(&mut self, name: &dyn Fn(u32) -> u32) {
        self.searching = None; // (asked again, by the new names)
        self.space = name(self.space);
        for l in self.route.iter_mut().flat_map(|r| r.legs.iter_mut()) {
            l.space = name(l.space);
        }
    }

    /// `Actor::sub_1406006D0`: ask for a path from `from` to `dest` in `dest_space`, arrival radius `radius`.
    pub fn request(&mut self, d: &NavData, tick: u64, from: Vec3, dest: Vec3, dest_space: u32, radius: f32, locked: &dyn Fn(u32) -> bool, probe: Option<&dyn super::probe::Probe>) {
        let mut req = Req::default();
        req.arrive = radius;
        self.searching = None;
        let r = route(d, &req, (self.space, [from.x, from.y, from.z]), (dest_space, [dest.x, dest.y, dest.z]), locked, probe);
        self.failed = r.as_ref().map_or(true, |r| r.legs.iter().any(|l| l.path.nodes.is_empty()));
        self.route = r;
        self.dest = dest;
        self.radius = radius;
        self.asked = tick;
        self.leg = 0;
        self.node = 0;
        self.arrived = false;
        self.pursuit = None;
        self.aimed = None;
    }
    /// As `request` with the request an actor's own bounds make (`Req::for_actor`) instead of the default 35 radius.
    pub fn request_with(&mut self, d: &NavData, req: &Req, tick: u64, from: Vec3, dest: Vec3, dest_space: u32, locked: &dyn Fn(u32) -> bool, probe: Option<&dyn super::probe::Probe>) {
        let (a, b) = ((self.space, [from.x, from.y, from.z]), (dest_space, [dest.x, dest.y, dest.z]));
        self.searching = None;
        let r = if super::slice::may_pause() {
            let mut work = Default::default();
            match super::slice::run(&mut work, || route(d, req, a, b, locked, probe)) {
                Some(r) => r,
                None => {
                    self.searching = Some(Box::new(Searching { work, nav: std::sync::Arc::new(d.clone()), req: *req, from: a, to: b }));
                    None
                }
            }
        } else {
            route(d, req, a, b, locked, probe)
        };
        self.asked_for(r, tick, dest, req.arrive);
    }

    /// (r1122) The search goes on for a slice.
    pub fn search_on(&mut self, tick: u64, locked: &dyn Fn(u32) -> bool, probe: Option<&dyn super::probe::Probe>) {
        let Some(mut s) = self.searching.take() else { return };
        let (nav, req, a, b) = (s.nav.clone(), s.req, s.from, s.to);
        match super::slice::run(&mut s.work, || route(&nav, &req, a, b, locked, probe)) {
            Some(r) => self.asked_for(r, tick, Vec3::new(b.1[0], b.1[1], b.1[2]), req.arrive),
            None => self.searching = Some(s),
        }
    }

    /// (r1122) Where the actor stood when he asked, while the search is under way.
    pub fn searching(&self) -> Option<[f32; 3]> {
        self.searching.as_ref().map(|s| s.from.1)
    }

    fn asked_for(&mut self, r: Option<Route>, tick: u64, dest: Vec3, arrive: f32) {
        self.failed = self.searching.is_none() && r.as_ref().map_or(true, |r| r.legs.iter().any(|l| l.path.nodes.is_empty()));
        self.route = r;
        self.dest = dest;
        self.radius = arrive;
        self.asked = tick;
        self.leg = 0;
        self.node = 0;
        self.arrived = false;
        self.pursuit = None;
        self.aimed = None;
    }

    /// Walk to get into furniture whose marker is at `marker` in `space` (docs/re/AI.md 7.3.3): to `furniture::entry_point` - the walkable point nearest the
    /// marker - arriving within `ENTRY_ARRIVE`. Returns the entry point, which is where the actor must be when it activates the furniture. With no entry
    /// point within reach the path is Failed (as the engine's is).
    pub fn request_furniture(&mut self, d: &NavData, req: &Req, tick: u64, from: Vec3, marker: Vec3, space: u32, locked: &dyn Fn(u32) -> bool, probe: Option<&dyn super::probe::Probe>) -> Option<Vec3> {
        let Some(e) = super::furniture::entry_point(d, space, [marker.x, marker.y, marker.z]) else {
            self.cancel();
            self.failed = true;
            self.dest = marker;
            self.radius = super::furniture::ENTRY_ARRIVE;
            self.asked = tick;
            return None;
        };
        let entry = Vec3::new(e[0], e[1], e[2]);
        let mut r = req.clone();
        r.arrive = super::furniture::ENTRY_ARRIVE;
        self.request_with(d, &r, tick, from, entry, space, locked, probe);
        Some(entry)
    }

    /// (r716) A flee path (`PathingRequestFlee`, nav::flee: AI.md 7.3.6) from `fr.start`, resolved on the meshes round it in the mover's
    /// space, as one leg to follow to its end (arriving within the default 35: how the follower ends a flee path was not read; the
    /// request's own +0x8C is the search's). Failed when the search gives nothing.
    pub fn request_flee(&mut self, d: &NavData, req: &Req, tick: u64, fr: &super::flee::FleeReq) {
        self.searching = None;
        let cands = super::route::candidates(d, self.space, fr.start);
        let path = super::path::resolve(&d.set, &cands, fr.start).and_then(|s| super::flee::flee_path(&d.set, req, None, fr, s)).filter(|p| !p.nodes.is_empty());
        let end = path.as_ref().and_then(|p| p.nodes.last()).map_or(fr.start, |n| n.pos);
        self.failed = path.is_none();
        self.route = path.map(|p| Route { legs: vec![super::route::Leg { space: self.space, door: None, path: p }], complete: true });
        self.dest = Vec3::new(end[0], end[1], end[2]);
        self.radius = Req::default().arrive;
        self.asked = tick;
        self.leg = 0;
        self.node = 0;
        self.arrived = false;
        self.pursuit = None;
        self.aimed = None;
    }

    pub fn cancel(&mut self) {
        self.searching = None;
        self.route = None;
        self.failed = false;
        self.arrived = false;
    }
    pub fn has_path(&self) -> bool {
        self.route.is_some() || self.failed || self.searching.is_some()
    }
    pub fn dest(&self) -> Option<Vec3> {
        self.has_path().then_some(self.dest)
    }
    /// What the actor queries (`IMovementQueryPathingState`): None when there is no path object.
    pub fn state(&self, tick: u64) -> Option<PathState> {
        if !self.has_path() {
            return None;
        }
        Some(if self.failed {
            PathState::Failed
        } else if tick < self.asked + LATENCY || self.searching.is_some() {
            PathState::Computing
        } else if self.arrived {
            PathState::Arrived
        } else {
            PathState::Following
        })
    }
    /// (r945) The path being followed, for a diagnosis: each leg's outcome, method and nodes; the leg and node it is on; its state.
    pub fn describe(&self, tick: u64) -> String {
        let legs = self.route.as_ref().map_or(Vec::new(), |r| r.legs.iter().map(|l| format!("{:?} {:?} {:?}", l.path.outcome, l.path.method, l.path.nodes.iter().map(|n| n.pos.map(|v| v as i32)).collect::<Vec<_>>())).collect());
        format!("{:?}, leg {} node {} of {legs:?}, to {:?} radius {}", self.state(tick), self.leg, self.node, self.dest, self.radius)
    }
    /// The point to steer to now, and the load door to use when the current leg ends at one.
    pub fn waypoint(&self) -> Option<([f32; 3], Option<u32>)> {
        let r = self.route.as_ref()?;
        let leg = r.legs.get(self.leg)?;
        let n = leg.path.nodes.get(self.node)?;
        let door = (self.node + 1 == leg.path.nodes.len()).then_some(leg.door).flatten();
        Some((n.pos, door))
    }
    /// The unit heading (x, y) the engine's follower would take from `at` on the current leg (`follow::Pursuit`: the closest point of the path, a lookahead the
    /// distance from it, the blend of the direction to that point and the path's tangent; AI.md 7.3.7). `radius` is the actor's. None before a path or at its end.
    /// The node bookkeeping (`update`: doors, legs, arrival) is unchanged; this replaces aiming at `waypoint()`.
    pub fn heading(&mut self, at: Vec3, radius: f32) -> Option<[f32; 2]> {
        let r = self.route.as_ref()?;
        let leg = r.legs.get(self.leg)?;
        if self.pursuit.as_ref().map_or(true, |(l, _)| *l != self.leg) {
            self.pursuit = Some((self.leg, super::follow::Pursuit::new(&leg.path, radius)));
        }
        self.pursuit.as_mut().and_then(|(_, p)| p.heading([at.x, at.y, at.z]))
    }

    /// (r945) 0x1411187B0's answer 3 for a walker (movement kind 0: the distance in the plane): further than `OFF_PATH_RADII` x `radius` from
    /// the closest point of the path it follows. Its goal and arrival radius, to ask again with.
    pub fn off_path(&self, pos: Vec3, radius: f32) -> Option<(Vec3, f32)> {
        let (leg, p) = self.pursuit.as_ref()?;
        if !path_again_on() || self.failed || self.arrived || *leg != self.leg {
            return None;
        }
        let c = p.closest();
        let (dx, dy, far) = (pos.x - c[0], pos.y - c[1], OFF_PATH_RADII * radius);
        (dx * dx + dy * dy > far * far).then_some((self.dest, self.radius))
    }

    /// (r945) The point the sim walks at now: along the engine's steering (`heading`, `radius` the actor's) from `pos`; the path's own last
    /// point once the actor is within `reach` of it. Off (`SK_PATH_STEER=0`), or with no steering: `waypoint`.
    pub fn aim(&mut self, pos: Vec3, radius: f32, reach: f32) -> Option<[f32; 3]> {
        let (w, _) = self.waypoint()?;
        if !path_steer_on() {
            return Some(w);
        }
        let last = self.route.as_ref()?.legs[self.leg].path.nodes.last()?.pos;
        let (lx, ly) = (last[0] - pos.x, last[1] - pos.y);
        if self.node + 1 == self.route.as_ref()?.legs[self.leg].path.nodes.len() && lx * lx + ly * ly < reach * reach {
            self.aimed = None;
            return Some(last);
        }
        let Some([hx, hy]) = self.heading(pos, radius).filter(|h| h[0] != 0.0 || h[1] != 0.0) else { return Some(w) };
        if let Some(a) = self.aimed {
            let (ax, ay) = (a[0] - pos.x, a[1] - pos.y);
            let l = (ax * ax + ay * ay).sqrt();
            if l > AIM_AHEAD * 0.25 && ax * hx + ay * hy > 0.0 && (ax * hy - ay * hx).abs() <= AIM_OFF * l {
                return Some(a);
            }
        }
        self.aimed = Some([pos.x + hx * AIM_AHEAD, pos.y + hy * AIM_AHEAD, pos.z]);
        self.aimed
    }

    /// (r977) What is left of his path, for the log of one that stands.
    pub fn ahead(&self) -> String {
        let Some(leg) = self.route.as_ref().and_then(|r| r.legs.get(self.leg)) else { return "no path".into() };
        let (n, len) = (&leg.path.nodes, leg.path.nodes.len());
        let at = |i: usize| n.get(i).map_or([0; 3], |x| x.pos.map(|v| v as i32));
        format!("path {:?}, node {} of {len}, next {:?}, end {:?}, wants {:?} within {:.0}", leg.path.outcome, self.node, at(self.node), at(len.saturating_sub(1)), [self.dest.x as i32, self.dest.y as i32, self.dest.z as i32], self.radius)
    }

    /// (r977) Stopped on his path at `pos` by a wall the navmesh does not know: round it (nav/around.rs), then on along the path. False: no way.
    pub fn round_wall(&mut self, probe: &dyn super::probe::Probe, pos: Vec3) -> bool {
        if !round_walls_on() || self.failed || self.arrived {
            return false;
        }
        let Some(leg) = self.route.as_mut().and_then(|r| r.legs.get_mut(self.leg)) else { return false };
        let ahead: Vec<[f32; 3]> = leg.path.nodes[self.node.min(leg.path.nodes.len())..].iter().map(|n| n.pos).collect();
        let Some((way, next)) = super::around::around(probe, [pos.x, pos.y, pos.z], &ahead, crate::phys::BODY_R + 4.0) else { return false };
        let like = leg.path.nodes[self.node];
        let mut nodes: Vec<_> = std::iter::once([pos.x, pos.y, pos.z]).chain(way).map(|p| super::path::Node { pos: p, ..like }).collect();
        nodes.extend_from_slice(&leg.path.nodes[(self.node + next).min(leg.path.nodes.len())..]);
        leg.path.nodes = nodes;
        self.node = 0;
        self.pursuit = None;
        self.aimed = None;
        true
    }

    /// Report where the actor is after moving. Advances to the next node when within `reach` of it; the last node of the
    /// last leg arrives within the arrival radius. Returns the door ref when the actor must now use a load door.
    pub fn update(&mut self, tick: u64, pos: Vec3, reach: f32) -> Option<u32> {
        if self.failed || self.arrived || tick < self.asked + LATENCY {
            return None;
        }
        let r = self.route.as_ref()?;
        let nlegs = r.legs.len();
        // (r945) with the steering a node is passed when the closest point of the path is past it, not from `reach` before it
        // (a walker that does not steer, a fight's, keeps the old rule: it has no pursuit)
        // and with no more than `reach` of the path left he is at its end, as before: 0006AF4F stood 15 units from the chair at his path's
        // end, three nodes short of a last node within the same step
        let steer = self.pursuit.as_ref().filter(|(l, _)| path_steer_on() && *l == self.leg).map(|(_, p)| if p.left() < reach { p.last() } else { p.node() });
        if let Some(n) = steer {
            self.node = self.node.max(n);
        }
        loop {
            let leg = &r.legs[self.leg];
            let last_node = self.node + 1 >= leg.path.nodes.len();
            let n = leg.path.nodes[self.node];
            let (dx, dy) = (pos.x - n.pos[0], pos.y - n.pos[1]);
            let near = dx * dx + dy * dy;
            if last_node && self.leg + 1 == nlegs {
                // the end of the path: arrived inside the arrival radius (FUN_141153240: 2D distance, |dz| < 180)
                let (ex, ey, ez) = (pos.x - self.dest.x, pos.y - self.dest.y, pos.z - self.dest.z);
                if ex * ex + ey * ey < self.radius * self.radius && ez.abs() < ARRIVE_DZ {
                    self.arrived = true;
                } else if near < reach * reach && ez.abs() < ARRIVE_DZ && self.radius > 0.0 {
                    // at the end of the nodes but outside the radius: the path is done; the radius test is the Location's
                    self.arrived = true;
                }
                return None;
            }
            if near >= reach * reach {
                return None;
            }
            if last_node {
                // at a door: the actor uses it; the next leg starts on the other side
                let door = leg.door;
                self.leg += 1;
                self.node = 0;
                return door;
            }
            if steer.is_some() {
                return None;
            }
            self.node += 1;
        }
    }
}
