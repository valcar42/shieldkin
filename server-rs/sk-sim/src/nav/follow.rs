//! A waypoint follower for the gym's *bot players* (they send input like a human; docs/design/bot-players.md). It is not
//! the engine's path follower (`MovementPathFollower`, settings `fMinDist` etc., not decompiled): NPC motion belongs to the
//! sim's motion layer. Deterministic: it only reads the path and the position.
use super::path::Path;

pub struct Follower {
    pts: Vec<[f32; 3]>,
    at: usize,
    /// a waypoint counts as reached inside this horizontal distance
    pub reach: f32,
}

impl Follower {
    pub fn new(path: &Path) -> Follower {
        Follower { pts: path.nodes.iter().map(|n| n.pos).collect(), at: 0, reach: 40.0 }
    }
    pub fn done(&self) -> bool {
        self.at >= self.pts.len()
    }
    /// The point to head for from (x, y); skips the waypoints already reached. The last one is reached at `last_reach`.
    pub fn target(&mut self, x: f32, y: f32, last_reach: f32) -> Option<[f32; 3]> {
        while self.at < self.pts.len() {
            let p = self.pts[self.at];
            let d2 = (p[0] - x) * (p[0] - x) + (p[1] - y) * (p[1] - y);
            let r = if self.at + 1 == self.pts.len() { last_reach } else { self.reach };
            if d2 <= r * r {
                self.at += 1;
            } else {
                return Some(p);
            }
        }
        None
    }
}

/// The engine's path steering (`MovementAgentPathFollowerStandard`; the FollowPathToParameter state `FUN_14118AF60` and its direction `FUN_14118B530`): the actor keeps a
/// parameter along its path (the closest point on the path to the actor), looks ahead along the path by its distance from that point, and heads along a blend of
/// the direction to that lookahead point and the path's tangent there: `t = |lookahead - actor| / (2 x radius)` clamped to [0, 1], `dir = unit(to lookahead) x t + tangent x (1 - t)`.
/// On the path it follows the tangent; off it, it returns to the path. It does not aim at nodes, so it does not cut the corners the smoother left room around.
/// The path here is the polyline of the smoothed nodes (the engine's is a Hermite curve through them with tangents; the nodes' tangents are not decoded, so a segment's
/// direction is the tangent, and at a node the mean of the two).
fn len2(a: f32, b: f32) -> f32 {
    (a * a + b * b).sqrt()
}

/// (r989, 12-24) `SK_PATH_NODE_UNDER` (default on; `0`: off): see `Pursuit::project`.
pub fn node_under_on() -> bool {
    match NODE_UNDER.load(std::sync::atomic::Ordering::Relaxed) {
        1 => false,
        2 => true,
        _ => std::env::var("SK_PATH_NODE_UNDER").map_or(true, |v| v.trim() != "0"), // (r989, 12-24)
    }
}
static NODE_UNDER: std::sync::atomic::AtomicU8 = std::sync::atomic::AtomicU8::new(0);
/// (r989, tests) force `node_under_on` (None: the environment's).
pub fn set_node_under(v: Option<bool>) {
    NODE_UNDER.store(match v { None => 0, Some(false) => 1, Some(true) => 2 }, std::sync::atomic::Ordering::Relaxed);
}
/// How near a node in plan he is at it (units; `project`'s own test is 10 in 3D).
const NODE_AT: f32 = 5.0;

#[derive(Clone, Debug)]
pub struct Pursuit {
    pts: Vec<[f32; 3]>,
    /// the cumulative length at each point
    cum: Vec<f32>,
    /// the parameter: arc length along the path of the closest point found so far
    s: f32,
    radius: f32,
}

impl Pursuit {
    pub fn new(path: &Path, radius: f32) -> Pursuit {
        let pts: Vec<[f32; 3]> = path.nodes.iter().map(|n| n.pos).collect();
        let mut cum = vec![0.0f32];
        for w in pts.windows(2) {
            let l = len2(w[1][0] - w[0][0], w[1][1] - w[0][1]);
            cum.push(cum.last().unwrap() + l);
        }
        Pursuit { pts, cum, s: 0.0, radius }
    }

    pub fn length(&self) -> f32 {
        *self.cum.last().unwrap_or(&0.0)
    }

    fn at(&self, s: f32) -> ([f32; 3], [f32; 2]) {
        let s = s.clamp(0.0, self.length());
        let i = match self.cum.iter().position(|&c| c > s) {
            Some(0) | None => self.pts.len().saturating_sub(2),
            Some(k) => k - 1,
        };
        let (a, b) = (self.pts[i], self.pts[i + 1]);
        let l = self.cum[i + 1] - self.cum[i];
        let u = if l > 0.0 { (s - self.cum[i]) / l } else { 0.0 };
        let p = [a[0] + (b[0] - a[0]) * u, a[1] + (b[1] - a[1]) * u, a[2] + (b[2] - a[2]) * u];
        let d = if l > 0.0 { [(b[0] - a[0]) / l, (b[1] - a[1]) / l] } else { [0.0, 0.0] };
        (p, d)
    }

    /// The closest point of the path to `p` at or after the parameter reached (the actor does not go back). `FUN_1411243B0` (decompiled,
    /// r945): from the segment the parameter is on, each segment's closest point by the 3D distance (`FUN_141123DD0`), a later one taken at
    /// the same distance; no segment is looked at after one that comes within 10 units.
    fn project(&mut self, p: [f32; 3]) {
        let mut best = (f32::MAX, self.s);
        for i in 0..self.pts.len() - 1 {
            if self.cum[i + 1] < self.s {
                continue;
            }
            let (a, b) = (self.pts[i], self.pts[i + 1]);
            let d = [b[0] - a[0], b[1] - a[1], b[2] - a[2]];
            let (l2, l) = (d[0] * d[0] + d[1] * d[1] + d[2] * d[2], self.cum[i + 1] - self.cum[i]);
            // (no further back on its segment than the parameter)
            let from = if l > 0.0 { ((self.s - self.cum[i]) / l).clamp(0.0, 1.0) } else { 0.0 };
            let u = if l2 > 0.0 { (((p[0] - a[0]) * d[0] + (p[1] - a[1]) * d[1] + (p[2] - a[2]) * d[2]) / l2).clamp(from, 1.0) } else { 0.0 };
            let q = [a[0] + u * d[0] - p[0], a[1] + u * d[1] - p[1], a[2] + u * d[2] - p[2]];
            let dist = (q[0] * q[0] + q[1] * q[1] + q[2] * q[2]).sqrt();
            if dist <= best.0 {
                best = (dist, self.cum[i] + u * l);
            }
            if best.0 < 10.0 {
                break;
            }
        }
        self.s = best.1.max(self.s);
        // (r989, SK_PATH_NODE_UNDER) at a node in plan, with the navmesh well over or under the ground he stands on: he has reached it. By the
        // 3D distance alone the point short of it stays the closest, and he walks at that node for good (000977F9 at Helgen's exit: 1.6
        // units from a node 18 over her feet). A stand-in: the engine's body and its mesh share one ground; ours stands on the server's.
        let i = self.node();
        if node_under_on() && i + 1 < self.pts.len() && self.cum[i] > self.s {
            let n = self.pts[i];
            if len2(n[0] - p[0], n[1] - p[1]) < NODE_AT && (n[2] - p[2]).abs() > 10.0 {
                self.s = self.cum[i];
            }
        }
    }

    /// (r945) The closest point found so far (the follower's +0xD4).
    pub fn closest(&self) -> [f32; 3] {
        self.at(self.s).0
    }

    /// (r945) The node the closest point found so far is on its way to.
    pub fn node(&self) -> usize {
        self.cum.iter().position(|&c| c > self.s).unwrap_or(self.pts.len().saturating_sub(1))
    }

    /// (r945) The path's last node.
    pub fn last(&self) -> usize {
        self.pts.len().saturating_sub(1)
    }

    /// (r945) How much of the path is left after the closest point found so far.
    pub fn left(&self) -> f32 {
        self.length() - self.s
    }

    pub fn done(&self, x: f32, y: f32, reach: f32) -> bool {
        let e = self.pts.last().map(|p| len2(p[0] - x, p[1] - y)).unwrap_or(0.0);
        e <= reach
    }

    /// The unit heading (x, y) from `p`, or None at the end of the path.
    pub fn heading(&mut self, p: [f32; 3]) -> Option<[f32; 2]> {
        let (x, y) = (p[0], p[1]);
        if self.pts.len() < 2 {
            return None;
        }
        self.project(p);
        let (p0, _) = self.at(self.s);
        let d = len2(p0[0] - x, p0[1] - y);
        let (pt, tan) = self.at(self.s + d);
        let (vx, vy) = (pt[0] - x, pt[1] - y);
        let dist = len2(vx, vy);
        let t = if dist <= 0.1 {
            return Some(tan);
        } else {
            (dist / (self.radius * 2.0)).clamp(0.0, 1.0)
        };
        let (ux, uy) = (vx / dist, vy / dist);
        let (hx, hy) = (ux * t + tan[0] * (1.0 - t), uy * t + tan[1] * (1.0 - t));
        let l = len2(hx, hy);
        if l < 1e-6 {
            Some(tan)
        } else {
            Some([hx / l, hy / l])
        }
    }
}

/// What a walking *player* (a gym bot) does at a closed door on its way: it does not go through it, it presses Activate on it, as
/// a human would, and waits for it to open. This is the bot's behaviour, not the engine's: the engine's NPC follower finds a
/// door in front of it with a periodic probe (`FUN_140666180`: every `fINIDetectDoorsForPathingTime` (0.5 s, x0.8..1.2) a box in
/// front of the actor is tested for a hinged DOOR reference) but where it then opens the door was not found in the exe (AI.md
/// 7.2), so NPCs do not open doors in the sim yet. The open goes through the sim's own Activate input (`Why::Locked`, `Busy`,
/// races and every screen as for a player).
pub struct Doorman {
    last: Option<(crate::state::Vec3, crate::state::Tick)>,
    /// a door the bot pressed and is waiting on
    pub waiting_until: crate::state::Tick,
    /// doors that refused (locked): the bot gives up on this route
    pub refused: Vec<crate::state::EntityId>,
}

/// A bot is blocked when it has moved less than this in `WINDOW` ticks while it wants to move.
const STUCK_DIST: f32 = 6.0;
const WINDOW: crate::state::Tick = 27;
/// A door counts as "in front" within this distance and in the half-plane of the heading.
const DOOR_AHEAD: f32 = 150.0;

impl Doorman {
    pub fn new() -> Doorman {
        Doorman { last: None, waiting_until: 0, refused: Vec::new() }
    }

    /// Call once per tick while the bot walks. Returns the door to press Activate on, if the bot is stuck at a closed one.
    pub fn door_to_press(&mut self, state: &crate::state::State, me: crate::state::EntityId, heading: [f32; 2]) -> Option<crate::state::EntityId> {
        use crate::state::{flag, Kind};
        let e = state.entities.get(&me)?;
        let now = state.tick;
        if now < self.waiting_until {
            self.last = Some((e.pos, now));
            return None;
        }
        let (p0, t0) = *self.last.get_or_insert((e.pos, now));
        if now < t0 + WINDOW {
            return None;
        }
        let (mx, my) = (e.pos.x - p0.x, e.pos.y - p0.y);
        let moved = (mx * mx + my * my).sqrt();
        self.last = Some((e.pos, now));
        if moved >= STUCK_DIST {
            return None;
        }
        let mut best: Option<(f32, crate::state::EntityId)> = None;
        for d in state.entities.values().filter(|d| d.kind == Kind::Door && !d.has(flag::OPEN) && !self.refused.contains(&d.id)) {
            let (dx, dy) = (d.pos.x - e.pos.x, d.pos.y - e.pos.y);
            let dist = (dx * dx + dy * dy).sqrt();
            if dist <= DOOR_AHEAD && dx * heading[0] + dy * heading[1] > 0.0 && best.map_or(true, |b| dist < b.0) {
                best = Some((dist, d.id));
            }
        }
        let (_, id) = best?;
        // a locked door opens for a player holding its lock's key (TESObjectDOOR::Activate, INTERACTION.md section 5; items.rs)
        let has_key = state.ext.items.keys.get(&id).is_some_and(|k| state.ext.items.count(me, *k) > 0);
        if state.entities[&id].has(flag::LOCKED) && !has_key {
            self.refused.push(id);
            return None;
        }
        self.waiting_until = now + crate::sim::DOOR_BUSY_TICKS + 27;
        Some(id)
    }
}

impl Default for Doorman {
    fn default() -> Self {
        Self::new()
    }
}

/// The engine NPC follower's door probe (`FUN_140666180`, AI.md 7.3). Every `fINIDetectDoorsForPathingTime` (0.5 s) times a
/// per-actor draw in 0.8..1.2 a box in front of the actor is tested for a closed hinged DOOR; the one found is opened through the
/// door's own Activate with the actor as activator (the `MovementMessageActivateDoor` handler `FUN_14060AC20` calls
/// `TESObjectREFR::Activate(door, actor)`, `FUN_1402A8300`). In the sim that is the normal Activate input, so locks, `Busy`
/// and every screen behave as for a player. NOT decompiled: the call that hands the probe's door to that handler (a stub
/// in the exe); it is taken to be the activate above.
#[derive(Clone, Debug)]
pub struct NpcDoorProbe {
    next: crate::state::Tick,
    waiting_until: crate::state::Tick,
}

/// Box half-extents (width, depth, height) of an actor, from its bounds and scale, as the engine sizes the probe.
pub fn probe_box(width: f32, depth: f32, height: f32, scale: f32) -> [f32; 3] {
    let mut y = depth * scale;
    if depth <= height {
        y *= 2.5;
    }
    [width * 0.5 * scale, y, height * scale]
}

impl NpcDoorProbe {
    pub fn new() -> NpcDoorProbe {
        NpcDoorProbe { next: 0, waiting_until: 0 }
    }

    /// `draw` is a uniform 0..1 from the actor's own rng stream. Returns the door to activate.
    pub fn door_to_open(
        &mut self,
        state: &crate::state::State,
        me: crate::state::EntityId,
        heading: [f32; 2],
        half: [f32; 3],
        draw: f32,
    ) -> Option<crate::state::EntityId> {
        use crate::state::{flag, Kind};
        let now = state.tick;
        if now < self.next || now < self.waiting_until {
            return None;
        }
        self.next = now + ((0.5 * (0.8 + 0.4 * draw)) * crate::sim::TICK_HZ as f32).ceil() as crate::state::Tick;
        let e = state.entities.get(&me)?;
        let mut best: Option<(f32, crate::state::EntityId)> = None;
        for d in state.entities.values().filter(|d| d.kind == Kind::Door && !d.has(flag::OPEN) && !d.has(flag::DISABLED)) {
            let (dx, dy) = (d.pos.x - e.pos.x, d.pos.y - e.pos.y);
            let along = dx * heading[0] + dy * heading[1];
            let across = dx * -heading[1] + dy * heading[0];
            // the box starts at the actor and reaches 2 x depth ahead (centred one depth ahead)
            if along >= 0.0 && along <= 2.0 * half[1] && across.abs() <= half[0] + 40.0 && (d.pos.z - e.pos.z).abs() <= half[2]
                && best.map_or(true, |b| along < b.0)
            {
                best = Some((along, d.id));
            }
        }
        let (_, id) = best?;
        // a locked door is no way through, unless the actor holds its key: TESObjectDOOR::Activate unlocks it for a key holder
        // (INTERACTION.md 5; the features' `unlock`, items.rs), an NPC as a player (mq-run round 154: Delphine's 000990DF, the
        // wardrobe 00093BCD down to the inn's cellar)
        if state.entities[&id].has(flag::LOCKED) && !crate::features::FEATURES.iter().any(|f| f.unlock.is_some_and(|h| h(state, me, id))) {
            return None;
        }
        self.waiting_until = now + crate::sim::DOOR_BUSY_TICKS;
        Some(id)
    }
}

impl Default for NpcDoorProbe {
    fn default() -> Self {
        Self::new()
    }
}

/// How far from a door's reference (its panel's middle) a body is clear of the panel's swing: the panel's length from the
/// hinge (FarmhouseAnimDoor02: 96, AI.md 7.3 Swing) plus the body's radius. Inside the activation reach (sim::ACTIVATE_REACH 180).
pub const DOOR_CLEAR: f32 = 96.0 + crate::phys::BODY_R;
/// How far an NPC that never went through (it turned back) is from the door before it shuts it anyway.
pub const DOOR_LEFT: f32 = 140.0;

#[derive(Clone, Debug, PartialEq)]
struct Behind {
    door: crate::state::EntityId,
    /// the NPC's heading when it pressed (unit, x y): "through" is measured along it from the door
    heading: [f32; 2],
    at: crate::state::Tick,
    seen_open: bool,
    tries: u8,
}

/// The doors the sim's NPCs opened on their walks, each shut again by the NPC that opened it (mq-run round 341b).
///
/// NOT DECOMPILED: observed in batch-1205-0009 (gym scene lock-on-load, run 3659c6e3-1). Every game's engine NPC had the inn
/// door 000E3A79 shut again after walking through it (the server: "every game shows 0, the server's ledger 1: the server's
/// model is wrong (a missing rule)"), while the sim's door stayed open for good. The engine's call that shuts a door behind an
/// actor is not found in docs/re (AI.md 7.3 has the detection and the opening Activate only). The rule here is the simplest
/// one the evidence supports: the NPC that opened a closed door with its own Activate presses Activate on it again (the same
/// toggle, the same reach, Busy and every screen as any Activate) once it is through the doorway and clear of the panel's
/// swing (`DOOR_CLEAR` from the door, past it along the heading it opened it on), or `DOOR_LEFT` from it on any side (it turned
/// back); out of its reach by then, the server shuts the door itself (a Flag input). A door someone else opened is not this rule's: only an NPC's own opening is remembered, and a door somebody shut in
/// between is forgotten. A lock the NPC's key undid stays undone (the engine relocks by package flags, not decompiled).
#[derive(Clone, Debug, Default, PartialEq)]
pub struct DoorsBehind {
    open: std::collections::BTreeMap<crate::state::EntityId, Behind>,
}

impl DoorsBehind {
    pub fn is_empty(&self) -> bool {
        self.open.is_empty()
    }

    /// One update (the brain's cadence). `inputs` are this update's decisions: an NPC's Activate of a closed door in them is
    /// remembered; the Activates that shut the remembered doors are appended.
    pub fn tick(&mut self, state: &crate::state::State, inputs: &mut Vec<crate::input::InputKind>) {
        use crate::input::InputKind;
        use crate::state::{flag, Kind};
        let now = state.tick;
        let mut shut = Vec::new();
        self.open.retain(|npc, b| {
            let (Some(e), Some(d)) = (state.entities.get(npc), state.entities.get(&b.door)) else { return false };
            if e.has(flag::DEAD) {
                return false;
            }
            if !d.has(flag::OPEN) {
                // not open yet (the press is still on its way), or shut by someone since, or the press was refused
                return !b.seen_open && now <= b.at + crate::sim::DOOR_BUSY_TICKS;
            }
            b.seen_open = true;
            if now < d.ai.until {
                return true; // still swinging (Busy)
            }
            let (dx, dy) = (e.pos.x - d.pos.x, e.pos.y - d.pos.y);
            let dist = (dx * dx + dy * dy).sqrt();
            let along = dx * b.heading[0] + dy * b.heading[1];
            if (along > crate::phys::BODY_R && dist >= DOOR_CLEAR) || dist >= DOOR_LEFT {
                if dist <= crate::sim::ACTIVATE_REACH && b.tries < 3 {
                    b.tries += 1;
                    shut.push(InputKind::Activate { entity: *npc, target: b.door });
                    return true; // (forgotten once the door is seen shut; a refused press is tried again)
                }
                // out of its reach by now (it walked off while the door swung open), or its presses were refused: the door is
                // shut by the server itself (the Flag input), so a door an NPC opened is never left open after it has gone
                shut.push(InputKind::Flag { entity: b.door, flag: flag::OPEN, on: false });
                return false;
            }
            true
        });
        for i in inputs.iter() {
            if let InputKind::Activate { entity, target } = i {
                let (Some(e), Some(d)) = (state.entities.get(entity), state.entities.get(target)) else { continue };
                if e.kind == Kind::Npc && d.kind == Kind::Door && !d.has(flag::OPEN) && !self.open.contains_key(entity) {
                    self.open.insert(*entity, Behind { door: *target, heading: [crate::dmath::sin(e.yaw), crate::dmath::cos(e.yaw)], at: now, seen_open: false, tries: 0 });
                }
            }
        }
        inputs.extend(shut);
    }
}
