//! Patrol: `BGSProcedurePatrol` and its route (`PatrolActorPackageData`) (docs/re/AI.md 17.4), SkyrimVR.exe 1.4.15.
//!
//! - Start (Func9 0x1404271B0): the route from parameter 0 (the start reference), parameter 2 "Repeatable?" and
//!   parameter 3 "Start At Nearest?" (SE 41522), the radius from parameter 1; no route: fail.
//! - The route (SE 41530): the start reference, then its linked reference (the default keyword, `sub_1402A8110(ref, 0)`),
//!   and so on until a reference repeats or a link is missing. A repeat with "Repeatable?" makes a loop that starts
//!   again at the repeated node; without it the repeated reference is added once more and the route ends there.
//! - The next node (SE 41523 / the same rule in SE 41533): forward, the end of a loop goes back to the loop's start; the
//!   end of a route that is not a loop turns back (ping-pong) when repeatable and ends it when not; backward likewise.
//!   Nodes another actor holds (SE 11769) are skipped while some node is free.
//! - Going to a node (SE 28184), arriving (SE 28185) and passing (0x1404283A0): below. The walk itself is the
//!   navigation layer's; a furniture node is sat in through the SitSleep exec state (ai::sitsleep); a stop lasts the
//!   node's patrol idle time (0x140428730, `at_stop`); the idle played at an idle marker is each game's, not modelled.
use super::sandbox::RefId;

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Route {
    /// the nodes in order (+0x18, count +0x28)
    pub nodes: Vec<RefId>,
    /// +0x34: the route closes a loop starting at `loop_start` (+0x30)
    pub looping: bool,
    pub loop_start: usize,
    /// +0x38: the current node
    pub at: usize,
    /// +0x35: walking forward
    pub forward: bool,
}

/// SE 41530: the route from `start`, following `link` (the linked reference, None at the end).
pub fn build(start: RefId, link: &dyn Fn(RefId) -> Option<RefId>, repeatable: bool) -> Route {
    let mut r = Route { nodes: vec![start], forward: true, ..Default::default() };
    let mut cur = start;
    while let Some(next) = link(cur) {
        if let Some(i) = r.nodes.iter().position(|&n| n == next) {
            if repeatable {
                r.looping = true;
                r.loop_start = i;
            } else {
                r.nodes.push(next);
            }
            break;
        }
        r.nodes.push(next);
        cur = next;
    }
    r
}

/// SE 41523 without the reservation retry: move to the next node; false = the route has ended (not repeatable).
pub fn advance(r: &mut Route, repeatable: bool) -> bool {
    let n = r.nodes.len();
    let i = r.at;
    let (next, more) = if !r.forward {
        if i == 0 {
            if !repeatable {
                (0, false)
            } else if !r.looping {
                r.forward = true;
                ((n != 1) as usize, true)
            } else {
                (0, false) // (a loop never runs backward; the engine leaves the index at -1 here)
            }
        } else {
            (i - 1, true)
        }
    } else if i + 1 == n {
        if !repeatable {
            (i, false)
        } else if !r.looping {
            r.forward = false;
            (if n == 1 { 0 } else { i - 1 }, true)
        } else {
            (r.loop_start, true)
        }
    } else {
        (i + 1, true)
    };
    r.at = next;
    more
}

/// What kind of reference a node is (for its radius and whether it may be passed).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum NodeKind {
    IdleMarker,
    XMarker,
    XMarkerHeading,
    Furniture,
    Other,
}

/// SE 28200: the arrival radius at a node: 35 at an idle marker; the patrol radius (parameter 1), raised to 35 when it
/// is 0 or the node is an XMarkerHeading.
pub fn node_radius(patrol_radius: f32, kind: NodeKind) -> f32 {
    if kind == NodeKind::IdleMarker {
        return 35.0;
    }
    if (patrol_radius == 0.0 || kind == NodeKind::XMarkerHeading) && patrol_radius <= 35.0 {
        return 35.0;
    }
    patrol_radius
}

/// fAIPatrolHysteresisWidth (exe 50; no master overrides it).
pub const PATROL_HYSTERESIS: f32 = 50.0;

/// SE 28184's "pass through" (+0x50): a marker node (idle marker, XMarker, XMarkerHeading) is passed rather than stopped
/// at, unless it has a patrol idle time (SE 28201 > 0), the running package holds the actor (its +0x48 data +9), or the
/// route has fewer than 3 nodes and the actor is already within 2 x (radius + fAIPatrolHysteresisWidth) of it (same
/// cell or worldspace; SE 28218).
pub fn passes_through(kind: NodeKind, idle_time: f32, package_holds: bool, route_len: usize, near: bool) -> bool {
    matches!(kind, NodeKind::IdleMarker | NodeKind::XMarker | NodeKind::XMarkerHeading) && idle_time <= 0.0 && !package_holds && !(route_len < 3 && near)
}

/// The height a passing actor may be off its node (0x1404283A0 builds the node's location, 0x1403F59E0, with radius + hysteresis and
/// 0x43340000).
pub const PATROL_HEIGHT: f32 = 180.0;

/// (r927, `SK_PATROL_PASS_HEIGHT`, default on; 0: as before, the height left out) Origin: Riverwood's gate guard 0001B743, his three
/// markers on the walkway: he passed them from the road 300 units under it and never climbed.
pub fn pass_height_on() -> bool {
    match PASS_HEIGHT.load(std::sync::atomic::Ordering::Relaxed) {
        1 => false,
        2 => true,
        _ => std::env::var("SK_PATROL_PASS_HEIGHT").map_or(true, |v| v != "0"),
    }
}
static PASS_HEIGHT: std::sync::atomic::AtomicU8 = std::sync::atomic::AtomicU8::new(0);
/// (r927) Tests: `SK_PATROL_PASS_HEIGHT` for this process (None: the environment's).
pub fn set_pass_height(v: Option<bool>) {
    PASS_HEIGHT.store(match v { None => 0, Some(false) => 1, Some(true) => 2 }, std::sync::atomic::Ordering::Relaxed);
}

/// 0x1403F5CD0 on the node's location: near enough to pass it, `d` = (dx, dy, dz) from the node: |dz| within `PATROL_HEIGHT` and the
/// plane distance within the node's radius + fAIPatrolHysteresisWidth.
pub fn within_node(d: (f32, f32, f32), radius: f32, height: bool) -> bool {
    let r = radius + PATROL_HYSTERESIS;
    (!height || d.2.abs() <= PATROL_HEIGHT) && d.0 * d.0 + d.1 * d.1 <= r * r
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum NodeStep {
    /// keep walking to the node
    Walk,
    /// arrived (the mover's arrival): stop here (state 3)
    Arrive,
    /// passing: within radius + hysteresis, go on to the next node
    Next,
    /// the route ended: the leaf succeeds
    Done,
}

/// 0x1404283A0's choice at the current node: `passing` = its pass-through flag, `arrived` = the mover arrived,
/// `within` = inside node radius + fAIPatrolHysteresisWidth.
pub fn at_node(r: &mut Route, repeatable: bool, passing: bool, arrived: bool, within: bool) -> NodeStep {
    if !passing {
        return if arrived { NodeStep::Arrive } else { NodeStep::Walk };
    }
    if !arrived && !within {
        return NodeStep::Walk;
    }
    if advance(r, repeatable) {
        NodeStep::Next
    } else {
        NodeStep::Done
    }
}

/// (r963) `SK_PATROL_ONE_NODE_STAYS` (default on; 0: off, as before): a repeatable patrol whose next node is the furniture the actor is in
/// (a route of one node) leaves it seated. Before, it stood up and sat down again each time the node's idle time was up: Helgen's
/// archers 00105EE3 and 00106B85 (MQ101ArcherPatroLinkedRefSkipFallout, one linked furniture each: 00105EE4, 00106B86), whose seat
/// went to every game and back about every 2 s for the whole of leg 00.
pub fn one_node_stays_on() -> bool {
    std::env::var("SK_PATROL_ONE_NODE_STAYS").map_or(true, |v| v.trim() != "0") // (r963, 12-22) Helgen's two archers' seat flapping
}

/// What an actor stopped at a node does (`at_stop`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum StopStep {
    /// stay at the node
    Stay,
    /// leave for the next node (`Route::at` is it now)
    Next,
    /// the route ended: the leaf succeeds
    Done,
}

/// (mq-run round 369) The choice of an actor stopped at its current node. `idle`: the node's patrol idle time (the reference's
/// XPRD, seconds; None: it has none, or the export does not carry it); `stopped_for`: the seconds since it stopped there; `full(i)`:
/// node `i` is held by other actors (a furniture with no free marker).
/// (r927) Decompiled: 0x140428730, the update at a stop. The time since the stop is counted up by each update and compared with the
/// node's XPRD time: under it the actor stays (an idle marker's idle is played over and over meanwhile: each game's, not modelled); at
/// it or over, the next node (0x14073BBF0, `advance`), and the leaf succeeds where a route that does not repeat ends. OPEN: that call
/// passes 0 for "skip the nodes other actors hold" (passing a node, 0x1404283A0, passes 1), so the engine does not skip here; this does.
pub fn at_stop(r: &mut Route, repeatable: bool, idle: Option<f32>, stopped_for: f32, full: &dyn Fn(usize) -> bool) -> StopStep {
    if idle.is_some_and(|t| stopped_for < t) {
        return StopStep::Stay;
    }
    for _ in 0..r.nodes.len().max(1) {
        if !advance(r, repeatable) {
            return StopStep::Done;
        }
        if !full(r.at) {
            break;
        }
    }
    StopStep::Next
}

#[cfg(test)]
mod tests {
    use super::*;

    /// (mq-run round 369) The Patrol leaf's choice at a stop. The stay itself is NOT the engine's decompiled rule (AI.md 17.4a OPEN:
    /// PatrolActorPackageData's update at a stop): this pins what the server does instead and that no number is made up -- the
    /// node's XPRD time (the patrol side file's `PI` line) when it has one, no wait when it has none.
    #[test]
    fn round369_a_stop_lasts_the_nodes_idle_time_and_no_longer() {
        let free = |_: usize| false;
        // 1 -> 2 -> 3 -> 1, repeatable; node 1 has an idle time of 8 s (a `PI` line), node 2 has none
        let l = [(1, 2), (2, 3), (3, 1)];
        let mut r = build(1, &chain(&l), true);
        assert_eq!(at_stop(&mut r, true, Some(8.0), 0.0, &free), StopStep::Stay);
        assert_eq!(at_stop(&mut r, true, Some(8.0), 7.99, &free), StopStep::Stay);
        assert_eq!(r.at, 0, "staying moves nothing");
        assert_eq!(at_stop(&mut r, true, Some(8.0), 8.0, &free), StopStep::Next, "the idle time is up: on to the next node");
        assert_eq!(r.at, 1);
        // a node with no idle time: no wait, whether the export says 0 or does not carry XPRD at all
        assert_eq!(at_stop(&mut r, true, None, 0.0, &free), StopStep::Next);
        assert_eq!(r.at, 2);
        assert_eq!(at_stop(&mut r, true, Some(0.0), 0.0, &free), StopStep::Next);
        assert_eq!(r.at, 0, "the loop closes");
        // a node other actors hold is skipped while another is free; when every one is held it still moves on one node
        assert_eq!(at_stop(&mut r, true, None, 0.0, &|i| i == 1), StopStep::Next);
        assert_eq!(r.at, 2);
        assert_eq!(at_stop(&mut r, true, None, 0.0, &|_| true), StopStep::Next);
        // a route that does not repeat ends at its last node, after that node's idle time
        let mut r = build(1, &chain(&[(1, 2)]), false);
        assert_eq!(at_stop(&mut r, false, None, 0.0, &free), StopStep::Next);
        assert_eq!(at_stop(&mut r, false, Some(3.0), 1.0, &free), StopStep::Stay);
        assert_eq!(at_stop(&mut r, false, Some(3.0), 3.5, &free), StopStep::Done);
        // the same inputs, the same answer (the sim's determinism)
        let (mut a, mut b) = (build(1, &chain(&l), true), build(1, &chain(&l), true));
        for k in 0..12 {
            let idle = [Some(2.0), None, Some(0.5)][a.at];
            assert_eq!(at_stop(&mut a, true, idle, k as f32 * 0.25, &free), at_stop(&mut b, true, idle, k as f32 * 0.25, &free));
            assert_eq!(a.at, b.at);
        }
    }

    fn chain(links: &[(RefId, RefId)]) -> impl Fn(RefId) -> Option<RefId> + '_ {
        move |r| links.iter().find(|l| l.0 == r).map(|l| l.1)
    }

    #[test]
    fn routes_loop_or_ping_pong() {
        // A -> B -> C -> A: a loop when repeatable
        let l = [(1, 2), (2, 3), (3, 1)];
        let mut r = build(1, &chain(&l), true);
        assert_eq!((r.nodes.clone(), r.looping, r.loop_start), (vec![1, 2, 3], true, 0));
        let seq: Vec<usize> = (0..5).map(|_| { advance(&mut r, true); r.at }).collect();
        assert_eq!(seq, vec![1, 2, 0, 1, 2]);
        // not repeatable: the repeated node once more, then the end
        let mut r = build(1, &chain(&l), false);
        assert_eq!(r.nodes, vec![1, 2, 3, 1]);
        assert!(advance(&mut r, false) && advance(&mut r, false) && advance(&mut r, false));
        assert!(!advance(&mut r, false), "the end");
        // A -> B -> C, repeatable: back and forth
        let l = [(1, 2), (2, 3)];
        let mut r = build(1, &chain(&l), true);
        assert!(!r.looping);
        let seq: Vec<usize> = (0..6).map(|_| { advance(&mut r, true); r.at }).collect();
        assert_eq!(seq, vec![1, 2, 1, 0, 1, 2]);
    }

    /// (r927) 0x1403F59E0 / 0x1403F5CD0: under a walkway's marker is not at it, however near in the plane.
    #[test]
    fn r927_a_node_is_not_passed_from_under_it() {
        // Riverwood's gate guard on the road under marker 0001306F (his radius 128)
        let under = (12.7, -18.2, -301.7);
        assert!(!within_node(under, 128.0, true), "300 under it: not there");
        assert!(within_node(under, 128.0, false), "off: as before");
        assert!(within_node((0.0, 178.0, 180.0), 128.0, true) && !within_node((0.0, 178.0, 180.5), 128.0, true), "180 high, the edge in");
        assert!(!within_node((0.0, 178.5, 0.0), 128.0, true), "radius + 50 in the plane");
    }

    #[test]
    fn radius_and_passing() {
        assert_eq!(node_radius(200.0, NodeKind::IdleMarker), 35.0);
        assert_eq!(node_radius(0.0, NodeKind::Other), 35.0);
        assert_eq!(node_radius(20.0, NodeKind::XMarkerHeading), 35.0);
        assert_eq!(node_radius(200.0, NodeKind::XMarkerHeading), 200.0);
        assert!(passes_through(NodeKind::XMarker, 0.0, false, 3, false));
        assert!(!passes_through(NodeKind::XMarker, 5.0, false, 3, false), "an idle time stops the actor there");
        assert!(!passes_through(NodeKind::Furniture, 0.0, false, 3, false));
        assert!(!passes_through(NodeKind::XMarker, 0.0, false, 2, true), "a short route stops at a node it is already near");
        assert!(passes_through(NodeKind::XMarker, 0.0, false, 3, true));
        let mut r = build(1, &chain(&[(1, 2), (2, 3)]), false);
        assert_eq!(at_node(&mut r, false, true, false, true), NodeStep::Next);
        assert_eq!(at_node(&mut r, false, false, true, true), NodeStep::Arrive);
        assert_eq!(at_node(&mut r, false, true, true, true), NodeStep::Next);
        assert_eq!(at_node(&mut r, false, true, true, true), NodeStep::Done);
    }
}
