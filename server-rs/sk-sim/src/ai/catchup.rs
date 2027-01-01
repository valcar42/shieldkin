//! The low-process catch-up (docs/re/AI.md 22.1): where an actor the engine does not step every frame ends up. Pure
//! functions of plain inputs, next to `process_level` (the level decision); not wired into the sim yet.
//!
//! SkyrimVR.exe 1.4.15. A non-high actor's update `FUN_1405DEE70` (se36356) computes the game time elapsed since its
//! process stamp and calls `FUN_1405E0960` (se36360), which hands it to the actor's **movement controller** (actor
//! `+0x148`, `Actor::GetMovementControllerNPC` `+0x607DA0`), not to the package: `MovementControllerAI::Func8`
//! (`+0x115BB60`, se89408) runs every active arbiter's vfunc `+0x48` once with `dt = elapsed`. For a low actor the path
//! follower is `MovementAgentPathFollowerVirtual`, whose step `+0x1171F60` (se90068) moves it along its path by the
//! movement speed x the elapsed time (`follow_virtual`). The packages themselves keep running (the process update
//! `FUN_14064B4A0`, se38151); only after a long gap (the update's time step above iSecondsToSleepPerUpdate, 900 s, with
//! no middle-process data) does `FUN_14064B500` (se38152) re-place the actor by its schedule: the Must Complete packages
//! whose schedule came round since the stamp, earliest first, each run in turn and the actor put where it says
//! (`scheduled_in_window`, `engine_sort`, `placement`).

use crate::state::Vec3;

/// iSecondsToSleepPerUpdate (the exe's; no plugin overrides it)
pub const SECONDS_TO_SLEEP_PER_UPDATE: f32 = 900.0;
/// fAIRandomizeInitialLocationMinRadius: a Travel destination wider than this asks for a randomised spot (the flag is
/// set on the placement; the long catch-up reads only the location's centre)
pub const RANDOMIZE_INITIAL_LOCATION_MIN_RADIUS: f32 = 200.0;
/// The engine calendar's days per month (`DAT_141E70CA0`, read by `FUN_1401E1C70`)
pub const DAYS_IN_MONTH: [i32; 12] = [31, 28, 31, 30, 31, 30, 31, 31, 30, 31, 30, 31];

/// `FUN_1405DEE70`: the real seconds since the process stamp (`process +0x48`, a game hour), across midnight once:
/// `(now - stamp)` hours, or `24 - (stamp - now)` when the stamp is not before now, x 3600 / timescale. None when the
/// stamp is now (the caller then uses its frame time) or the result is negative (likewise).
pub fn elapsed_since(stamp_hour: f32, now_hour: f32, timescale: f32) -> Option<f32> {
    if stamp_hour == now_hour {
        return None;
    }
    let (hi, lo) = if now_hour <= stamp_hour { (24.0, stamp_hour - now_hour) } else { (now_hour, stamp_hour) };
    let e = (hi - lo) * 3600.0 / timescale;
    (e >= 0.0).then_some(e)
}

/// `FUN_14064B4A0`: the process update re-places the actor by its schedule (`FUN_14064B500`) only with neither middle
/// process block (a low process) and a time step above iSecondsToSleepPerUpdate.
pub fn long_catch_up(has_middle_data: bool, dt: f32) -> bool {
    !has_middle_data && SECONDS_TO_SLEEP_PER_UPDATE < dt
}

/// A package's PSDT schedule as the catch-up reads it (TESPackage +0x50..+0x54): month (-1 any), day of week (-1 any),
/// date (0 any), hour (-1 any), minute; and PKDT's Must Complete (general flags bit 2, +0x20).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Sched {
    pub month: i8,
    pub dow: i8,
    pub date: i8,
    pub hour: i8,
    pub minute: i8,
    pub must_complete: bool,
}

impl Sched {
    /// From the sim's package record (packages.rs): PSDT and PKDT's bit 2.
    pub fn of(p: &crate::packages::Package) -> Sched {
        let b = |v: i32| v.clamp(-128, 127) as i8;
        Sched { month: b(p.month), dow: b(p.dow), date: b(p.date), hour: b(p.hour), minute: b(p.minute), must_complete: p.flags & 4 != 0 }
    }
    /// `FUN_140452D20`: the start as a game hour.
    pub fn start_hour(&self) -> f32 {
        self.minute as f32 * 0.016_666_668 + self.hour as f32
    }
}

/// A calendar point as `FUN_140612100` walks it: hour, day, month (0..11), year. (The process stamp packs day, month and
/// year in `process +0x4C`: bits 0-8, 9-12, 13-26.)
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Date {
    pub hour: i32,
    pub day: i32,
    pub month: i32,
    pub year: i32,
}

/// `FUN_140612100` (se36948), called by `Character::sub_1405E4590` (se36505) from the stamp to now: the indices (in the
/// list's order, each once) of the Must Complete packages whose schedule passes on some day of the walk. For each day
/// from the stamp's: the hour bound is now's hour on now's own day, else 24; a package passes when its month is -1 or
/// <= the day's month, its date 0 or <= the day's date, its day of week -1 or <= `dow_now` (the walk keeps now's day of
/// week), and its hour -1 or its start <= the bound. The walk stops once every Must Complete package is in, or past now
/// (a day past the month's length wraps to day 0 of the next month: the engine's `<`).
pub fn scheduled_in_window(list: &[Sched], from: Date, to: Date, dow_now: i32) -> Vec<usize> {
    let mut out: Vec<usize> = Vec::new();
    let total = list.iter().filter(|s| s.must_complete).count();
    let mut d = from;
    loop {
        d.hour = if d.day == to.day && d.month == to.month && d.year == to.year { to.hour } else { 24 };
        for (i, s) in list.iter().enumerate() {
            if !s.must_complete {
                continue;
            }
            let ok = (s.month == -1 || s.month as i32 <= d.month)
                && (s.date == 0 || s.date as i32 <= d.day)
                && (s.dow == -1 || s.dow as i32 <= dow_now)
                && (s.hour == -1 || s.start_hour() <= d.hour as f32);
            if ok && !out.contains(&i) {
                out.push(i);
            }
        }
        d.day += 1;
        let days = DAYS_IN_MONTH.get(d.month as usize).copied().unwrap_or(0);
        if days < d.day {
            d.day = 0;
            d.month += 1;
            if 11 < d.month {
                d.month = 0;
                d.year += 1;
            }
        }
        if out.len() == total {
            return out;
        }
        if to.day <= d.day && to.month <= d.month && to.year <= d.year && (to.day < d.day || to.month < d.month || to.year < d.year || to.hour == 0) {
            return out;
        }
    }
}

/// The catch-up's order, `FUN_14044A2F0`: by month, then date, then day of week, then hour (an "any" sorts last; the
/// date's "any" is 0 on one side and -1 on the other in the engine's test, kept). 1: a after b, -1: before, 0: same.
pub fn engine_cmp(a: &Sched, b: &Sched) -> i32 {
    let step = |x: i8, y: i8| -> i32 {
        if x == -1 {
            return 1;
        }
        if y == -1 {
            return -1;
        }
        if x >= y {
            1
        } else {
            -1
        }
    };
    if (a.month == -1 && b.month == -1) || a.month == b.month {
        if ((a.date == 0 && b.date == -1) || a.date == b.date) && ((a.dow == -1 && b.dow == -1) || a.dow == b.dow) {
            if (a.hour == -1 && b.hour == -1) || a.hour == b.hour {
                return 0;
            }
            return step(a.hour, b.hour);
        }
        // the engine compares the field it stopped on: the date, or the day of week when the dates matched
        if !((a.date == 0 && b.date == -1) || a.date == b.date) {
            return step(a.date, b.date);
        }
        return step(a.dow, b.dow);
    }
    step(a.month, b.month)
}

/// `FUN_1406534F0` (se38268): the engine's partition of `v[lo..=hi]` around `v[lo]`; returns the pivot's place.
fn partition(v: &mut [usize], keys: &[Sched], lo: usize, hi: usize) -> usize {
    let cmp = |a: usize, b: usize| engine_cmp(&keys[a], &keys[b]);
    let (mut i, mut j) = (lo, hi);
    let mut k = lo;
    if lo < hi {
        'outer: loop {
            while cmp(v[j], v[lo]) < 1 {
                let mut m = k;
                loop {
                    if 0 < cmp(v[m], v[lo]) {
                        break;
                    }
                    m += 1;
                    if j <= m {
                        break 'outer;
                    }
                }
                v.swap(m, j);
                k = m;
                i = m;
            }
            j -= 1;
            if j <= i {
                break;
            }
        }
    }
    v.swap(lo, j);
    j
}

/// `FUN_1406535E0` (se38269): the engine's quicksort of `v[lo..=hi]` (its tail loop bounded by the list's last index).
fn quicksort(v: &mut [usize], keys: &[Sched], mut lo: usize, hi: usize) {
    loop {
        if hi <= lo {
            return;
        }
        let p = partition(v, keys, lo, hi);
        if p != 0 {
            quicksort(v, keys, lo, p - 1);
        }
        if v.len() - 1 <= p {
            break;
        }
        lo = p + 1;
    }
}

/// `FUN_14064B500`'s sort of the window's packages (indices into `keys`): one partition of the whole list, then each side.
pub fn engine_sort(v: &mut [usize], keys: &[Sched]) {
    let n = v.len();
    if n < 2 {
        return;
    }
    let p = partition(v, keys, 0, n - 1);
    if p != 0 {
        quicksort(v, keys, 0, p - 1);
    }
    if p < n - 1 {
        quicksort(v, keys, p + 1, n - 1);
    }
}

/// A PLDT location as `TESPackage::sub_140437AC0` (`+0x447610`) turns it into a point for the actor.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum LocationPoint {
    /// type 0 (near a reference): the reference's position (none: no point)
    Reference(Option<Vec3>),
    /// type 1 (in a cell): the cell's own reference's position (`FUN_140292600`), else the cell's grid origin with z 0
    /// (`TESObjectCELL +0x274AC0`), else nothing (an interior without one: flag bit 0 of +0x40)
    Cell(Option<Vec3>),
    /// type 2 (or no location): the actor's package-start position (`Character +0x2BB260`); type 3: its editor location
    /// (vfunc +0x298)
    Actor(Vec3),
    /// types 4 and 5 (an object, an object type): the running package's target's position, the actor's own without one
    Target(Vec3),
    /// type 6: the actor's linked reference's position
    Linked(Option<Vec3>),
    /// types 8 and 9 (aliases): the alias's reference's position, the actor's own without one
    Alias(Vec3),
}

impl LocationPoint {
    pub fn point(&self) -> Option<Vec3> {
        match *self {
            LocationPoint::Reference(p) | LocationPoint::Cell(p) | LocationPoint::Linked(p) => p,
            LocationPoint::Actor(p) | LocationPoint::Target(p) | LocationPoint::Alias(p) => Some(p),
        }
    }
}

/// The package types (TESPackage +0x24) the long catch-up places, and how (`FUN_14064B500`'s switch).
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum OldPackage {
    /// 0 Find: with a target that exists and is enabled, at the target (an object, not an actor, without flags 0x820 is
    /// also activated by the actor); else at the location's point
    Find { target: Option<(Vec3, bool)>, location: LocationPoint },
    /// 1 Follow: at the target when it exists, is enabled and is not the player
    Follow { target: Option<Vec3> },
    /// 3 Eat, 4 Sleep, 5 Wander, 6 Travel: at the location's point
    AtLocation { location: LocationPoint },
}

/// The procedures of a procedure-tree package (type 18), as the init-location visitor
/// (`BGSVisitProceduresInitActorLocation`, vtable `0x14168B310`) sees them, in the tree's order: each one's vfunc
/// `+0x50` either places the actor (and the visit stops) or passes.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Procedure {
    /// Travel `+0x435FB0`: its destination location (the placement asks for a randomised spot when the destination is
    /// not a point or wider than fAIRandomizeInitialLocationMinRadius)
    Travel { centre: Vec3, point: bool, radius: f32 },
    /// Wander `+0x4425D0`: its location
    Wander { centre: Vec3 },
    /// Sandbox `+0x42B9C0`: its location (randomised); passes when the actor's +0xC0 flags 0x3C000 are set. (With a
    /// current target that is an idle marker it hands that reference instead, which the long catch-up does not use.)
    Sandbox { centre: Vec3, actor_flags_3c000: bool },
    /// Sleep `+0x434360` and Sit `+0x433C00`: the furniture target's location (passes with no target; Sit also when the
    /// actor already has furniture)
    Furniture { target: Option<Vec3> },
    /// Patrol `+0x427360`: hands its current patrol point's reference, which the long catch-up does not use: found, no move
    Patrol,
    /// Eat, Guard, Wait, HoldPosition, KeepAnEyeOn, Say, Dialogue, Acquire, Flee, Unlock, Done: the base slot
    /// (`+0x40B2C0`, which only allocates): passes
    Passes,
}

/// Where `FUN_14064B500` puts the actor for one package (None: it stays).
pub fn placement_old(p: &OldPackage) -> Option<Vec3> {
    match *p {
        OldPackage::Find { target: Some((pos, true)), .. } => Some(pos),
        OldPackage::Find { location, .. } => location.point(),
        OldPackage::Follow { target } => target,
        OldPackage::AtLocation { location } => location.point(),
    }
}

/// The type-18 branch: the first procedure (tree order) that places decides; its location's centre is the actor's new
/// position (the location's vfunc +0x38), or a furniture target's.
pub fn placement_tree(procs: &[Procedure]) -> Option<Vec3> {
    for p in procs {
        match *p {
            Procedure::Travel { centre, .. } | Procedure::Wander { centre } => return Some(centre),
            Procedure::Sandbox { actor_flags_3c000: true, .. } => continue,
            Procedure::Sandbox { centre, .. } => return Some(centre),
            Procedure::Furniture { target: Some(t) } => return Some(t),
            Procedure::Furniture { target: None } | Procedure::Passes => continue,
            Procedure::Patrol => return None,
        }
    }
    None
}

/// Travel's randomise request (`+0x435FB0`: set unless the destination is a point no wider than 200).
pub fn travel_randomizes(point: bool, radius: f32) -> bool {
    !(point && radius <= RANDOMIZE_INITIAL_LOCATION_MIN_RADIUS)
}

/// A path for the virtual follower: its nodes and, for each segment, whether it is a link (a door's teleport: no
/// length, `FUN_14114C860`).
#[derive(Clone, Debug, PartialEq)]
pub struct VirtualPath {
    pub nodes: Vec<Vec3>,
    pub links: Vec<bool>,
}

impl VirtualPath {
    /// `FUN_141121820`: the plan length (xy) from node `a` to node `b`.
    fn len(&self, a: usize, b: usize) -> f32 {
        (a..b).filter(|&i| !self.links.get(i).copied().unwrap_or(false)).map(|i| self.nodes[i + 1].sub(self.nodes[i]).len_xy()).sum()
    }
    /// `FUN_141123570`: the point at parameter `t` (node index + fraction).
    pub fn at(&self, t: f32) -> Vec3 {
        let i = (t.max(0.0) as usize).min(self.nodes.len().saturating_sub(1));
        if i + 1 >= self.nodes.len() {
            return self.nodes[i];
        }
        let f = t - i as f32;
        self.nodes[i].add(self.nodes[i + 1].sub(self.nodes[i]).scale(f))
    }
}

/// The virtual follower's step (`+0x1171F60`): `speed` (the actor's speed for the path's gait, ActorState
/// `+0x1120B10`) x `elapsed` along the path from parameter `t`, but no further than the goal less `arrive` (the
/// arrival radius, +0x8C, unless the path's +0x83 flags say otherwise: pass 0), walking segment by segment (a link is
/// crossed whole: the engine warps to its far node). Returns the new parameter and whether the goal was reached.
pub fn follow_virtual(path: &VirtualPath, t: f32, speed: f32, elapsed: f32, arrive: f32) -> (f32, bool) {
    let n = path.nodes.len();
    if n < 2 || speed <= 0.0 || elapsed <= 0.0 {
        return (t, false);
    }
    let mut dist = speed * elapsed;
    let i0 = (t.max(0.0) as usize).min(n - 1);
    // the distance left to the goal (`FUN_1411218E0` from t to the last node) less the arrival radius
    let first = if i0 + 1 < n && !path.links.get(i0).copied().unwrap_or(false) { path.nodes[i0 + 1].sub(path.nodes[i0]).len_xy() * (1.0 - (t - i0 as f32)) } else { 0.0 };
    let left = first + path.len((i0 + 1).min(n - 1), n - 1) - arrive;
    let mut arrives = false;
    if 0.0 <= left && left < dist {
        dist = left;
        arrives = true;
    }
    let mut frac = t - i0 as f32;
    let mut i = i0;
    while 0.0 < dist && i < n - 1 {
        let seg = if path.links.get(i).copied().unwrap_or(false) { 0.0 } else { path.nodes[i + 1].sub(path.nodes[i]).len_xy() };
        if dist < seg * (1.0 - frac) {
            frac += dist / seg;
            return (i as f32 + frac, arrives);
        }
        dist -= seg * (1.0 - frac);
        frac = 0.0;
        i += 1;
    }
    (i as f32 + frac, arrives || i >= n - 1)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn s(month: i8, dow: i8, date: i8, hour: i8, mc: bool) -> Sched {
        Sched { month, dow, date, hour, minute: 0, must_complete: mc }
    }

    #[test]
    fn elapsed_crosses_midnight_once() {
        // timescale 20: an hour of game time is 180 real seconds
        assert_eq!(elapsed_since(10.0, 12.0, 20.0), Some(360.0));
        assert_eq!(elapsed_since(23.0, 1.0, 20.0), Some(360.0));
        assert_eq!(elapsed_since(5.0, 5.0, 20.0), None);
        assert!(long_catch_up(false, 901.0) && !long_catch_up(false, 900.0) && !long_catch_up(true, 5000.0));
    }

    #[test]
    fn the_window_takes_must_complete_packages_whose_start_came_round() {
        // a must-complete 08:00 package and a 20:00 one; a plain one; from 06:00 to 10:00 the same day: both
        // must-complete ones pass on the first day only if their start <= now's hour (10): 08:00 does, 20:00 doesn't
        let list = [s(-1, -1, 0, 8, true), s(-1, -1, 0, 20, true), s(-1, -1, 0, 9, false)];
        let d = |hour, day| Date { hour, day, month: 4, year: 201 };
        assert_eq!(scheduled_in_window(&list, d(6, 10), d(10, 10), 3), vec![0]);
        // a day later: every must-complete one (the first day's bound is 24)
        assert_eq!(scheduled_in_window(&list, d(6, 10), d(10, 11), 3), vec![0, 1]);
    }

    #[test]
    fn the_engine_order_puts_any_last() {
        let keys = [s(-1, -1, 0, 20, true), s(-1, -1, 0, 8, true), s(-1, -1, 0, -1, true), s(-1, -1, 0, 12, true)];
        let mut v = vec![0, 1, 2, 3];
        engine_sort(&mut v, &keys);
        assert_eq!(v, vec![1, 3, 0, 2]);
        assert_eq!(engine_cmp(&keys[1], &keys[0]), -1);
        assert_eq!(engine_cmp(&keys[2], &keys[0]), 1);
    }

    #[test]
    fn placements() {
        let at = Vec3::new(100.0, 200.0, 0.0);
        assert_eq!(placement_old(&OldPackage::AtLocation { location: LocationPoint::Reference(Some(at)) }), Some(at));
        assert_eq!(placement_old(&OldPackage::Find { target: Some((at, false)), location: LocationPoint::Cell(None) }), None);
        let tree = [Procedure::Passes, Procedure::Furniture { target: None }, Procedure::Travel { centre: at, point: true, radius: 0.0 }];
        assert_eq!(placement_tree(&tree), Some(at));
        assert_eq!(placement_tree(&[Procedure::Patrol, Procedure::Wander { centre: at }]), None);
        assert!(!travel_randomizes(true, 200.0) && travel_randomizes(true, 201.0) && travel_randomizes(false, 0.0));
    }

    #[test]
    fn the_virtual_follower_walks_by_speed_and_stops_short_of_the_goal() {
        let p = VirtualPath { nodes: vec![Vec3::ZERO, Vec3::new(100.0, 0.0, 0.0), Vec3::new(100.0, 100.0, 0.0)], links: vec![false, false] };
        // 80 u/s for 1 s: 80 along the first segment
        let (t, done) = follow_virtual(&p, 0.0, 80.0, 1.0, 0.0);
        assert!((t - 0.8).abs() < 1e-5 && !done);
        // 150: half the second segment
        let (t, _) = follow_virtual(&p, 0.0, 150.0, 1.0, 0.0);
        assert!((t - 1.5).abs() < 1e-5);
        assert_eq!(p.at(1.5), Vec3::new(100.0, 50.0, 0.0));
        // far enough: stops 20 short of the goal (the arrival radius), arrived
        let (t, done) = follow_virtual(&p, 0.0, 1000.0, 1.0, 20.0);
        assert!((t - 1.8).abs() < 1e-5 && done);
        // a link is crossed whole
        let q = VirtualPath { nodes: vec![Vec3::ZERO, Vec3::new(5000.0, 0.0, 0.0), Vec3::new(5000.0, 50.0, 0.0)], links: vec![true, false] };
        let (t, _) = follow_virtual(&q, 0.0, 25.0, 1.0, 0.0);
        assert!((t - 1.5).abs() < 1e-5);
    }

    /// The game's data: Must Complete packages exist and carry schedules the window reads (packages.txt).
    #[test]
    fn the_games_must_complete_packages() {
        let Some(text) = crate::ai::test_data("packages.txt") else { return };
        let npcs: Vec<u32> = text.lines().filter_map(|l| l.strip_prefix("N ")).filter_map(|l| u32::from_str_radix(l.split(' ').next()?, 16).ok()).collect();
        let pk = crate::packages::Packages::parse(&text, &npcs);
        let mc: Vec<Sched> = pk.by_form.values().map(Sched::of).filter(|s| s.must_complete).collect();
        assert!(!mc.is_empty());
        let scheduled = mc.iter().filter(|s| s.hour >= 0).count();
        let d = |day| Date { hour: 12, day, month: 7, year: 201 };
        let got = scheduled_in_window(&mc, d(1), d(3), 3);
        assert!(got.len() <= mc.len() && got.windows(2).all(|w| w[0] < w[1]), "{} of {} ({} with an hour)", got.len(), mc.len(), scheduled);
        let mut v = got.clone();
        engine_sort(&mut v, &mc);
        let mut sorted = v.clone();
        sorted.sort();
        assert_eq!(sorted, got, "the sort permutes");
    }
}
