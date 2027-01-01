//! Escort: `BGSProcedureEscort`, docs/re/AI.md 17.7 and 25.1, SkyrimVR.exe 1.4.15 (r757). Func9 (start) 0x1404134E0 (SE 27721), Func12
//! (update) 0x1404136D0 (SE 27724) -> the body 0x1404138B0 (SE 27727), the wait test 0x140663D60 (SE 38529). The escorter walks to the
//! package's Destination; it waits for a follower who is behind it on the way and out of reach, and goes on once that follower is
//! within reach or ahead; it is done with success inside the Destination when no follower holds it.
//!
//! The procedure's inputs by its own numbers (a template's `p=` list maps them to its data; EscortPlayerWhenNear 00069665's
//! `p=0B,02,03,04,05,06,0D,11,13`): 0 Target to Escort (the escortee: `tgt=0,14`, the player), 1 Number of Followers, 2 Destination,
//! 3 Distance to Wait for Follower(s) (W), 4 / 5 Follower Min / Max Distance (a non-player follower's own escort-follow: not modelled),
//! 6 Ride Horse? (not modelled), 7 PreferPreferredPath?, 8 Run If Behind Distance.
//!
//! **Co-op (the server's choice; the engine has exactly one player, AI.md 25.1 "The player for the engine").** The escortee resolved
//! once at the start is the player, and the player is every party member: each one is a follower. The engine keeps the last follower's
//! answer (+0x36); with several players the escorter waits only when every follower would hold it: the nearest one decides (any player
//! near or ahead: it walks). That is the server's rule already for the scenes' escort (sk-papyrus scenes.rs `escort_near`, mq-run round
//! 248: "every player is a follower and the nearest one decides") and for the alias escort walk (server simhost `escort_step`, round
//! 151: it walks while a player is near or the party is ahead); it is reused here, not invented. A follower in another space (behind a
//! load door) is behind and out of reach (simhost `escort_step`: "a player still in the space the walk left ... is behind its door").
//!
//! The path lengths (lenE, lenF): the engine asks Pathing for both actors' paths to the Destination (step 3 below). Here they are the
//! straight-line distances to the Destination's centre, both alike (AI.md 17.7's server rule for a walk with no path; OPEN: the
//! follower's own navmesh path, as the scenes' escort asks it since round 250, is not asked by the region's runner).
//!
//! Not modelled (said where it acts): the turn to face the first follower while waiting (5 degrees: turning isn't modelled, as
//! Travel's arrival turn), the speed flags (the decision is made, `Speed`; the sim's travel activity walks at its one gait, as Flee's
//! run), a non-player follower's own escort-follow package (input 4 / 5: such a follower is only measured), mounted and furniture
//! escorts (0x1404143C0, SE 27728, not read).

/// fAIEscortStartStopDelayTime (exe 0x141E96B50, no master overrides it): the wait test and the walk / stop decision run at most once
/// in this many seconds (the exec state's timer +0x30, reset after every valid wait test, every stop and every new path).
pub const START_STOP_DELAY: f32 = 1.0;
/// fAIEscortHysteresisWidth (exe 0x141E96B30): added to the wait distance while the escorter is pathing, so it stops beyond W + 50
/// and sets off again within W.
pub const HYSTERESIS: f32 = 50.0;
/// The package's own escort distance when the package is not an old-style escort package (type 2: TESEscortPackageData +0x10): 256.
pub const PACKAGE_ESCORT_DISTANCE: f32 = 256.0;
/// The floor of that distance (0x140663D60: at least 200).
pub const MIN_ESCORT_DISTANCE: f32 = 200.0;
/// fAIEscortWaitDistanceInterior: the wait distance for an escorter whose target is not the player, in an interior cell.
pub const WAIT_DISTANCE_INTERIOR: f32 = 512.0;
/// fAIEscortWaitDistanceExterior: outside, the package's distance times this (an escorter whose target is not the player).
pub const WAIT_DISTANCE_EXTERIOR_MULT: f32 = 2.0;
/// Input 8 "Run If Behind Distance" when absent (the update's default; the template's own data has 500).
pub const RUN_IF_BEHIND_DEFAULT: f32 = 250.0;
/// `within` (falling behind): the follower's squared distance beyond this share of the squared wait distance (2/3 on the lengths).
pub const WITHIN_SHARE_SQ: f32 = 0.44444;

/// The wait distance the test compares with (0x140663D60): input 3 when it is not zero; else the package's own escort distance at
/// least `MIN_ESCORT_DISTANCE`, as it is when the escorter's target is the player (the process flag SE 38181 the follower fill sets),
/// else `WAIT_DISTANCE_INTERIOR` in an interior cell or that distance x `WAIT_DISTANCE_EXTERIOR_MULT` outside (AI.md 17.7's reading of
/// "that distance": the package's).
pub fn wait_distance(input3: f32, escorting_player: bool, interior: bool) -> f32 {
    if input3 != 0.0 {
        return input3;
    }
    let d = PACKAGE_ESCORT_DISTANCE.max(MIN_ESCORT_DISTANCE);
    if escorting_player {
        d
    } else if interior {
        WAIT_DISTANCE_INTERIOR
    } else {
        d * WAIT_DISTANCE_EXTERIOR_MULT
    }
}

/// One follower as the wait test reads it: the straight-line distance from the escorter, and the follower's path length to the
/// Destination (`f32::INFINITY` for both: a follower in another space).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Follower {
    pub dist: f32,
    pub len: f32,
}

/// The wait test's answer for one follower (0x140663D60): `wait`, the escorter should wait for it; `within`, it is falling behind
/// (beyond 2/3 of the reach, not beyond the reach: the speed choice reads it).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Test {
    pub wait: bool,
    pub within: bool,
}

/// The wait test for one follower: only when the escorter's path is the shorter (`len_e < f.len`: the follower is behind on the way)
/// is the distance looked at, against `w` plus `HYSTERESIS` while the escorter is pathing.
pub fn wait_test(len_e: f32, f: Follower, w: f32, pathing: bool) -> Test {
    if len_e >= f.len {
        return Test::default(); // ahead of the escorter (or level with it): it never holds it
    }
    let reach = w + if pathing { HYSTERESIS } else { 0.0 };
    let (d2, r2) = (f.dist * f.dist, reach * reach);
    Test { wait: d2 > r2, within: d2 > WITHIN_SHARE_SQ * r2 && d2 <= r2 }
}

/// The speed the walk asks for (step 6): `Run` when the player is a follower and the escorter's path is longer than the nearest
/// follower's by more than input 8 (the follower is ahead); else `Walk` when a follower is falling behind; else the package's own.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Speed {
    Run,
    Walk,
    Package,
}

/// The exec state's part the update keeps: +0x30 the timer, +0x34 started, +0x36 waiting, the falling-behind flag, +0x38 the
/// escorter's path length and +0x3C the least follower path length at the last valid test.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct State {
    pub timer: f32,
    pub started: bool,
    pub waiting: bool,
    pub within: bool,
    pub len_e: f32,
    pub least_f: f32,
}

/// What the update decided.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Step {
    /// the timer runs: nothing else this update (the escorter goes on as it is: walking its path, or standing)
    Keep,
    /// done without success (no Destination, an invalid one, no follower): it stops
    Fail,
    /// inside the Destination and no follower holds it: done with success
    Done,
    /// inside the Destination but a follower holds it: nothing more this update
    Hold,
    /// not inside, a follower holds it: an escorter still pathing stops; a standing one turns to face the first follower
    Wait,
    /// not inside, no follower holds it: it paths to the Destination at this speed (a new path only when it is not pathing yet)
    Walk(Speed),
}

/// The update (0x1404138B0, in order: 25.1's steps 1-6). `dt`: the update's seconds; `dest`: the Destination resolved and valid;
/// `followers`: every follower (co-op: every party member); `len_e`: the escorter's path length to the Destination; `inside`: the
/// escorter inside the Destination (the Location's inside test, AI.md 7.4); `pathing`: it is pathing now (`Actor::IsPathing`); `w`:
/// the wait distance (`wait_distance`); `run_if_behind`: input 8 (`RUN_IF_BEHIND_DEFAULT` when absent); `player_follows`: the player
/// is among the followers.
#[allow(clippy::too_many_arguments)]
pub fn update(st: &mut State, dt: f32, dest: bool, followers: &[Follower], len_e: f32, inside: bool, pathing: bool, w: f32, run_if_behind: f32, player_follows: bool) -> Step {
    // (1) the cadence
    if st.timer > 0.0 {
        st.timer -= dt;
        return Step::Keep;
    }
    // (Func9, once: no Destination or an empty follower set is done without success)
    st.started = true;
    // (2)
    if !dest || followers.is_empty() {
        return Step::Fail;
    }
    // (3) the wait test of every follower; co-op: it waits only when each one would hold it (the nearest one decides)
    let tests: Vec<Test> = followers.iter().map(|&f| wait_test(len_e, f, w, pathing)).collect();
    st.waiting = tests.iter().all(|t| t.wait);
    st.within = tests.iter().any(|t| t.within);
    st.len_e = len_e;
    st.least_f = followers.iter().map(|f| f.len).fold(f32::INFINITY, f32::min);
    st.timer = START_STOP_DELAY;
    // (4) arrival
    if inside {
        return if st.waiting { Step::Hold } else { Step::Done };
    }
    // (5) waiting
    if st.waiting {
        return Step::Wait;
    }
    // (6) walking: run when a follower is that far ahead, walk when one is falling behind, else the package's speed
    let speed = if player_follows && st.len_e > run_if_behind + st.least_f {
        Speed::Run
    } else if st.within {
        Speed::Walk
    } else {
        Speed::Package
    };
    Step::Walk(speed)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn f(dist: f32, len: f32) -> Follower {
        Follower { dist, len }
    }

    #[test]
    fn the_wait_distance_is_input_3_else_the_packages_by_the_target() {
        assert_eq!(wait_distance(600.0, true, false), 600.0, "Hadvar's MQ102HadvarEscortPlayerToRiverwood: its own 600");
        assert_eq!(wait_distance(0.0, true, false), 256.0, "a template package escorting the player: 256 as it is");
        assert_eq!(wait_distance(0.0, false, true), 512.0, "another target, inside: fAIEscortWaitDistanceInterior");
        assert_eq!(wait_distance(0.0, false, false), 512.0, "another target, outside: 256 x fAIEscortWaitDistanceExterior");
    }

    #[test]
    fn a_follower_ahead_never_holds_it_one_behind_holds_it_out_of_reach_with_the_hysteresis_while_pathing() {
        // ahead on the way (its path the shorter): never a wait, however far
        assert_eq!(wait_test(1000.0, f(5000.0, 900.0), 600.0, false), Test::default());
        // behind, within W: no wait; beyond 2/3 of it: falling behind
        assert_eq!(wait_test(1000.0, f(300.0, 1300.0), 600.0, false), Test { wait: false, within: false });
        assert_eq!(wait_test(1000.0, f(500.0, 1500.0), 600.0, false), Test { wait: false, within: true });
        // behind beyond W: a standing escorter waits at 620, a walking one only beyond W + 50
        assert_eq!(wait_test(1000.0, f(620.0, 1620.0), 600.0, false).wait, true);
        assert_eq!(wait_test(1000.0, f(620.0, 1620.0), 600.0, true), Test { wait: false, within: true });
        assert_eq!(wait_test(1000.0, f(660.0, 1660.0), 600.0, true).wait, true);
        // another space: behind and out of reach
        assert!(wait_test(1000.0, f(f32::INFINITY, f32::INFINITY), 600.0, true).wait);
    }

    /// The whole update over an escort of 3000 units at the sim's walk, the party of three at different distances: it waits while the
    /// party lags, resumes when the nearest member is within reach (or ahead), runs when a member is ahead by more than input 8, and
    /// arrives only once no member holds it; the decisions come once a second (the timer).
    #[test]
    fn three_players_it_waits_while_they_lag_resumes_when_the_nearest_catches_up_and_arrives() {
        let dest = 3000.0f32; // the Destination at x = 3000 (radius 150), the escorter starting at x = 0
        let (w, run_if, radius) = (600.0, 500.0, 150.0);
        let mut st = State::default();
        let mut x = 0.0f32;
        let mut pathing = false;
        let followers = |party: &[f32], x: f32| party.iter().map(|&p| f((x - p).abs(), (dest - p).abs())).collect::<Vec<_>>();
        let step = |st: &mut State, x: f32, party: &[f32], pathing: bool, dt: f32| {
            update(st, dt, true, &followers(party, x), (dest - x).abs(), (dest - x).abs() <= radius, pathing, w, run_if, true)
        };
        // (a) the party at -100, -300 and -900 behind: the nearest (100 off) is within reach: it walks (at the package's pace)
        assert_eq!(step(&mut st, x, &[-100.0, -300.0, -900.0], pathing, 0.1), Step::Walk(Speed::Package));
        pathing = true;
        // the decisions come once a second: the next nine updates (0.1 s each) keep what it does
        for _ in 0..9 {
            assert_eq!(step(&mut st, x, &[-100.0, -300.0, -900.0], pathing, 0.1), Step::Keep);
        }
        // (b) it walks on while the party stands: 80 units a second; it stops once the nearest member is beyond W + 50 (pathing)
        let party = [-100.0, -300.0, -900.0];
        let mut stopped_at = None;
        for k in 0..200 {
            x += 8.0; // 80 a second, 0.1 s an update
            match step(&mut st, x, &party, pathing, 0.1) {
                Step::Wait => {
                    stopped_at = Some((k, x));
                    pathing = false;
                    break;
                }
                Step::Keep | Step::Walk(_) => {}
                s => panic!("unexpected {s:?} at {x}"),
            }
        }
        let (_, at) = stopped_at.expect("it waits for the lagging party");
        assert!(at - (-100.0) > w + HYSTERESIS && at - (-100.0) <= w + HYSTERESIS + 80.0 + 8.0, "it stops past W + 50 of the nearest, within one decision's walk: {at}");
        // (c) standing, the members creep up: still beyond W (no hysteresis now): it waits; the third far behind never matters
        for gap in [640.0, 610.0] {
            st.timer = 0.0;
            let p = at - gap;
            assert_eq!(step(&mut st, at, &[p, p - 200.0, -2000.0], pathing, 0.1), Step::Wait, "the nearest {gap} behind");
        }
        // within W of the nearest: it sets off again, walking (a member falling behind: beyond 2/3 of W)
        st.timer = 0.0;
        let near = at - 500.0;
        assert_eq!(step(&mut st, at, &[near, near - 300.0, -2000.0], pathing, 0.1), Step::Walk(Speed::Walk), "within W: resumes; 500 > 2/3 x 600: falling behind, walk");
        // (d) a member runs ahead of it by more than input 8 (500): it runs
        st.timer = 0.0;
        assert_eq!(step(&mut st, at, &[at + 700.0, near, -2000.0], true, 0.1), Step::Walk(Speed::Run), "a member 700 ahead: run");
        // (e) at the Destination with the party lagging out of reach: it holds there, then is done once the nearest comes within reach
        st.timer = 0.0;
        assert_eq!(step(&mut st, dest - 100.0, &[1500.0, 1200.0, 0.0], false, 0.1), Step::Hold, "inside, the party 1400+ behind: it holds");
        st.timer = 0.0;
        assert_eq!(step(&mut st, dest - 100.0, &[2500.0, 1200.0, 0.0], false, 0.1), Step::Done, "inside, the nearest 400 off: done");
    }

    #[test]
    fn no_destination_or_no_follower_is_done_without_success() {
        let mut st = State::default();
        assert_eq!(update(&mut st, 0.1, false, &[f(10.0, 100.0)], 50.0, false, false, 600.0, 250.0, true), Step::Fail);
        let mut st = State::default();
        assert_eq!(update(&mut st, 0.1, true, &[], 50.0, false, false, 600.0, 250.0, true), Step::Fail);
    }

    #[test]
    fn a_follower_behind_a_load_door_holds_it_unless_another_is_near() {
        let mut st = State::default();
        let inside_house = f(f32::INFINITY, f32::INFINITY);
        assert_eq!(update(&mut st, 0.1, true, &[inside_house], 2000.0, false, false, 600.0, 250.0, true), Step::Wait);
        let mut st = State::default();
        assert_eq!(update(&mut st, 0.1, true, &[inside_house, f(200.0, 2200.0)], 2000.0, false, false, 600.0, 250.0, true), Step::Walk(Speed::Package));
    }
}
