//! (r858, 12-19) MQ101's opening with a private cart per player (`SK_OWN_CARTS`, default on, `=0` off: docs/design/mq101-own-carts.md).
//!
//! The owner, after leg 00's recording (batch-1219-1756): "everyone, for this intro scene, gets their own cart, their own isolated scene and
//! it's like they all arrive at the same outpost from different locations ... that's when they join up to become a single unit." Decided:
//! each player gets a private copy of the conversation cart (its horse, the cart, Ralof, Ulfric, Lokir and the driver), all of it the
//! server's; each copy is folded into the one real set when the carts reach Helgen, before the players can see each other.
//!
//! How, with no new form and no second story:
//! - **One story.** The quest, its scenes, its lines and its stages run once, on the server, from the real ride (carts.rs `Ride`): only the
//!   real bodies go to the trigger boxes and the scenes' distances. A copy never sets a stage.
//! - **A copy is the real form drawn elsewhere for one game.** Each game has one Ralof reference; the server streams to each game its own
//!   copy's place for the conversation cart's horse and riders (the same form ids), so a scene's line on Ralof is spoken by the Ralof
//!   beside that player, in every game, at the same moment. No game ever has two Ralofs.
//! - **Three roads.** Slot 1 (the host) rides the real road (the engine's own walk: MQ101CartHorse2Patrol1). Every other slot rides a road
//!   of its own: a navmesh route (navmesh.rs `route`) from a start on another bearing to a merge point M on the real walk, then the real
//!   walk from M to the fold point F, the end of that Patrol1 at Helgen's gate. Every road is exactly as long as the real walk to F, and a
//!   copy is placed by how far the REAL horse has come (`s`), so all carts arrive together, at the engine's pace, whatever the stages do.
//! - **The fold.** When the real horse reaches F, each copy is at the real cart's place (the roads share the walk from M to F), and from
//!   that tick every game is streamed the real set: nothing jumps. Until then the players are apart (`apart`: their poses are not relayed
//!   to each other, and `shieldkin.ride own` tells each game to hide the others' bodies).
//! - **Seats.** Every player sits in the conversation cart (story.rs `ride_seat_one_cart`), slot 1 in the script's seat, so a player's seat
//!   in its copy is its seat in the real cart after the fold.
use crate::carts::{Ride, Unit};
use crate::gamedata::navmesh::Navmeshes;

/// The conversation cart's horse (alias 94), its cart, and its first patrol (MQ101CartHorse2Patrol1, the walk to Helgen's gate).
pub const HORSE: u32 = 0x000B_B971;
pub const CART: u32 = 0x000B_B970;
pub const PATROL1: u32 = 0x000B_F477;
/// How much of the real walk before the fold every road shares (units): the copies are where the real cart is for this last stretch.
pub const SHARED: f32 = 1500.0;
/// Roads made for slots 2 and up (slot 2 + k rides road k % ROADS).
pub const ROADS: usize = 2;
/// Two roads' starts (and a road's start and the real one's) at least this far apart in bearing from M (degrees).
pub const MIN_APART_DEG: f32 = 60.0;

static FORCE: std::sync::atomic::AtomicU8 = std::sync::atomic::AtomicU8::new(0);

/// `SK_OWN_CARTS` (default on; `0` off). Off: one ride for everyone, as before r858.
pub fn on() -> bool {
    match FORCE.load(std::sync::atomic::Ordering::Relaxed) {
        1 => false,
        2 => true,
        _ => std::env::var("SK_OWN_CARTS").map_or(true, |v| v.trim() != "0"),
    }
}

/// (tests) force `on` (None: the environment's).
pub fn set_on(v: Option<bool>) {
    FORCE.store(match v { None => 0, Some(false) => 1, Some(true) => 2 }, std::sync::atomic::Ordering::Relaxed);
}

static ROADS_FORCE: std::sync::atomic::AtomicU8 = std::sync::atomic::AtomicU8::new(0);

/// (r860) `SK_OWN_ROADS_PREFER` (default on; `0` off): the private roads are routed with the engine's preferred-triangle cost on the
/// road flag's triangles (navmesh.rs `route_preferring`; docs/re/AI.md 7.2: entering a 0x40 triangle costs 0.01 of its length), as the
/// engine's AI keeps to its roads. Off: the navmesh's shortest walk (r858: only 16-35% of each road on road triangles).
pub fn roads_prefer_on() -> bool {
    match ROADS_FORCE.load(std::sync::atomic::Ordering::Relaxed) {
        1 => false,
        2 => true,
        _ => std::env::var("SK_OWN_ROADS_PREFER").map_or(true, |v| v.trim() != "0"),
    }
}

/// (tests) force `roads_prefer_on` (None: the environment's).
pub fn set_roads_prefer(v: Option<bool>) {
    ROADS_FORCE.store(match v { None => 0, Some(false) => 1, Some(true) => 2 }, std::sync::atomic::Ordering::Relaxed);
}

/// The triangle search's node cap for a preferring route: its heuristic is weighted 0.01 (the engine's), so it searches nearly as
/// Dijkstra does and opens far more triangles than the plain A*'s 60,000.
pub const PREFER_NODES: usize = 400_000;

/// A walk as a polyline with its length so far at each point (flat: the ride's pace is over the ground, carts.rs `Cart::tick`).
#[derive(Clone, Debug, Default)]
pub struct Road {
    pub pts: Vec<[f32; 3]>,
    cum: Vec<f32>,
}

fn flat(a: [f32; 3], b: [f32; 3]) -> f32 {
    (a[0] - b[0]).hypot(a[1] - b[1])
}

impl Road {
    pub fn new(pts: Vec<[f32; 3]>) -> Road {
        let mut cum = Vec::with_capacity(pts.len());
        let mut s = 0.0;
        for (i, p) in pts.iter().enumerate() {
            if i > 0 {
                s += flat(pts[i - 1], *p);
            }
            cum.push(s);
        }
        Road { pts, cum }
    }

    pub fn len(&self) -> f32 {
        self.cum.last().copied().unwrap_or(0.0)
    }

    pub fn is_empty(&self) -> bool {
        self.pts.is_empty()
    }

    /// The place `s` units along (clamped to the ends) and the heading there (the engine's: radians from +y, clockwise from above).
    pub fn at(&self, s: f32) -> ([f32; 3], f32) {
        if self.pts.len() < 2 {
            return (self.pts.first().copied().unwrap_or_default(), 0.0);
        }
        let s = s.clamp(0.0, self.len());
        let i = self.cum.partition_point(|&c| c <= s).clamp(1, self.pts.len() - 1);
        let (a, b) = (self.pts[i - 1], self.pts[i]);
        let seg = self.cum[i] - self.cum[i - 1];
        let f = if seg > 1e-3 { (s - self.cum[i - 1]) / seg } else { 1.0 };
        let p = [a[0] + (b[0] - a[0]) * f, a[1] + (b[1] - a[1]) * f, a[2] + (b[2] - a[2]) * f];
        // the heading of the first segment of some length from here (a zero-length step has none)
        let mut j = i;
        while j < self.pts.len() && flat(self.pts[j - 1], self.pts[j]) < 1e-3 {
            j += 1;
        }
        let (a, b) = if j < self.pts.len() { (self.pts[j - 1], self.pts[j]) } else { (a, b) };
        (p, (b[0] - a[0]).atan2(b[1] - a[1]))
    }

    /// This road's part from `s0` to `s1`.
    pub fn part(&self, s0: f32, s1: f32) -> Road {
        let mut v = vec![self.at(s0).0];
        for (i, &c) in self.cum.iter().enumerate() {
            if c > s0 && c < s1 {
                v.push(self.pts[i]);
            }
        }
        v.push(self.at(s1).0);
        Road::new(v)
    }

    /// The last `len` units of this road.
    pub fn last(&self, len: f32) -> Road {
        self.part((self.len() - len).max(0.0), self.len())
    }

    /// This road, then `then` (its first point is this one's last: not repeated).
    pub fn then(&self, then: &Road) -> Road {
        let mut v = self.pts.clone();
        v.extend(then.pts.iter().skip(1).copied());
        Road::new(v)
    }
}

/// The real walk of the conversation cart's horse on its Patrol1, from where it stands (its placement): the walk carts.rs's `Cart` takes.
pub fn real_walk(ride: &Ride, st: &crate::story::Story) -> Option<Road> {
    let u = ride.units.iter().find(|u| u.cart.horse == HORSE)?;
    let m = st.model();
    let link = |r: u32| m.world.refs.get(&r).and_then(|x| x.links.iter().find(|&&(k, _)| k == 0)).map(|&(_, t)| t);
    let place = |r: u32| m.ref_place(r).map(|(_, p)| p);
    let start = ride.patrol_start_of(PATROL1)?;
    let nodes = crate::carts::patrol_nodes(start, &link, &place);
    let mut c = u.cart.clone();
    c.start_patrol(PATROL1, nodes, st.navmesh());
    let mut pts = vec![u.cart.pos];
    pts.extend(c.walk().iter().copied());
    (pts.len() >= 2).then(|| Road::new(pts))
}

/// The navmesh triangle flag the real walk runs on most, against the ground around it (the engine marks its roads' triangles; which bit
/// is read from the data, not assumed): (bit, its share on the real walk, its share around). None: no bit is on most of the walk.
pub fn road_flag(nav: &Navmeshes, space: u32, real: &Road) -> Option<(u16, f32, f32)> {
    let samples = |pts: &mut dyn Iterator<Item = [f32; 3]>| {
        let (mut n, mut by) = (0usize, [0usize; 16]);
        for p in pts {
            if let Some((m, t, _)) = nav.locate(space, 0, p, 200.0) {
                n += 1;
                let f = nav.tri_flags(m, t);
                for (k, b) in by.iter_mut().enumerate() {
                    *b += usize::from(f & (1 << k) != 0);
                }
            }
        }
        (n.max(1), by)
    };
    let along: Vec<[f32; 3]> = (0..(real.len() / 128.0) as usize).map(|i| real.at(i as f32 * 128.0).0).collect();
    let (n1, on) = samples(&mut along.iter().copied());
    let mid = real.at(real.len() * 0.5).0;
    let (n2, around) = samples(&mut nav.triangles_near(space, 0, mid, real.len() * 0.6).into_iter().map(|t| t.2));
    // the edge-link bits (0..2) say nothing of the ground
    (3..16)
        .map(|k| (k as u16, on[k] as f32 / n1 as f32, around[k] as f32 / n2 as f32))
        .filter(|&(_, a, _)| a >= 0.5)
        .max_by(|a, b| (a.1 / a.2.max(0.01)).total_cmp(&(b.1 / b.2.max(0.01))))
        .filter(|&(_, a, b)| a > 2.0 * b)
}

/// The share of a road's ground on triangles with `bit`.
pub fn on_flag(nav: &Navmeshes, space: u32, road: &Road, bit: u16) -> f32 {
    let n = (road.len() / 128.0) as usize;
    let hits = (0..n).filter(|&i| nav.locate(space, 0, road.at(i as f32 * 128.0).0, 200.0).is_some_and(|(m, t, _)| nav.tri_flags(m, t) & (1 << bit) != 0)).count();
    hits as f32 / n.max(1) as f32
}

fn bearing(from: [f32; 3], to: [f32; 3]) -> f32 {
    (to[0] - from[0]).atan2(to[1] - from[1]).to_degrees().rem_euclid(360.0)
}

fn apart_deg(a: f32, b: f32) -> f32 {
    let d = (a - b).rem_euclid(360.0);
    d.min(360.0 - d)
}

/// The other roads into the fold: each a navmesh route from a start on its own bearing (at least `MIN_APART_DEG` from the real road's and
/// from each other's, seen from M) to M, cut to the real walk's length to M, then the real walk from M to F. Among the bearings, the routes
/// most on the road flag's triangles first (`road_flag`), then the farthest from those taken. Deterministic. Each with its log line.
/// A road (or the stretch the merge is tried from) is ridden by a cart `CART_LEN` long: no tick of `STEP` units may move the cart more
/// than `MAX_CART_STEP` (a hairpin, where a route doubles back onto the real walk, swings the cart round in a few ticks).
pub const CART_LEN: f32 = 415.0;
pub const STEP: f32 = 52.0;
pub const MAX_CART_STEP: f32 = 90.0;
/// The stretches before the fold the roads may share with the real walk, tried in order (units).
pub const SHARED_TRIED: &[f32] = &[SHARED, 3000.0, 4500.0, 6000.0];

/// The largest step the cart behind a horse makes on `road` (the track model of `OwnCarts::copy_pose`), `STEP` units of the horse a tick.
pub fn max_cart_step(road: &Road) -> f32 {
    let cart = |s: f32| {
        let (p, t0) = road.at(s);
        let back = if s >= CART_LEN { road.at(s - CART_LEN).0 } else {
            let a = road.at(0.0).0;
            let k = CART_LEN - s;
            [a[0] - k * t0.sin(), a[1] - k * t0.cos(), a[2]]
        };
        let h = if flat(back, p) > 1.0 { (p[0] - back[0]).atan2(p[1] - back[1]) } else { t0 };
        [p[0] - CART_LEN * h.sin(), p[1] - CART_LEN * h.cos(), p[2]]
    };
    let n = (road.len() / STEP) as usize;
    (1..=n).map(|i| flat(cart((i - 1) as f32 * STEP), cart(i as f32 * STEP))).fold(0.0, f32::max)
}

/// (r860) A road may be no steeper in one `STEP` of its horse than the real walk's steepest step plus this (units): the preferring
/// route keeps to the road's triangles, and where two surfaces overlap (a road under a bridge, a hairpin's two levels) the densified
/// ground can step between them: a 140-unit jump of the seat in one tick in the first run.
pub const RISE_MARGIN: f32 = 20.0;

/// The largest height change over one `STEP` along `road`.
pub fn max_rise(road: &Road) -> f32 {
    let n = (road.len() / STEP) as usize;
    (1..=n).map(|i| (road.at(i as f32 * STEP).0[2] - road.at((i - 1) as f32 * STEP).0[2]).abs()).fold(0.0, f32::max)
}

pub fn find_roads(nav: &Navmeshes, space: u32, real: &Road, want: usize) -> (Vec<Road>, Vec<String>, f32) {
    find_roads_with(nav, space, real, want, roads_prefer_on())
}

/// `find_roads` with the road preference given (r860: `prefer`, `SK_OWN_ROADS_PREFER`'s value in `find_roads`).
pub fn find_roads_with(nav: &Navmeshes, space: u32, real: &Road, want: usize, prefer: bool) -> (Vec<Road>, Vec<String>, f32) {
    let flag = road_flag(nav, space, real);
    let mut lines = vec![match flag {
        Some((b, a, r)) => format!("own carts: the roads' triangles are flag bit {b} (on {:.0}% of the real walk, {:.0}% of the ground around)", a * 100.0, r * 100.0),
        None => "own carts: no navmesh flag marks the real walk's ground: the roads are chosen by bearing alone".into(),
    }];
    let mut best: (Vec<Road>, Vec<String>) = (Vec::new(), Vec::new());
    let mut used = SHARED;
    for &shared in SHARED_TRIED {
        let got = roads_sharing(nav, space, real, want, shared, flag.map(|f| f.0), prefer);
        if got.0.len() > best.0.len() {
            best = got;
            used = shared;
        }
        if best.0.len() >= want {
            break;
        }
    }
    lines.push(format!("own carts: the real walk's steepest step {:.0} units: no road steeper than {:.0}", max_rise(real), max_rise(real) + RISE_MARGIN));
    lines.extend(best.1);
    if best.0.len() < want {
        lines.push(format!("own carts: {} of {want} roads found: the rest ride the real road with their own copy", best.0.len()));
    }
    (best.0, lines, used)
}

/// `find_roads` with the roads sharing the real walk's last `shared` units.
fn roads_sharing(nav: &Navmeshes, space: u32, real: &Road, want: usize, shared: f32, flag: Option<u16>, prefer_road: bool) -> (Vec<Road>, Vec<String>) {
    let mut lines = Vec::new();
    let fold_s = real.len();
    let merge_s = (fold_s - shared).max(0.0);
    let m = real.at(merge_s).0;
    let tail = real.part(merge_s, fold_s);
    let real_b = bearing(m, real.pts[0]);
    let rise_cap = max_rise(real) + RISE_MARGIN;
    let mut cands: Vec<(f32, Road, f32)> = Vec::new(); // (bearing of the start from M, the road to M, its share on the flag)
    for i in 0..24 {
        let b = i as f32 * 15.0;
        if apart_deg(b, real_b) < MIN_APART_DEG {
            continue;
        }
        // (r860, SK_OWN_ROADS_PREFER) the engine's road preference on the road flag's triangles first, from every start tried; where no
        // such route is ridable (steeper than the real walk allows: overlapping surfaces), the plain shortest walk as before r860
        let prefer = flag.filter(|_| prefer_road).map(|f| 1u16 << f);
        let mut found = None;
        'tries: for mask in [prefer, None].into_iter().enumerate().filter(|(i, x)| *i == 1 || x.is_some()).map(|(_, x)| x) {
            for k in [0.85f32, 0.7, 0.55, 0.4] {
                let r = merge_s * k;
                let p = [m[0] + r * b.to_radians().sin(), m[1] + r * b.to_radians().cos(), m[2]];
                let Some(q) = crate::carts::on_mesh(nav, space, p).or_else(|| nav.triangles_near(space, 0, p, 1024.0).into_iter().map(|t| t.2).next()) else { continue };
                let route = match mask {
                    Some(mask) => nav.route_preferring(space, 0, q, m, 64.0, PREFER_NODES, Some(mask)),
                    None => nav.route(space, 0, q, m, 64.0, 60_000),
                };
                let Some(route) = route else { continue };
                let road = Road::new(route);
                if road.len() + 1.0 < merge_s {
                    continue;
                }
                let road = road.last(merge_s);
                let start_b = bearing(m, road.pts[0]);
                if apart_deg(start_b, real_b) >= MIN_APART_DEG && max_cart_step(&road.then(&tail)) <= MAX_CART_STEP && (mask.is_none() || max_rise(&road) <= rise_cap) {
                    found = Some((start_b, road));
                    break 'tries;
                }
            }
        }
        if let Some((start_b, road)) = found {
            let share = flag.map_or(0.0, |f| on_flag(nav, space, &road, f));
            cands.push((start_b, road, share));
        }
    }
    let mut taken: Vec<f32> = vec![real_b];
    let mut roads = Vec::new();
    while roads.len() < want {
        let pick = cands
            .iter()
            .enumerate()
            .filter(|(_, c)| taken.iter().all(|&t| apart_deg(c.0, t) >= MIN_APART_DEG))
            .max_by(|a, b| {
                let sep = |c: &(f32, Road, f32)| taken.iter().map(|&t| apart_deg(c.0, t)).fold(f32::MAX, f32::min);
                ((a.1 .2 * 10.0).round(), sep(a.1)).partial_cmp(&((b.1 .2 * 10.0).round(), sep(b.1))).unwrap_or(std::cmp::Ordering::Equal)
            })
            .map(|(i, _)| i);
        let Some(i) = pick else { break };
        let (b, road, share) = cands.remove(i);
        taken.push(b);
        let full = road.then(&tail);
        lines.push(format!(
            "own carts: road {} from ({:.0}, {:.0}, {:.0}), bearing {b:.0} from the merge {shared:.0} units before the fold (the real road's {real_b:.0}), {:.0} units to the fold ({:.0} the real walk), {:.0}% on the road's triangles, the cart's largest step {:.0}, its steepest {:.0} units a step",
            roads.len() + 2,
            full.pts[0][0],
            full.pts[0][1],
            full.pts[0][2],
            full.len(),
            fold_s,
            share * 100.0,
            max_cart_step(&full),
            max_rise(&full)
        ));
        roads.push(full);
    }
    (roads, lines)
}

/// (r933, 21 Dec) `SK_START_PREP` (default on; 0: off, as before): what a new game's opening needs of the data alone is worked out before
/// the server says it serves: the ride's packages, the own carts' roads (`Made`), the starting quests' scripts (story.rs
/// `prepare_new_game`). Off, the pass of the first player's join does it while that player waits: with the quests' start itself 1.6 s on
/// the idle game PC and 6 s on a loaded Mac, past the 3 s after which the transport gives a silent connection up.
pub fn start_prep_on() -> bool {
    std::env::var("SK_START_PREP").map_or(true, |v| v != "0") // (r933, 21 Dec) SK_START_PREP: on by default, =0 off
}

/// (r1122, 29 Dec) `SK_REPORT_PREP` (default on; 0: off, as before): the table a game's refused stage report is answered from
/// (story.rs `prepare_reports`) is made before the server serves, any campaign, new or resumed. Off, the first such report makes it in
/// its pass: 814 ms with nobody's events sent on the game PC (leg 00 on g10d, batch-1229-1442, DLC1ScrollHandlingChangeLoc 0).
pub fn report_prep_on() -> bool {
    std::env::var("SK_REPORT_PREP").map_or(true, |v| v != "0") // (r1122, 29 Dec) SK_REPORT_PREP: on by default, =0 off
}

/// (r933) The roads found for one real walk (`find_roads`, a function of the navmesh, the space and the walk): made before the server
/// serves, used by `OwnCarts::with_roads` when the ride's walk is the same one.
#[derive(Clone, Debug)]
pub struct Made {
    space: u32,
    real: Road,
    roads: (Vec<Road>, Vec<String>, f32),
}

impl Made {
    pub fn new(ride: &Ride, st: &crate::story::Story) -> Option<Made> {
        let (space, real) = (ride_space(ride), real_walk(ride, st)?);
        let roads = find_roads(st.navmesh()?, space, &real, ROADS);
        Some(Made { space, real, roads })
    }
}

/// The space the conversation cart's horse is in.
fn ride_space(ride: &Ride) -> u32 {
    ride.units.iter().find(|u| u.cart.horse == HORSE).map_or(0, |u| u.cart.space)
}

/// The private copies of MQ101's opening, while the carts are on their roads (`folded` false), and the fold.
#[derive(Clone, Debug, Default)]
pub struct OwnCarts {
    /// the real conversation horse's walk to the fold point (slot 1's road)
    pub real: Road,
    /// the other roads (slot 2 + k rides `roads[k % len]`; none: the real road, its copy)
    pub roads: Vec<Road>,
    /// how far the real horse has come along `real`
    pub s: f32,
    last: Option<[f32; 3]>,
    pub folded: bool,
    pub space: u32,
    /// the stretch before the fold every road shares with the real walk
    pub shared: f32,
    /// (r860) each player's slot (session id -> 1-based slot), kept until the fold: a player who leaves frees its slot and nobody else's
    /// moves (before, the party's order was read again each tick: with the host gone, slot 2 became slot 1 and its copy jumped from its
    /// own road to the real one). The fold never waits for any slot: it is the real horse's, the server's.
    slots: std::collections::BTreeMap<u16, usize>,
    /// (r860) how long the real horse has stood still on the stretch every road shares (s)
    still_s: f32,
}

/// (r860) The real horse standing this long on the stretch every road shares folds the copies (they are at its place there): the fold
/// does not wait for a stage that no player is near enough to set.
pub const FOLD_STILL_S: f32 = 10.0;

/// One body of a game's view: (form, position, heading).
pub type Body = (u32, [f32; 3], f32);

impl OwnCarts {
    /// The copies for a ride (None: no conversation cart, no walk or no navmesh in the data). With its log lines.
    pub fn new(ride: &Ride, st: &crate::story::Story) -> (Option<OwnCarts>, Vec<String>) {
        Self::with_roads(ride, st, None)
    }

    /// (r933) `new` with the roads made at the server's start; searched here only when they are for another walk (said).
    pub fn with_roads(ride: &Ride, st: &crate::story::Story, made: Option<Made>) -> (Option<OwnCarts>, Vec<String>) {
        let Some(real) = real_walk(ride, st) else { return (None, vec!["own carts: no walk for the conversation cart's horse: one ride for all".into()]) };
        let Some(nav) = st.navmesh() else { return (None, vec!["own carts: no navmesh: one ride for all".into()]) };
        let space = ride_space(ride);
        let asked = made.is_some();
        let (roads, mut lines, shared) = match made.filter(|m| m.space == space && m.real.pts == real.pts) {
            Some(m) => m.roads,
            None => {
                let mut r = find_roads(nav, space, &real, ROADS);
                if asked {
                    r.1.push("own carts: the roads made at the start were for another walk: searched again in this pass".into());
                }
                r
            }
        };
        lines.insert(0, format!("own carts: the real road is {:.0} units from the conversation cart to the fold at ({:.0}, {:.0}, {:.0})", real.len(), real.at(real.len()).0[0], real.at(real.len()).0[1], real.at(real.len()).0[2]));
        (Some(OwnCarts { real, roads, s: 0.0, last: None, folded: false, space, shared, slots: Default::default(), still_s: 0.0 }), lines)
    }

    /// The road party slot `slot` (1-based) rides before the fold.
    pub fn road_of(&self, slot: usize) -> &Road {
        if slot <= 1 || self.roads.is_empty() {
            &self.real
        } else {
            &self.roads[(slot - 2) % self.roads.len()]
        }
    }

    /// (r860) The party in its order (the host first, then by id): a player new to the opening takes the lowest free slot; a player gone
    /// frees its own; nobody else's slot changes. After the fold nothing changes (one ride). Log lines for each change.
    pub fn seat_party(&mut self, party: &[u16]) -> Vec<String> {
        let mut lines = Vec::new();
        if self.folded {
            return lines;
        }
        let gone: Vec<(u16, usize)> = self.slots.iter().filter(|(id, _)| !party.contains(id)).map(|(&id, &s)| (id, s)).collect();
        for (id, slot) in gone {
            self.slots.remove(&id);
            lines.push(format!("own carts: player {id} left slot {slot} before the fold: the others keep their roads; the ride and the fold go on (the server's)"));
        }
        for &id in party {
            if self.slots.contains_key(&id) {
                continue;
            }
            let slot = (1..).find(|k| !self.slots.values().any(|v| v == k)).unwrap_or(1);
            self.slots.insert(id, slot);
            lines.push(format!("own carts: player {id} rides slot {slot} ({})", if slot <= 1 || self.roads.is_empty() { "the real road".to_string() } else { format!("road {}", (slot - 2) % self.roads.len() + 2) }));
        }
        lines
    }

    /// (r860) Player `id`'s slot (0: not in the opening's party, e.g. an observer).
    pub fn slot_of(&self, id: u16) -> usize {
        self.slots.get(&id).copied().unwrap_or(0)
    }

    /// After the real ride's tick (`dt` seconds): how far its horse has come, and the fold when it is at the fold point (Some: the fold's
    /// log line, once).
    pub fn advance(&mut self, ride: &Ride, dt: f32) -> Option<String> {
        let u = ride.units.iter().find(|u| u.cart.horse == HORSE)?;
        let p = u.cart.pos;
        let step = self.last.map_or(0.0, |l| flat(l, p));
        self.s = (self.s + step).min(self.real.len());
        self.last = Some(p);
        // (r860) past the point from which every copy is the real cart (copy_pose), standing still: no stage need move it on
        let common = self.s > 0.0 && self.s >= (self.real.len() - self.shared + u.cart.length() + 64.0).max(0.0);
        self.still_s = if common && step < 1.0 { self.still_s + dt } else { 0.0 };
        // at the fold point (within a patrol node's radius: carts.rs NODE_RADIUS), or on past its first patrol
        let passed = u.cart.package != PATROL1 && u.cart.package != 0 && self.s > 0.0;
        if self.folded || !(self.s + 36.0 >= self.real.len() || passed || self.still_s >= FOLD_STILL_S) {
            return None;
        }
        self.folded = true;
        Some(format!(
            "own carts: the fold at ({:.0}, {:.0}, {:.0}) after {:.0} units: every copy is the real set's now (one cart, one Ralof, for every game)",
            p[0], p[1], p[2], self.s
        ))
    }

    /// Players in slots `a` and `b` are on separate roads now (their poses are not relayed to each other, their games hide each other).
    pub fn apart(&self, a: usize, b: usize) -> bool {
        !self.folded && a != b
    }

    /// Slot `slot`'s copy of the conversation horse now: (place, heading). None: the real one (slot 1, or after the fold). The heading is
    /// its track over the cart's length (carts.rs `SK_CART_TRAIL`: the cart trails its horse through a
    /// bend, never swinging a navmesh corner's whole angle in one step); on the stretch every road shares with the real walk, the real horse's own (the same
    /// path), so the copy is the real cart at the fold.
    pub fn copy_pose(&self, ride: &Ride, slot: usize) -> Option<([f32; 3], f32)> {
        if self.folded || slot <= 1 {
            return None;
        }
        let u = ride.units.iter().find(|u| u.cart.horse == HORSE)?;
        let road = self.road_of(slot);
        let (p, tangent) = road.at(self.s);
        if self.s >= (self.real.len() - self.shared + u.cart.length() + 64.0).max(0.0) && self.s > 0.0 {
            return Some((p, u.cart.heading));
        }
        // (carts.rs `SK_CART_TRAIL`: the cart trails its horse over its length; before the road's start, straight behind it)
        let len = u.cart.length().max(1.0);
        let back = if self.s >= len {
            road.at(self.s - len).0
        } else {
            let (a, t0) = road.at(0.0);
            let k = len - self.s;
            [a[0] - k * t0.sin(), a[1] - k * t0.cos(), a[2]]
        };
        let h = if crate::carts::trail_on() && flat(back, p) > 1.0 { (p[0] - back[0]).atan2(p[1] - back[1]) } else { tangent };
        Some((p, h))
    }

    /// The conversation cart's horse and riders as slot `slot`'s game is to draw them now: its copy on its road (None: the real ones, slot
    /// 1 or after the fold).
    pub fn copy_of(&self, ride: &Ride, slot: usize) -> Option<Vec<Body>> {
        let (p, h) = self.copy_pose(ride, slot)?;
        let u = ride.units.iter().find(|u| u.cart.horse == HORSE)?;
        let mut c: Unit = u.clone();
        c.cart.pos = p;
        c.cart.heading = h;
        let mut v = vec![(HORSE, p, h)];
        if crate::carts::owns_riders_on() {
            v.extend(c.rider_poses());
        }
        Some(v)
    }

    /// The cart's place in slot `slot`'s game now (its copy's, or the real one's).
    pub fn cart_of(&self, ride: &Ride, slot: usize) -> Option<([f32; 3], f32)> {
        let u = ride.units.iter().find(|u| u.cart.horse == HORSE)?;
        let mut c = u.cart.clone();
        if let Some((p, h)) = self.copy_pose(ride, slot) {
            c.pos = p;
            c.heading = h;
        }
        Some((c.cart_pos(), c.heading))
    }

    /// A game's batch of the ride (`Ride::stream`'s entries for its space) with the copies of its slot in place of the real ones.
    pub fn batch_for(&self, ride: &Ride, slot: usize, mut horses: Vec<(u32, [f32; 3], f32, u8, u32)>) -> Vec<(u32, [f32; 3], f32, u8, u32)> {
        if let Some(copy) = self.copy_of(ride, slot) {
            for e in horses.iter_mut() {
                if let Some(&(_, p, h)) = copy.iter().find(|c| c.0 == e.0) {
                    e.1 = p;
                    e.2 = h;
                }
            }
        }
        horses
    }

    /// `shieldkin.ride own`'s payload (a fact): "1" while the players ride apart, "" once folded.
    pub fn payload(&self) -> &'static str {
        if self.folded { "" } else { "1" }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_road_is_walked_by_length_and_cut_and_joined_without_losing_any() {
        let r = Road::new(vec![[0.0, 0.0, 0.0], [0.0, 100.0, 0.0], [100.0, 100.0, 10.0]]);
        assert_eq!(r.len(), 200.0);
        let (p, h) = r.at(50.0);
        assert_eq!(p, [0.0, 50.0, 0.0]);
        assert!(h.abs() < 1e-5, "north: heading 0");
        let (p, h) = r.at(150.0);
        assert_eq!(p, [50.0, 100.0, 5.0]);
        assert!((h - std::f32::consts::FRAC_PI_2).abs() < 1e-5, "east: heading pi/2");
        assert_eq!(r.at(999.0).0, [100.0, 100.0, 10.0], "clamped to the end");
        let l = r.last(120.0);
        assert!((l.len() - 120.0).abs() < 1e-3);
        assert_eq!(l.pts[0], [0.0, 80.0, 0.0]);
        let j = Road::new(vec![[0.0, -50.0, 0.0], [0.0, 0.0, 0.0]]).then(&r);
        assert!((j.len() - 250.0).abs() < 1e-3);
        assert_eq!(j.at(250.0).0, r.at(200.0).0, "the joined road ends where the second does");
    }

    /// (r860) Slots are kept to the fold: the host leaving moves nobody; a player who comes takes the lowest free slot; none after the fold.
    #[test]
    fn a_player_leaving_frees_its_slot_and_moves_nobody() {
        let mut o = OwnCarts { roads: vec![Road::new(vec![[0.0; 3], [10.0, 0.0, 0.0]]); 2], ..Default::default() };
        o.seat_party(&[1, 7, 9]);
        assert_eq!((o.slot_of(1), o.slot_of(7), o.slot_of(9)), (1, 2, 3));
        let lines = o.seat_party(&[7, 9]);
        assert_eq!((o.slot_of(1), o.slot_of(7), o.slot_of(9)), (0, 2, 3), "{lines:?}");
        assert!(o.apart(o.slot_of(7), o.slot_of(9)));
        o.seat_party(&[7, 9, 12]);
        assert_eq!(o.slot_of(12), 1, "a newcomer takes the free slot");
        o.seat_party(&[7, 9, 12, 1]);
        assert_eq!((o.slot_of(1), o.slot_of(7), o.slot_of(9), o.slot_of(12)), (4, 2, 3, 1), "the host back is a newcomer: nobody moves");
        o.folded = true;
        assert!(o.seat_party(&[2]).is_empty(), "after the fold: one ride, no slots change");
        assert!(!o.apart(2, 3));
    }

    #[test]
    fn bearings_wrap() {
        assert_eq!(apart_deg(350.0, 10.0), 20.0);
        assert_eq!(apart_deg(90.0, 270.0), 180.0);
        assert!((bearing([0.0, 0.0, 0.0], [1.0, 0.0, 0.0]) - 90.0).abs() < 1e-4, "east is 90 (the engine's heading)");
    }
}
