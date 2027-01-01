//! Helgen's carts moved by the server (gym/mq-run-16; `--server-carts`, off by default): the first step toward the server
//! deciding MQ101's specific-actor stages (8, 9, 20, 22, 25, 26, 30, 32, 37, 40, 99) itself, not from an owner game's horse.
//!
//! The decision (round 15): a cart is a server-moved actor carrying its riders at fixed seat offsets; the games draw it.
//! - **The horse** runs its MQ101 alias package on the server: the first package of its alias stack (bindings `AK`) whose
//!   conditions hold on the server's stages (the engine's top-down pick; a condition the server cannot read refuses the pick).
//!   MQ101's cart horses' packages are Patrols (template 0001722F, `MQ101CartHorse{1,2}Patrol{1..5}`): the route is the
//!   patrol's start reference and its linked references (sk-sim ai/patrol.rs `build`, SE 41530; not repeatable: parameter 2
//!   is false in every one), and the walk between nodes is a navmesh route (gamedata/navmesh.rs `route`). A leg with no
//!   navmesh under it is walked straight and counted (`off_mesh`), never hidden.
//! - **The pace** is the package's preferred speed (PKDT byte 6, Skyrim.esm: `PATROL_SPEEDS`) on Horse_Default_MT 0001CF24
//!   (movement.txt SPED: forward walk 125.11, run 450 units/s): walk, run, or the fast walk `walk + (run - walk) *
//!   fFastWalkInterpolationBetweenWalkAndRun` (0.25; the engine's 0x1405F5CB0: walk from vfunc +0x780, run from +0x768) = 206.3.
//!   Every Patrol1 of the ride is a fast walk, the later legs a walk (round 24: the ride at 125.11 throughout set 20 at 169 s and 40
//!   at 251 s headless against the host engine's 98 s and 194 s, batch-1123-0009). Jog (1) is in none of these packages: not read.
//!   NOT decompiled for these horses: the cart horses' race (000DE505) taking another movement type.
//! - **The cart** is rigid on its horse: its offset in the horse's frame is the one the two placed references have
//!   (world.txt), and **the riders** sit at the cart's seats (story.rs SET_PIECES `taken`, vehicle-local x right, y forward)
//!   at the seat height, in the order the story seats them (`Actor.SetVehicle <rider> <cart>`), turning with the horse.
//! - The bodies (horse, cart, riders) go to the story's NPC trigger volumes (main.rs `tick_npc_triggers`), so a horse crossing
//!   its box runs defaultSetStageTRIGSpecificActor (GetActorBase == TriggerActor) on the server.
//!
//! Not here yet: the games drawing the server's cart (they still run their own horses: with the flag on, both the server's
//! horse and an owner's report can set a stage; the first wins), the patrol's idles at nodes, the horse's turn rate.
use crate::gamedata::navmesh::Navmeshes;
use sk_sim::packages::Packages;
use std::collections::BTreeMap;

/// MQ101 Unbound.
pub const MQ101: u32 = 0x0003_372B;
/// Patrol (the package template).
pub const PATROL_TEMPLATE: u32 = 0x0001_722F;
/// Horse_Default_MT 0001CF24's forward walk (units/s).
pub const HORSE_WALK: f32 = 125.11;
/// Horse_Default_MT 0001CF24's forward run (units/s).
pub const HORSE_RUN: f32 = 450.0;
/// fFastWalkInterpolationBetweenWalkAndRun (SkyrimVR.exe 1.4.15, 0x141E97090; Skyrim.esm does not override it).
pub const FAST_WALK_MIX: f32 = 0.25;

/// The ride's packages' preferred speed (PKDT byte 6 in Skyrim.esm; 0 walk, 1 jog, 2 run, 3 fast walk): the cart horses' and the
/// lead horses' riders' MQ101 Patrols. packages.txt does not carry it (a later export may); read with a PACK walk of the ESM.
pub const PATROL_SPEEDS: &[(u32, u8)] = &[
    (0x000B_9E1C, 3), // MQ101CartHorse1Patrol1
    (0x000C_28D5, 0), // MQ101CartHorse1Patrol2
    (0x000B_B981, 0), // MQ101CartHorse1Patrol3
    (0x000B_F473, 0), // MQ101CartHorse1Patrol4
    (0x000B_F475, 0), // MQ101CartHorse1Patrol5
    (0x000B_F477, 3), // MQ101CartHorse2Patrol1
    (0x000C_28D7, 0), // MQ101CartHorse2Patrol2
    (0x000B_F47A, 0), // MQ101CartHorse2Patrol3
    (0x000B_F47B, 0), // MQ101CartHorse2Patrol4
    (0x000B_F47C, 0), // MQ101CartHorse2Patrol5
    (0x0008_4069, 3), // MQ101HadvarPatrol1
    (0x000C_28D6, 0), // MQ101HadvarPatrol2
    (0x0008_406A, 0), // MQ101HadvarPatrol3
    (0x000C_1F81, 0), // MQ101HadvarPatrol4
    (0x000A_9DC6, 3), // MQ101TulliusPatrol1
    (0x0008_4059, 0), // MQ101TulliusPatrol3
];

/// A horse's pace on `package` (units/s): its preferred speed on Horse_Default_MT. A package not in the table walks.
pub fn pace(package: u32) -> f32 {
    match PATROL_SPEEDS.iter().find(|p| p.0 == package).map_or(0, |p| p.1) {
        2 => HORSE_RUN,
        3 => HORSE_WALK + (HORSE_RUN - HORSE_WALK) * FAST_WALK_MIX,
        _ => HORSE_WALK,
    }
}
/// A seated rider's height above the cart's origin (story.rs SET_PIECES `seat_height`, measured for the player's seat).
pub const SEAT_HEIGHT: f32 = 173.0;
/// How close a node counts as reached (sk-sim patrol.rs node_radius: an XMarker with radius 0 is 35).
const NODE_RADIUS: f32 = 35.0;

/// MQ101's carts: (the horse's alias, the horse, the cart, the cart's seats). The horse pulling each cart is the nearest cart
/// horse at their placement (world.txt: 000B9DF2 is 210 units from 000B9DF3, 000BB971 415 from 000BB970).
pub const HELGEN: &[(i32, u32, u32, &[[f32; 2]])] = &[
    (93, 0x000B_9DF2, 0x000B_9DF3, &[[-15.0, -68.0], [15.0, -68.0], [-15.0, 20.0], [15.0, 20.0], [0.0, 75.0]]),
    (94, 0x000B_B971, 0x000B_B970, &[[15.0, -68.0], [-15.0, 20.0], [15.0, 20.0], [0.0, 75.0]]),
];

#[derive(Clone, Debug, PartialEq)]
pub struct Rider {
    pub form: u32,
    /// cart-local (x right, y forward, z up)
    pub seat: [f32; 3],
}

#[derive(Clone, Debug)]
pub struct Cart {
    pub horse: u32,
    pub cart: u32,
    pub space: u32,
    pub pos: [f32; 3],
    /// the engine's heading (radians from +y, clockwise seen from above)
    pub heading: f32,
    /// the cart's origin in the horse's frame (x right, y forward, z up)
    pub hitch: [f32; 3],
    seats: Vec<[f32; 2]>,
    pub riders: Vec<Rider>,
    /// the alias package it runs (0: none decided)
    pub package: u32,
    /// the patrol's nodes and the walk through them
    pub nodes: Vec<u32>,
    path: Vec<[f32; 3]>,
    next: usize,
    /// legs walked straight for want of a navmesh route
    pub off_mesh: usize,
    /// (r858, `SK_CART_TRAIL`) where the horse has been, back to its cart's length: the cart follows the horse's track
    trail: Vec<[f32; 3]>,
}

/// (r858) `SK_CART_TRAIL` (default on; `0` off): a cart's heading is its horse's track over the cart's length (the cart trails its horse
/// through a bend, as a towed cart does), not the direction of the walk's next point. Off, the cart turned the whole angle of a navmesh
/// corner in one step: its far end and its riders jumped up to 330 units in a quarter second in every game (own_carts.rs, the real ride's
/// riders 000654F0/F6 at 307-325 units a tick).
pub fn trail_on() -> bool {
    std::env::var("SK_CART_TRAIL").map_or(true, |v| v.trim() != "0")
}

/// A track's point `back` units behind its end (flat distance), interpolated; None when the track is shorter.
pub fn track_back(track: &[[f32; 3]], back: f32) -> Option<[f32; 3]> {
    let mut left = back;
    for w in track.windows(2).rev() {
        let (a, b) = (w[0], w[1]);
        let d = (b[0] - a[0]).hypot(b[1] - a[1]);
        if d >= left && d > 1e-3 {
            let f = left / d;
            return Some([b[0] + (a[0] - b[0]) * f, b[1] + (a[1] - b[1]) * f, b[2] + (a[2] - b[2]) * f]);
        }
        left -= d;
    }
    None
}

/// A point in a frame turned by `heading`, put at `origin`.
pub fn local_to_world(origin: [f32; 3], heading: f32, local: [f32; 3]) -> [f32; 3] {
    let (s, c) = heading.sin_cos();
    // forward is (sin h, cos h); right is (cos h, -sin h)
    [origin[0] + local[0] * c + local[1] * s, origin[1] - local[0] * s + local[1] * c, origin[2] + local[2]]
}

fn world_to_local(origin: [f32; 3], heading: f32, p: [f32; 3]) -> [f32; 3] {
    let (s, c) = heading.sin_cos();
    let (dx, dy) = (p[0] - origin[0], p[1] - origin[1]);
    [dx * c - dy * s, dx * s + dy * c, p[2] - origin[2]]
}

impl Cart {
    /// A cart at its placement: the horse at `horse_at` facing `heading`, the cart at `cart_at`.
    pub fn new(horse: u32, cart: u32, space: u32, horse_at: [f32; 3], heading: f32, cart_at: [f32; 3], seats: &[[f32; 2]]) -> Cart {
        Cart {
            horse,
            cart,
            space,
            pos: horse_at,
            heading,
            hitch: world_to_local(horse_at, heading, cart_at),
            seats: seats.to_vec(),
            riders: Vec::new(),
            package: 0,
            nodes: Vec::new(),
            path: Vec::new(),
            next: 0,
            off_mesh: 0,
            // (the track starts a cart's length straight behind the horse, so the first steps keep the placed heading)
            trail: {
                let len = world_to_local(horse_at, heading, cart_at);
                let len = len[0].hypot(len[1]);
                vec![[horse_at[0] - len * heading.sin(), horse_at[1] - len * heading.cos(), horse_at[2]], horse_at]
            },
        }
    }

    /// The cart's length: its origin's distance from the horse's (0: a lead horse, no cart).
    pub fn length(&self) -> f32 {
        self.hitch[0].hypot(self.hitch[1])
    }

    /// The story seats `rider` on this cart: the next free seat (none left: not seated, false).
    pub fn seat(&mut self, rider: u32) -> bool {
        if self.riders.iter().any(|r| r.form == rider) {
            return true;
        }
        let Some(s) = self.seats.get(self.riders.len()) else { return false };
        self.riders.push(Rider { form: rider, seat: [s[0], s[1], SEAT_HEIGHT] });
        true
    }

    /// Where the cart's origin is now.
    pub fn cart_pos(&self) -> [f32; 3] {
        local_to_world(self.pos, self.heading, self.hitch)
    }

    /// Where `rider` sits now.
    pub fn rider_pos(&self, rider: &Rider) -> [f32; 3] {
        local_to_world(self.cart_pos(), self.heading, rider.seat)
    }

    /// Start a patrol along `nodes` (references at `at`): the walk from where the horse stands through every node, each leg a
    /// navmesh route when `nav` has one.
    pub fn start_patrol(&mut self, package: u32, nodes: Vec<(u32, [f32; 3])>, nav: Option<&Navmeshes>) {
        self.package = package;
        self.nodes = nodes.iter().map(|n| n.0).collect();
        self.path.clear();
        self.next = 0;
        let mut from = self.pos;
        for &(_, node) in &nodes {
            // a node off the navmesh (Helgen's gate, the square's markers): the walk goes to the navmesh nearest it, as a
            // package's target off the mesh is reached at its closest navmesh point
            let to = nav.map_or(node, |n| on_mesh(n, self.space, node).unwrap_or(node));
            match nav.and_then(|n| n.route(self.space, 0, from, to, 64.0, 20_000)) {
                Some(r) if !r.is_empty() => self.path.extend(r.into_iter().skip(1)),
                _ => {
                    self.off_mesh += 1;
                    self.path.push(to);
                }
            }
            from = to;
        }
    }

    /// (r858) The walk this patrol takes from where the horse stood (navmesh points, the last one the last node's).
    pub fn walk(&self) -> &[[f32; 3]] {
        &self.path
    }

    /// The patrol has reached its last node (or has none).
    pub fn arrived(&self) -> bool {
        self.next >= self.path.len()
    }

    /// Walk `dt` seconds at `speed`: toward the next point of the path, turning to face it.
    pub fn tick(&mut self, dt: f32, speed: f32) {
        let mut left = (dt * speed).max(0.0);
        while left > 0.0 && self.next < self.path.len() {
            let to = self.path[self.next];
            let (dx, dy, dz) = (to[0] - self.pos[0], to[1] - self.pos[1], to[2] - self.pos[2]);
            let d = (dx * dx + dy * dy).sqrt();
            let last = self.next + 1 == self.path.len();
            if d <= if last { NODE_RADIUS.min(left) } else { left } {
                self.pos = to;
                if d > 1e-3 {
                    self.heading = dx.atan2(dy);
                }
                left -= d;
                self.next += 1;
                continue;
            }
            let k = left / d;
            self.pos = [self.pos[0] + dx * k, self.pos[1] + dy * k, self.pos[2] + dz * k];
            self.heading = dx.atan2(dy);
            left = 0.0;
        }
        // (r858) a cart trails its horse: the heading is the track's over the cart's length (a lead horse, no cart: as walked)
        let len = self.length();
        if len < 1.0 || !trail_on() {
            return;
        }
        if self.trail.last().is_none_or(|l| (l[0] - self.pos[0]).hypot(l[1] - self.pos[1]) > 1e-3) {
            self.trail.push(self.pos);
        }
        if let Some(b) = track_back(&self.trail, len) {
            if (self.pos[0] - b[0]).hypot(self.pos[1] - b[1]) > 1.0 {
                self.heading = (self.pos[0] - b[0]).atan2(self.pos[1] - b[1]);
            }
            // (keep the track to the cart's length and a little: bounded)
            let mut keep = 0.0;
            let mut cut = 0;
            for i in (1..self.trail.len()).rev() {
                keep += (self.trail[i][0] - self.trail[i - 1][0]).hypot(self.trail[i][1] - self.trail[i - 1][1]);
                if keep > len + 64.0 {
                    cut = i - 1;
                    break;
                }
            }
            self.trail.drain(..cut);
        }
    }

    /// The bodies the trigger volumes see: the horse, the cart, the riders (form, space, feet).
    pub fn bodies(&self) -> Vec<(u32, u32, [f32; 3])> {
        let mut v = vec![(self.horse, self.space, self.pos), (self.cart, self.space, self.cart_pos())];
        v.extend(self.riders.iter().map(|r| (r.form, self.space, self.rider_pos(r))));
        v
    }
}

/// `p` itself when the navmesh is under it, else the nearest triangle's centre within 256 units (None: no navmesh near).
pub fn on_mesh(nav: &Navmeshes, space: u32, p: [f32; 3]) -> Option<[f32; 3]> {
    if let Some((_, _, z)) = nav.locate(space, 0, p, 200.0) {
        return Some([p[0], p[1], z]);
    }
    let d2 = |q: &[f32; 3]| (q[0] - p[0]).powi(2) + (q[1] - p[1]).powi(2) + (q[2] - p[2]).powi(2);
    nav.triangles_near(space, 0, p, 256.0).into_iter().map(|t| t.2).filter(|q| d2(q) <= 256.0 * 256.0).min_by(|a, b| d2(a).total_cmp(&d2(b)))
}

/// The patrol's route from its start reference, following each node's linked reference (`link`), as the engine builds it.
pub fn patrol_nodes(start: u32, link: &dyn Fn(u32) -> Option<u32>, place: &dyn Fn(u32) -> Option<[f32; 3]>) -> Vec<(u32, [f32; 3])> {
    let route = sk_sim::ai::patrol::build(start, link, false);
    route.nodes.into_iter().filter_map(|n| place(n).map(|p| (n, p))).collect()
}

/// The engine's pick from an alias stack: the first package whose conditions hold on `stages` (quest -> current stage). Err:
/// a condition the server cannot read (the pick is refused, not guessed).
pub fn choose(pk: &Packages, stack: &[u32], actor: u32, stages: &BTreeMap<u32, u16>) -> Result<Option<u32>, String> {
    let wd = sk_sim::worlddata::WorldData::default();
    let cells = BTreeMap::new();
    for &p in stack {
        let Some(pkg) = pk.by_form.get(&p) else { return Err(format!("{p:08X}: not in the server's packages")) };
        let env = sk_sim::worlddata::CondWorld { data: &wd, stages, hour: 12.0, day_of_week: None, raining: None, snowing: None, cells: &cells, missing: Default::default(), facts: None };
        let sol = sk_sim::ai::conditions::Solution { subject: actor, package: p, ..Default::default() };
        let mut rolls = sk_sim::rng::Rolls { seed: 0xca27, entity: actor, stream: sk_sim::rng::stream::AI, tick: 0, n: 0 };
        let ok = sk_sim::ai::conditions::list_true(&pkg.conds, &sol, &env, &mut rolls).map_err(|e| format!("{p:08X}: {e:?}"))?;
        if !env.missing().is_empty() {
            return Err(format!("{p:08X}: its conditions read what the server doesn't know: {}", env.missing().join(", ")));
        }
        if ok {
            return Ok(Some(p));
        }
    }
    Ok(None)
}

/// The patrol's start reference (input 0, a SingleRef `tgt=0,<form>,0`), for a Patrol package.
pub fn patrol_start(pk: &Packages, package: u32) -> Option<u32> {
    let p = pk.by_form.get(&package)?;
    if p.template != PATROL_TEMPLATE {
        return None;
    }
    p.inputs.iter().find(|(id, ty, _)| *id == 0 && ty == "SingleRef").and_then(|(_, _, v)| {
        let mut it = v.trim_start_matches("tgt=").split(',');
        (it.next()? == "0").then_some(())?;
        u32::from_str_radix(it.next()?, 16).ok()
    })
}

/// The MQ101 stages the server sets itself from the new game to the square (the ride, the cell loads, MQ101Scene1, the scene in the square
/// and the drivers' exit idles; server_carts.rs `mq101_the_ride_from_a_new_game_is_the_servers_own_from_10_to_45`): with `--server-carts`
/// a game's report of one is refused (storyauth.rs), so the first to set it is the server's rule.
pub const RIDE_STAGES: &[u16] = &[10, 12, 14, 15, 20, 22, 25, 26, 27, 28, 30, 32, 35, 37, 39, 40, 41, 42, 43, 45, 50];

/// A Helgen patrol node (MQ101CartHorse2Patrol3's start) that has a linked reference in any world.txt with links.
const LINKED_PROBE: u32 = 0x000B_B977;

/// The story's world without linked references (the gym's catalogue, ~/skyrimvr/agent/catalog, is an export from before they were read):
/// they come from the first other world.txt on this machine that has them (simhost `find_catalog`: SK_CELL_CACHE, ~/.cache/sk-allq,
/// ~/sk-allq, ...). The patrols' routes are their nodes' links: without them each patrol is its start node alone. Returns the file and how
/// many references got links; None when the story has them already or no file does.
pub fn heal_links(st: &mut crate::story::Story) -> Option<(std::path::PathBuf, usize)> {
    let linked = |st: &crate::story::Story| st.model().world.refs.get(&LINKED_PROBE).is_some_and(|r| !r.links.is_empty());
    if linked(st) {
        return None;
    }
    let p = crate::simhost::find_catalog("world.txt")?;
    let text = std::fs::read_to_string(&p).ok()?;
    let n = st.add_links(&text);
    // (the same old export lacks the trigger primitives and the start-disabled lines too: the gym passes them as --activate-parents;
    // anything else reading the catalogue, the PC's story suite, takes them from here; inserting one twice is harmless)
    st.add_activate_parents(&text);
    linked(st).then_some((p, n))
}

/// MQ101's lead horses and who rides each: (the rider's alias, the horse's alias, the horse). The specific-actor boxes for MQ101 20, 22,
/// 25, 26 want ActorBase 000654E5 (these horses); a mounted actor's package moves its mount (the engine's rule), so the rider's alias
/// stack decides the walk (Hadvar, alias 1: MQ101HadvarPatrol1..; Tullius, alias 4: MQ101TulliusPatrol1/3). The pairing is the
/// aliases' names (HadvarHorse 115, TulliusHorse 114), not read from the save's mount state (round 19: no XLKR pairs them).
pub const LEADS: &[(i32, i32, u32)] = &[(1, 115, 0x0006_54E1), (4, 114, 0x000A_9DE7)];

/// One body the server walks on MQ101's ride: a cart horse (its own alias stack picks the package, its cart and riders follow) or a
/// lead horse (its rider's stack picks it, the rider in the saddle).
#[derive(Clone, Debug)]
pub struct Unit {
    /// the alias whose stack picks the package (the horse's for a cart, the rider's for a lead horse)
    pub alias: i32,
    pub stack: Vec<u32>,
    /// the rider in the saddle (a lead horse), 0 none
    pub rider: u32,
    pub cart: Cart,
    /// the package's end fragment ran for this run of it
    ended: bool,
}

/// MQ101's ride from Darkwater Crossing into Helgen on the server (`--server-carts`, mq-run round 23): the two carts and the two lead
/// horses, each on the package its alias stack picks from the server's stages (the engine's top-down pick: `choose`), walked along
/// its patrol on the navmesh (`Cart::start_patrol`), its End fragment run when the patrol reaches its last node (MQ101 39 and 41:
/// MQ101CartHorse{2,1}Patrol5), and its body, its cart's and its riders' put where the story reads them (`bodies`) for the
/// specific-actor trigger boxes (MQ101 20-26 the lead horses, 30-40 the cart horses) and the scenes' GetDistance. A package that is
/// not a Patrol (StayOnHorse, a Travel the scene runs) leaves the unit where it stands. The games draw it (the server's NPC stream);
/// none of their engines decides it.
#[derive(Clone, Debug, Default)]
pub struct Ride {
    pub units: Vec<Unit>,
    pk: Option<std::rc::Rc<Packages>>,
    /// (r1126, `to_exit_on`) since when it only stands for the players still in their seats (`park`), and when the story sent them out
    parked: Option<f64>,
    exit_told: Option<f64>,
}

/// (r1126, 12-29) `SK_RIDE_TO_EXIT` (default on; 0: off): MQ101 at 50 parks the ride instead of ending it: the riders and the lead horses are
/// let go as before, the carts' horses stand where they stopped, and the hitches and the players' seat facts last until the story has sent the
/// players out of the cart (54: `Game.PlayerQuickExitCart`). Off: they end at 50, some 7 s before the exit, and a player seated by nothing else
/// has its engine's own place meanwhile, the road's start 15,000 units off, and is let out there (leg 00 on g8, g10 and 3d2bcd08: #1 at
/// (22610,-94854), #2 at (22280,-93916); #2 was knocked down there by its own game's hits).
pub fn to_exit_on() -> bool {
    std::env::var("SK_RIDE_TO_EXIT").map_or(true, |v| v.trim() != "0") // (r1126, 12-29) default on; 0: off
}
/// Seconds the seats last after the exit was sent: each game takes its player off the seat itself when it runs the exit, which came first on the
/// same ordered channel; the seat of another player's body is this fact alone, so it is not kept longer.
pub const EXIT_LAG_S: f64 = 2.0;

/// (r845, 12-18) `SK_RIDE_OWNS_BODIES` (on since batch 455, =0 off): while MQ101's ride lasts, every NPC it streams (the two cart horses and the
/// two lead horses) is the ride's alone: no region (streamnpcs.rs, interiors.rs) and no story puppet (storyactors.rs) takes one, and
/// a region that has one gives it up. Off, the exterior alias region (r628, ff8f6dfe, 12-11: a running quest's alias actor near the
/// party outdoors) takes the cart horses and the riders, and the streamed exterior's region the lead horses: each then runs the actor's
/// package from its start ("holds its placed pose") and streams that place beside the ride's. A game draws the last batch, so its horse,
/// its cart and its player jump between the road and the start, 13,000 units apart at Helgen's gate. Seen since build 423 (56c8fc16);
/// leg 00 passed all the same until SK_TRIG_LOADED_ONLY (5114c645, 12-16), because the horses alone set MQ101 20-50 with no player by.
pub fn owns_bodies_on() -> bool {
    match OWNS_BODIES.load(std::sync::atomic::Ordering::Relaxed) {
        1 => false,
        2 => true,
        _ => std::env::var("SK_RIDE_OWNS_BODIES").map_or(true, |v| v.trim() != "0"), // (r845, 12-18)
    }
}
static OWNS_BODIES: std::sync::atomic::AtomicU8 = std::sync::atomic::AtomicU8::new(0);
/// (r845, r850) `SK_RIDE_OWNS_RIDERS` (default on since r850; 0: off; only with `SK_RIDE_OWNS_BODIES`): the riders (Hadvar, Ralof, Ulfric,
/// Tullius, the soldiers: eleven) are the ride's too: the server's puppets on every screen, streamed in their own seat on the moving
/// cart or in the saddle (`rider_poses`; the root at the seat, as a seated player's: rideseats.rs), their seats told as a fact
/// (`riders_payload`, `shieldkin.ride riders`) so a game draws each on the same frame as its cart. Off, the alias region (r628) has each of
/// them standing where the ride began. (r845 left them to the games' engines, off by default; the owner, 12-18: no game runs a character.)
pub fn owns_riders_on() -> bool {
    owns_bodies_on() && std::env::var("SK_RIDE_OWNS_RIDERS").map_or(true, |v| v.trim() != "0") // (r850, 12-18)
}
/// (r863) `SK_RIDE_ONE_WRITER` (default on; 0: off; only with `SK_RIDE_OWNS_BODIES`): what the ride moves is its alone. (1) A rider an
/// interior-style alias region (r628's exterior alias region) has is let go by it in the ride's own pass (main.rs `ride_takes_its_own`),
/// not a second later at the regions' next offer; (2) the kept list (norun.rs) counts the ride as a driver of every NPC it moves, so a
/// region letting a rider go does not make it "kept" (a second writer). Seen by tools/test/ride_carry.py once the Mac's proof inputs
/// carried furn_mnam.txt (r862): the region could seat Ulfric and the soldiers on MQ101StayInCart, so it held them as the ride left, then
/// norun kept them: "one writer: 0001B131 is streamed by the ride and by a region / the kept (norun.rs)".
pub fn ride_one_writer_on() -> bool {
    owns_bodies_on() && std::env::var("SK_RIDE_ONE_WRITER").map_or(true, |v| v.trim() != "0")
}
/// (r865, 12-20) `SK_RIDE_GIVE_BACK_HELD` (default on; 0: off): an NPC the ride gives back to its region and that waits in the
/// region's adoption queue is the region's from that moment, not "let go": norun.rs does not keep it for the frames until the region's
/// next pass adopts it. Before, the kept list and the region both streamed the lead horses 000654E1 / 000A9DE7 for those frames (a
/// second writer; ride_carry.py's "two writers" on the loaded PC and once on a loaded Mac: KEPT, then "driven by the server after 0.1 s").
pub fn give_back_held_on() -> bool {
    std::env::var("SK_RIDE_GIVE_BACK_HELD").map_or(true, |v| v.trim() != "0") // (r865, 12-20)
}
/// (tests) force `owns_bodies_on` (None: the environment's).
pub fn set_owns_bodies(v: Option<bool>) {
    OWNS_BODIES.store(match v { None => 0, Some(false) => 1, Some(true) => 2 }, std::sync::atomic::Ordering::Relaxed);
}

/// What a tick of the ride did: the package ends whose fragments must run (actor, package), and its log lines.
#[derive(Default, Debug)]
pub struct RideTick {
    pub ended: Vec<(u32, u32)>,
    pub lines: Vec<String>,
}

impl Ride {
    /// The ride from the story's data (MQ101's alias stacks and the placed horses and carts) and the packages' text (packages.txt).
    /// None: MQ101 or a horse is not in the data.
    pub fn new(st: &crate::story::Story, packages_text: &str) -> Option<Ride> {
        Self::with_packages(st, Self::packages(st, packages_text)?)
    }

    /// (r933) The ride's packages (its alias stacks' records in packages.txt): the data's alone, so read before the server serves.
    pub fn packages(st: &crate::story::Story, packages_text: &str) -> Option<std::rc::Rc<Packages>> {
        let b = st.model().bindings.get(&MQ101)?;
        let mut all = Vec::new();
        for alias in HELGEN.iter().map(|h| h.0).chain(LEADS.iter().map(|l| l.0)) {
            all.extend(b.alias_packages.get(&alias)?.iter().copied());
        }
        Some(std::rc::Rc::new(Packages::parse_with(packages_text, &[], &all)))
    }

    /// The ride as the story has its horses and carts now, on its packages (`packages`).
    pub fn with_packages(st: &crate::story::Story, pk: std::rc::Rc<Packages>) -> Option<Ride> {
        let m = st.model();
        let b = m.bindings.get(&MQ101)?;
        let mut units = Vec::new();
        for &(alias, horse, cart, seats) in HELGEN {
            let stack = b.alias_packages.get(&alias)?.clone();
            let (space, at) = st.ref_place(horse)?;
            let (_, cart_at) = st.ref_place(cart)?;
            let heading = m.world.refs.get(&horse).map_or(0.0, |r| r.rot[2]);
            units.push(Unit { alias, stack, rider: 0, cart: Cart::new(horse, cart, space, at, heading, cart_at, seats), ended: false });
        }
        for &(rider_alias, _, horse) in LEADS {
            let stack = b.alias_packages.get(&rider_alias)?.clone();
            let (space, at) = st.ref_place(horse)?;
            let heading = m.world.refs.get(&horse).map_or(0.0, |r| r.rot[2]);
            let rider = m.start_fill(MQ101, rider_alias);
            units.push(Unit { alias: rider_alias, stack, rider, cart: Cart::new(horse, horse, space, at, heading, at, &[]), ended: false });
        }
        Some(Ride { units, pk: Some(pk), ..Default::default() })
    }

    /// (r858) The start reference of one of the ride's Patrol packages (owncarts.rs: the conversation cart's walk, before it starts).
    pub fn patrol_start_of(&self, package: u32) -> Option<u32> {
        patrol_start(self.pk.as_ref()?, package)
    }

    /// (r1126, `to_exit_on`) MQ101 is at 50: only the carts stand on, with nobody of the server's in them, for the players' seats.
    pub fn park(&mut self, now: f64) {
        self.units.retain(|u| u.cart.cart != u.cart.horse);
        for u in &mut self.units {
            u.cart.riders.clear();
        }
        self.parked = Some(now);
    }

    pub fn is_parked(&self) -> bool {
        self.parked.is_some()
    }

    /// (r1126) The story sent the players out of the cart (the first time counts).
    pub fn exit_sent(&mut self, now: f64) {
        self.exit_told.get_or_insert(now);
    }

    /// (r1126) A parked ride is over: the exit was sent `EXIT_LAG_S` ago.
    pub fn done(&self, now: f64) -> bool {
        self.is_parked() && self.exit_told.is_some_and(|t| now - t >= EXIT_LAG_S)
    }

    /// The story seated `rider` on `vehicle` (`Actor.SetVehicle`): a cart's rider keeps its seat on that cart. True: a cart of the ride.
    pub fn seat(&mut self, rider: u32, vehicle: u32) -> bool {
        if self.is_parked() {
            return false; // (r1126: the server's riders are off it)
        }
        self.units.iter_mut().find(|u| u.cart.cart == vehicle && u.cart.cart != u.cart.horse).is_some_and(|u| u.cart.seat(rider))
    }

    /// One step of `dt` seconds with the story's stages as they are: each unit's pick, its walk, its End.
    pub fn tick(&mut self, st: &crate::story::Story, dt: f32) -> RideTick {
        let mut t = RideTick::default();
        let Some(pk) = self.pk.clone() else { return t };
        let Some(stage) = st.stage_of(MQ101) else { return t };
        let stages = BTreeMap::from([(MQ101, stage)]);
        let nav = st.navmesh();
        let m = st.model();
        for u in &mut self.units {
            let actor = u.cart.horse;
            // (a pick the server cannot decide, StayOnHorse's form-type read: the unit stays as it is, said once per package)
            let pick = match choose(&pk, &u.stack, actor, &stages) {
                Ok(p) => p.unwrap_or(0),
                Err(_) => u.cart.package,
            };
            if pick != u.cart.package {
                let start = patrol_start(&pk, pick);
                let link = |r: u32| m.world.refs.get(&r).and_then(|x| x.links.iter().find(|&&(k, _)| k == 0)).map(|&(_, t)| t);
                let place = |r: u32| m.ref_place(r).map(|(_, p)| p);
                let nodes = start.map(|s| patrol_nodes(s, &link, &place)).unwrap_or_default();
                let off_before = u.cart.off_mesh;
                if nodes.is_empty() {
                    // not a Patrol: the unit stands (its package's own walk, a scene's Travel, is not this one's)
                    u.cart.package = pick;
                    u.cart.start_patrol(pick, Vec::new(), None);
                } else {
                    u.cart.start_patrol(pick, nodes, nav);
                }
                u.ended = false;
                t.lines.push(format!(
                    "carts: {actor:08X} (alias {}) on {pick:08X} at MQ101 {stage}: {} nodes{}",
                    u.alias,
                    u.cart.nodes.len(),
                    if u.cart.off_mesh > off_before { format!(", {} legs off the navmesh", u.cart.off_mesh - off_before) } else { String::new() }
                ));
            }
            if u.cart.package == 0 || u.cart.nodes.is_empty() {
                continue;
            }
            u.cart.tick(dt, pace(u.cart.package));
            if u.cart.arrived() && !u.ended {
                u.ended = true;
                t.ended.push((actor, u.cart.package));
                t.lines.push(format!("carts: {actor:08X} reached the end of {:08X}", u.cart.package));
            }
        }
        t
    }

    /// The ride's horses as the server's NPCs (the games' kNpcBatch: every screen shows the server's ride, round 23's plan): per space,
    /// (horse, position, heading, flags 0, furniture 0). The carts are not actors: each game puts a cart at its horse's hitch (`hitches`).
    pub fn stream(&self) -> BTreeMap<u32, Vec<(u32, [f32; 3], f32, u8, u32)>> {
        let mut by: BTreeMap<u32, Vec<_>> = BTreeMap::new();
        for u in &self.units {
            by.entry(u.cart.space).or_default().push((u.cart.horse, u.cart.pos, u.cart.heading, 0u8, 0u32));
            if owns_riders_on() {
                by.entry(u.cart.space).or_default().extend(u.rider_poses().into_iter().map(|(f, p, yaw)| (f, p, yaw, 0u8, 0u32)));
            }
        }
        by
    }

    /// The horses the server drives (`shieldkin.npc server`: never a game's own AI while the ride lasts).
    pub fn horses(&self) -> Vec<u32> {
        self.units.iter().map(|u| u.cart.horse).collect()
    }

    /// (r850) Each rider's seat, a fact while the ride lasts (`shieldkin.ride riders`): `<rider> <cart, or the horse in whose saddle> <x> <y>
    /// <z> <facing in degrees from its heading>;...` in that reference's frame. Empty with the switch off.
    pub fn riders_payload(&self) -> String {
        if !owns_riders_on() {
            return String::new();
        }
        let v: Vec<String> = self.units.iter().flat_map(|u| u.rider_seats().into_iter().map(move |(f, s, d)| format!("{f:08X} {:08X} {:.2} {:.2} {:.2} {d:.1}", u.cart.cart, s[0], s[1], s[2]))).collect();
        v.join(";")
    }

    /// The NPCs the ride has for itself: its horses, and with `SK_RIDE_OWNS_RIDERS` the riders (never a player's own body: MQ101 seats the
    /// player too).
    pub fn moved(&self) -> Vec<u32> {
        let mut v = self.horses();
        if owns_riders_on() {
            let player = crate::papyrus::model::PLAYER_REF;
            v.extend(self.units.iter().flat_map(|u| std::iter::once(u.rider).chain(u.cart.riders.iter().map(|r| r.form))).filter(|&f| f != 0 && f != player));
        }
        v
    }

    /// (r845, `SK_RIDE_OWNS_BODIES`) Is `form` the ride's alone now (no region and no story puppet may have it)? Off: never.
    pub fn keeps(&self, form: u32) -> bool {
        owns_bodies_on() && self.moved().contains(&form)
    }

    /// Each cart on its horse: (cart, horse, the cart's origin in the horse's frame, the cart's heading less the horse's), from the two
    /// placed references (world.txt). A fact the games keep while the ride lasts (`shieldkin.ride hitch`).
    pub fn hitches(&self, st: &crate::story::Story) -> Vec<(u32, u32, [f32; 3], f32)> {
        let m = st.model();
        self.units
            .iter()
            .filter(|u| u.cart.cart != u.cart.horse)
            .map(|u| {
                let rot = |r: u32| m.world.refs.get(&r).map_or(0.0, |x| x.rot[2]);
                (u.cart.cart, u.cart.horse, u.cart.hitch, rot(u.cart.cart) - rot(u.cart.horse))
            })
            .collect()
    }

    /// Every body of the ride where the server has it: (reference, space, position) -- horses, carts, riders (a lead horse's rider in
    /// its saddle, `SEAT_HEIGHT` up).
    pub fn bodies(&self) -> Vec<(u32, u32, [f32; 3])> {
        let mut v = Vec::new();
        for u in &self.units {
            if u.cart.cart == u.cart.horse {
                v.push((u.cart.horse, u.cart.space, u.cart.pos));
                if u.rider != 0 {
                    v.push((u.rider, u.cart.space, [u.cart.pos[0], u.cart.pos[1], u.cart.pos[2] + SADDLE_HEIGHT]));
                }
            } else {
                v.extend(u.cart.bodies());
            }
        }
        v
    }
}

impl Unit {
    /// (r850) Who rides here and where: (rider, its seat in the cart's or the horse's frame, its facing in degrees from that heading). A cart's
    /// benches run along its sides and face each other across the bed (slot 1's measured seat at x -15 faces 90: rideseats.rs); never a
    /// player's own body.
    pub fn rider_seats(&self) -> Vec<(u32, [f32; 3], f32)> {
        let npc = |f: u32| f != 0 && f != crate::papyrus::model::PLAYER_REF;
        if self.cart.cart == self.cart.horse {
            return Some((self.rider, [0.0, 0.0, SADDLE_HEIGHT], 0.0)).into_iter().filter(|r| npc(r.0)).collect();
        }
        self.cart.riders.iter().filter(|r| npc(r.form)).map(|r| (r.form, r.seat, if r.seat[0] < 0.0 { 90.0 } else { -90.0 })).collect()
    }

    /// (r850) Each rider's body now: (rider, position, heading), on the moving cart or horse.
    pub fn rider_poses(&self) -> Vec<(u32, [f32; 3], f32)> {
        let (at, yaw) = if self.cart.cart == self.cart.horse { (self.cart.pos, self.cart.heading) } else { (self.cart.cart_pos(), self.cart.heading) };
        self.rider_seats().into_iter().map(|(f, s, d)| (f, local_to_world(at, yaw, s), yaw + d.to_radians())).collect()
    }
}

/// A rider's height above its horse's origin (the saddle; not measured: the story reads riders' positions only for distances).
pub const SADDLE_HEIGHT: f32 = 120.0;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn r850_the_riders_are_the_rides_and_move_with_their_cart() {
        let mut c = Cart::new(1, 2, 0x3C, [0.0, 0.0, 0.0], 0.0, [0.0, -300.0, 0.0], &[[15.0, -68.0], [-15.0, 20.0]]);
        assert!(c.seat(10) && c.seat(crate::papyrus::model::PLAYER_REF));
        let mut lead = Cart::new(3, 3, 0x3C, [0.0, 500.0, 0.0], 0.0, [0.0; 3], &[]);
        c.start_patrol(7, vec![(100, [0.0, 1000.0, 0.0])], None);
        lead.start_patrol(7, vec![(100, [0.0, 1500.0, 0.0])], None);
        // (an NPC rider: 20 was 0x14, the player, whose body the ride never streams)
        let mut ride = Ride { units: vec![Unit { alias: 0, stack: vec![], cart: c, rider: 0, ended: false }, Unit { alias: 0, stack: vec![], cart: lead, rider: 30, ended: false }], pk: None, ..Default::default() };
        let at = |r: &Ride| -> BTreeMap<u32, [f32; 3]> { r.stream()[&0x3C].iter().map(|x| (x.0, x.1)).collect() };
        let before = at(&ride);
        assert_eq!(before.keys().copied().collect::<Vec<_>>(), [1, 3, 10, 30], "the horses and the NPC riders, never the player's body");
        assert!(ride.keeps(10) && ride.keeps(30) && !ride.keeps(crate::papyrus::model::PLAYER_REF), "no region and no game has them");
        for u in ride.units.iter_mut() {
            u.cart.tick(2.0, HORSE_WALK);
        }
        let after = at(&ride);
        for (rider, horse) in [(10, 1), (30, 3)] {
            let d = |m: &BTreeMap<u32, [f32; 3]>| m[&rider][1] - m[&horse][1];
            assert!(after[&horse][1] > before[&horse][1] + 50.0, "the horse walked");
            assert!((d(&after) - d(&before)).abs() < 0.1, "{rider} stays in its seat while it moves");
        }
        assert_eq!(ride.riders_payload(), "0000000A 00000002 15.00 -68.00 173.00 -90.0;0000001E 00000003 0.00 0.00 120.00 0.0");
    }

    #[test]
    fn the_cart_and_its_riders_turn_and_move_with_the_horse() {
        // a horse at the origin facing +y, its cart 300 behind; a walk east then north (no navmesh: straight legs, counted)
        let mut c = Cart::new(1, 2, 0x3C, [0.0, 0.0, 0.0], 0.0, [0.0, -300.0, 0.0], &[[15.0, -68.0], [-15.0, 20.0]]);
        assert!(c.seat(10) && c.seat(11) && !c.seat(12), "two seats, two riders; a third is not seated");
        c.start_patrol(7, vec![(100, [1000.0, 0.0, 0.0]), (101, [1000.0, 1000.0, 0.0])], None);
        assert_eq!(c.off_mesh, 2);
        for _ in 0..200 {
            c.tick(0.25, HORSE_WALK);
            let (cp, hp) = (c.cart_pos(), c.pos);
            let d = ((cp[0] - hp[0]).powi(2) + (cp[1] - hp[1]).powi(2)).sqrt();
            assert!((d - 300.0).abs() < 1e-2, "the hitch is rigid: {d}");
            let s = world_to_local(cp, c.heading, c.rider_pos(&c.riders[0]));
            assert!((s[0] - 15.0).abs() < 1e-2 && (s[1] + 68.0).abs() < 1e-2 && (s[2] - SEAT_HEIGHT).abs() < 1e-2, "{s:?}");
        }
        assert!(c.arrived() && (c.pos[0] - 1000.0).abs() < 1.0 && (c.pos[1] - 1000.0).abs() < 1.0, "{:?}", c.pos);
        assert!(c.heading.abs() < 1e-3, "facing north on the last leg: {}", c.heading);
        assert_eq!(c.bodies().iter().map(|x| x.0).collect::<Vec<_>>(), [1, 2, 10, 11], "horse, cart, riders");
    }

    /// (r1126, SK_RIDE_TO_EXIT) From MQ101 50 the ride is only the carts for the players' seats: no lead horse, no rider, no new rider, until
    /// `EXIT_LAG_S` after the story's exit; never over before the exit.
    #[test]
    fn r1126_a_parked_ride_is_its_carts_alone_until_the_exit() {
        let unit = |horse: u32, cart: u32, rider: u32| Unit { alias: 0, stack: Vec::new(), rider, cart: Cart::new(horse, cart, 0x3C, [0.0; 3], 0.0, [0.0, -400.0, 0.0], &[[10.0, 0.0]]), ended: false };
        let mut r = Ride { units: vec![unit(1, 2, 0), unit(3, 3, 4)], ..Default::default() };
        assert!(r.seat(5, 2));
        assert_eq!(r.units[0].cart.riders.len(), 1);
        r.park(10.0);
        assert_eq!(r.moved(), [1], "the cart's horse alone: the lead horse and every rider are let go");
        assert!(r.units[0].cart.riders.is_empty() && r.riders_payload().is_empty());
        assert!(!r.seat(5, 2), "nobody of the server's gets on it again");
        assert_eq!(r.stream()[&0x3C].len(), 1, "and it is still streamed");
        assert!(!r.done(1000.0), "not over before the exit");
        r.exit_sent(20.0);
        r.exit_sent(21.0);
        assert!(!r.done(20.0 + EXIT_LAG_S - 0.1) && r.done(20.0 + EXIT_LAG_S));
    }
}
