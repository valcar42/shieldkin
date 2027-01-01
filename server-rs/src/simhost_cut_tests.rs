//! (r1136, 12-29) Walks cut in one pass, as a fast travel cuts them (`alias_walks`, `cut_walk`, storyactors.rs `cut_place`): who else stands
//! where a walk is left. Needs the catalogue, its navmesh and the build's load doors (tools/test/proof_env.sh); without them "not checked".
use super::*;
use crate::papyrus::model::{bodies_looked_here, set_characters_by_space, set_room_sees_all, WALK_END_ROOM};
use crate::story::Story;
use std::collections::BTreeSet;

type P = [f32; 3];
/// (who, the space and place its walk began at, its destination: 0 its editor place, its package's radius)
type Walk = (u32, u32, P, u32, f32);

/// batch-1229-0947 (whole leg 01, a tick of 704 ms), its first fast travel: the walks cut whole in one pass, from where the run's saves had
/// the walkers; the lengths its log says (`walks its alias Travel ... (N units`) are met to the unit from these.
const PASS_0947: [Walk; 37] = [
    (0x0001_981F, 0x0000_003C, [-29167.9, -83739.6, -2898.1], 0x0000_0000, 0.0),
    (0x0001_9820, 0x0003_A184, [730.0, -183.7, 0.0], 0x0000_0000, 2000.0),
    (0x0001_98A9, 0x0001_6A04, [-909.7, 997.3, 576.0], 0x0000_0000, 2000.0),
    (0x0001_98B6, 0x0000_003C, [-66185.4, 97703.1, -13894.8], 0x0000_0000, 2000.0),
    (0x0001_98FA, 0x0001_6DFE, [-5366.3, -1729.6, -18.6], 0x0000_0000, 2000.0),
    (0x0001_98FB, 0x0001_6D71, [-173653.9, 2494.5, -3902.1], 0x0000_0000, 2000.0),
    (0x0001_9A1E, 0x0000_003C, [-101852.0, 81096.1, -12444.4], 0x0000_0000, 2000.0),
    (0x0001_9A23, 0x0000_003C, [-103570.4, 80257.2, -12291.5], 0x0000_0000, 1000.0),
    (0x0001_9A2F, 0x0000_003C, [-101554.9, 81169.6, -12498.7], 0x0000_0000, 2000.0),
    (0x0001_9DD7, 0x0001_6BDB, [-634.0, -200.1, 64.1], 0x0001_6CCC, 0.0),
    (0x0001_9DD8, 0x0001_6BDB, [-584.5, 251.9, 64.1], 0x0000_0000, 500.0),
    (0x0001_9DDA, 0x0001_6BB4, [172950.8, -96782.7, 11115.4], 0x0004_45E1, 0.0),
    (0x0001_9DEB, 0x0001_6BB4, [174945.9, -101179.1, 11495.1], 0x0004_4A2E, 500.0),
    (0x0001_9DF7, 0x0001_6BB4, [174008.7, -93006.0, 11136.0], 0x0000_0000, 500.0),
    (0x0001_9DF8, 0x0001_6BB4, [173994.5, -93172.2, 11134.9], 0x0004_4A4D, 500.0),
    (0x0001_9E08, 0x0001_3A5C, [1408.0, 48.0, 0.5], 0x0006_58C7, 0.0),
    (0x0001_A680, 0x0001_A26F, [25167.1, -6982.7, -3401.8], 0x0005_D1B0, 500.0),
    (0x0001_A687, 0x0001_A26F, [22867.7, -7767.5, -3478.6], 0x0000_0000, 1000.0),
    (0x0001_A6A4, 0x0001_A26F, [24436.7, -7380.9, -3395.5], 0x0000_0000, 500.0),
    (0x0001_A6A5, 0x0001_A26F, [24255.5, -3740.0, -2934.2], 0x0000_0000, 500.0),
    (0x0001_A6B6, 0x0000_003C, [34248.4, 103540.1, -13248.0], 0x0000_0000, 2000.0),
    (0x0001_A6BD, 0x0000_003C, [27881.5, 105755.8, -13797.5], 0x0000_0000, 2000.0),
    (0x0001_B08B, 0x0000_003C, [135508.7, 13172.3, -11939.2], 0x0000_0000, 500.0),
    (0x0001_B124, 0x0001_691D, [130883.1, 36544.4, -12274.0], 0x0000_0000, 1000.0),
    (0x0001_B12B, 0x0001_691D, [131409.6, 36118.7, -12273.8], 0x0000_0000, 1000.0),
    (0x0001_B12C, 0x0001_691D, [131409.6, 36118.7, -12273.8], 0x0000_0000, 1000.0),
    (0x0001_B12E, 0x0001_691D, [130612.0, 36205.9, -12275.8], 0x0000_0000, 2000.0),
    (0x0001_B13C, 0x0001_691D, [136555.0, 38661.4, -12508.7], 0x0000_0000, 2000.0),
    (0x0001_C23F, 0x0001_380E, [6.3, -3937.8, -0.0], 0x0003_6EA3, 500.0),
    (0x0001_F325, 0x0001_6DFE, [-5256.9, -1509.2, -16.0], 0x0000_0000, 500.0),
    (0x0002_C927, 0x0000_003C, [20078.5, -15442.2, -4510.1], 0x0000_0000, 1000.0),
    (0x0003_50B8, 0x0000_003C, [-84288.1, 5021.3, -4233.9], 0x0000_0000, 500.0),
    (0x0401_77DD, 0x0401_7728, [248.9, 57.6, 6.9], 0x0000_0000, 500.0),
    (0x0001_348A, 0x0000_003C, [19271.6, -44337.6, 88.3], 0x0000_0000, 2000.0),
    (0x0001_A678, 0x0001_65A3, [-815.5, 2284.8, -80.0], 0x000D_16D4, 500.0),
    (0x0001_9DD1, 0x0001_6BD2, [-1408.2, 449.8, 64.5], 0x0004_4671, 500.0),
    (0x0001_B117, 0x0001_691D, [140255.4, 38669.1, -12937.2], 0x0000_0000, 1000.0),
];

fn story() -> Option<Story> {
    let cat = std::env::var("SK_CATALOG").map(std::path::PathBuf::from).ok().or_else(|| Some(std::path::PathBuf::from(std::env::var("HOME").ok()?).join(".cache/sk-allq/catalog")));
    let Some(cat) = cat.filter(|c| c.join("bindings.txt").exists()) else {
        crate::proofinputs::not_checked("r1136 no catalogue (SK_CATALOG, else ~/.cache/sk-allq/catalog)");
        return None;
    };
    let st = Story::load(&cat).expect("the story loads");
    if st.navmesh().is_none() || st.load_doors() == 0 {
        crate::proofinputs::not_checked("r1136 no navmesh (SK_NAVMESH, else beside the catalogue) or no load doors (SK_CELL_CACHE)");
        return None;
    }
    Some(st)
}

/// Every one of `walks` over (or `part` of the way) at the clock's jump, in one `alias_walks`. Its log lines.
fn cut(st: &mut Story, walks: &[Walk], part: f64) -> Vec<String> {
    let mut r = Region::for_space(0x3C, None, WorldData::default(), &BTreeMap::new(), false);
    for &(who, space, at, ..) in walks {
        assert!(st.model_mut().place_in(who, space, at), "{who:08X} is placed where its walk began");
    }
    for &(who, _, _, dest, radius) in walks {
        let from = st.ref_place(who).unwrap();
        let to = if dest == 0 { st.editor_place(who) } else { st.ref_place(dest) }.expect("a place to go to");
        st.model_mut().plan_walk_end(who, from, dest, radius);
        r.alias_walks.insert(who, AliasWalk { pkg: 0xE73CA, dest, to, from, started: 0.0, done_at: 100.0 / part, done: false, wait: 0.0, total: 0.0, walked: 0.0, moved_at: 0.0, at: from, alone: 0.0, held: 0.0 });
    }
    let c0 = crate::passcost::thread_cpu_ns();
    let log = alias_walks(&mut r, st, 100.0, |_| false).into_iter().filter(|l| l.contains("cut short")).collect();
    println!("r1136 {} walks cut in a pass of {:.1} ms of CPU", walks.len(), (crate::passcost::thread_cpu_ns() - c0) as f64 / 1e6);
    log
}

/// (SK_CHARACTERS_BY_SPACE) The pass of the 704 ms tick: everyone is left where he was left before, to the bit, and who stands near is asked
/// of the characters of his space, not of every reference with a state. Counted, never timed. =0: a look through 30,998 a walk.
#[test]
fn a_fast_travels_cuts_ask_only_the_characters_of_their_space() {
    let mut run = Vec::new();
    for on in [false, true] {
        let Some(mut st) = story() else { return };
        set_room_sees_all(Some(false)); // (as r1123's rule and the cuts asked before; with it on both ask the index)
        set_characters_by_space(Some(on));
        let l0 = bodies_looked_here();
        let log = cut(&mut st, &PASS_0947, 1.0);
        let looked = bodies_looked_here() - l0;
        set_characters_by_space(None);
        set_room_sees_all(None);
        let left: Vec<_> = PASS_0947.iter().map(|w| st.ref_place(w.0).map(|(s, p)| (w.0, s, p.map(f32::to_bits)))).collect();
        println!("r1136 by space {on}: {} walks cut, {looked} references gone through", log.len());
        run.push((log, left, looked));
    }
    let (off, on) = (&run[0], &run[1]);
    assert_eq!(off.0.len(), PASS_0947.len(), "every walk is cut: {:?}", off.0);
    assert_eq!(off.0, on.0, "the same cuts");
    assert_eq!(off.1, on.1, "everyone left at the same place, to the bit");
    assert!(off.2 > 1_000_000, "off: all of them for each walk: {}", off.2);
    assert!(on.2 * 5 < off.2, "on: the characters of the walk's space: {} of {}", on.2, off.2);
}

/// Who stands in `who`'s room now: any enabled character of the game's data or the story's, found by a look through all of them.
fn in_the_room_of(st: &Story, who: u32) -> Vec<(u32, f32)> {
    let (space, at) = st.ref_place(who).expect("placed");
    let m = st.model();
    let all: BTreeSet<u32> = m.world.refs.keys().chain(m.ref_pos.keys()).copied().collect();
    let near = |r: u32| st.ref_place(r).filter(|p| p.0 == space && (p.1[2] - at[2]).abs() < 180.0).map(|p| (r, ((p.1[0] - at[0]).powi(2) + (p.1[1] - at[1]).powi(2)).sqrt()));
    all.into_iter().filter(|&r| r != who && r != 0x14 && st.is_actor(r) && st.is_enabled(r)).filter_map(near).filter(|n| n.1 < WALK_END_ROOM - 0.5).collect()
}

/// (SK_ROOM_SEES_ALL) THE INVARIANT: a walk that is cut leaves its walker in nobody. Two logged fast travels put one character exactly on
/// another in the Bannered Mare (000DDDC9); two who go one road together (Windhelm's 0001B12B and 0001B12C, from one spot in the
/// saves) are cut on the way; three whose way is all crowded, from its start on. =0: each stands in another, which is the fault.
#[test]
fn a_cut_walk_leaves_its_walker_in_nobody() {
    const WHITERUN: u32 = 0x0001_A26F;
    const MARE_SPOT: u32 = 0x000D_DDC9;
    let carlotta: Walk = (0x0001_A675, WHITERUN, [24589.0, -7009.0, -3385.0], MARE_SPOT, 256.0);
    let sigurd: Walk = (0x000C_DD73, WHITERUN, [23960.0, -8924.0, -3381.0], MARE_SPOT, 400.0);
    let brenuin = |at: P| -> Walk { (0x0002_C90F, WHITERUN, at, MARE_SPOT, 500.0) };
    let windhelm = |who: u32| *PASS_0947.iter().find(|w| w.0 == who).unwrap();
    let by_the_spot = |who: u32| -> Walk { (who, 0x0001_605E, [-125.0, -1100.0, 68.0], MARE_SPOT, 0.0) };
    let runs: [(&str, Vec<Walk>, Vec<Walk>, f64); 4] = [
        // (the run, those whose walk had ended, those cut in the pass, how far on their way)
        ("batch-1229-1019", vec![carlotta], vec![brenuin([21329.0, -4142.0, -2991.0])], 1.0),
        ("batch-1229-0959", vec![carlotta, brenuin([23972.0, -7490.0, -3389.0])], vec![sigurd], 1.0),
        ("one road", vec![], vec![windhelm(0x0001_B12B), windhelm(0x0001_B12C)], 0.5),
        ("a crowded start", vec![], vec![by_the_spot(0x0001_A675), by_the_spot(0x0002_C90F), by_the_spot(0x000C_DD73)], 0.001),
    ];
    for on in [false, true] {
        for (run, ended, going, part) in &runs {
            let Some(mut st) = story() else { return };
            set_room_sees_all(Some(on));
            st.model_mut().travel_ends_in_radius = false; // (as those builds were; r1123's own rule is its own test's)
            for &(who, space, at, dest, _) in ended {
                assert!(st.model_mut().place_in(who, space, at));
                st.model_mut().arrive(who, dest);
            }
            let log = cut(&mut st, going, *part);
            assert_eq!(log.len(), going.len(), "{run}: {log:?}");
            let stacked: Vec<_> = going.iter().map(|w| (w.0, in_the_room_of(&st, w.0))).filter(|n| !n.1.is_empty()).collect();
            println!("r1136 {run}, room {on}: {:?}; in another: {stacked:08X?}", going.iter().map(|w| st.ref_place(w.0).unwrap()).collect::<Vec<_>>());
            set_room_sees_all(None);
            assert_eq!(stacked.is_empty(), on, "{run}, SK_ROOM_SEES_ALL {on}: {stacked:08X?}");
        }
    }
}

/// The index says what a look through everything says, also of those the story moved, and again after the world itself changed.
#[test]
fn the_characters_of_a_space_are_those_a_full_look_finds() {
    let Some(mut st) = story() else { return };
    for &(who, space, at, ..) in &PASS_0947 {
        assert!(st.model_mut().place_in(who, space, at));
    }
    let mut full: BTreeMap<u32, BTreeSet<u32>> = BTreeMap::new();
    let m = st.model();
    for &r in m.world.refs.keys().chain(m.refs.keys()).chain(m.ref_pos.keys()).chain(m.ref_cell.keys()) {
        if let Some((s, _)) = st.ref_place(r).filter(|_| st.is_actor(r)) {
            full.entry(s).or_default().insert(r);
        }
    }
    assert!(full.len() > 500, "{} spaces with characters", full.len());
    for (&space, who) in &full {
        assert_eq!(&m.characters_in(space), who, "{space:08X}");
    }
    const MARE: u32 = 0x0001_605E;
    let gone = 0x0008_13BA; // (placed in the Bannered Mare, never moved)
    assert!(full.get_mut(&MARE).unwrap().remove(&gone));
    std::rc::Rc::make_mut(&mut st.model_mut().world.refs).remove(&gone);
    assert_eq!(st.model().characters_in(MARE), full[&MARE], "the index is made again when the world changed");
}

/// (r1158, SK_ALIAS_WALK_ARRIVES) An alias walk of 100 s, looked at every tenth of a second: a body close behind does not hold it; one 700
/// behind from 20 to 30 s stops its clock for those 10; one 200 short of the end until 130 s ends it then; one that never comes gives the
/// alarm once and ends it after twice its time and 10 s. Off: 100 s. Needs the story only.
#[test]
fn r1158_an_alias_walk_waits_for_its_body() {
    let Some(mut st) = story() else { return };
    let who = 0x0001_A67F;
    for on in [true, false] {
        st.model_mut().alias_walk_arrives = on;
        st.model_mut().walk_arrives = !on; // (each switch its own)
        let mut run = |lag: &dyn Fn(f64) -> f32| {
            let at = (0x3C, [0.0; 3]);
            let mut w = AliasWalk { pkg: 1, dest: 2, to: at, from: at, started: 0.0, done_at: 100.0, done: false, wait: 0.0, total: 0.0, walked: 0.0, moved_at: 0.0, at, alone: 0.0, held: 0.0 };
            let (mut t, mut log) = (0.0, Vec::new());
            while t < 400.0 && t < w.done_at {
                t += 0.1;
                st.model_mut().walk_lag.insert(who, lag(t));
                w = alias_walk_waits(&st, who, w, t, &mut log);
            }
            (t, log.iter().filter(|l| l.contains("WALK ALARM")).count())
        };
        for (got, want, alarms) in [
            (run(&|_| 40.0), 100.0, 0),
            (run(&|t| if (20.0..30.0).contains(&t) { 700.0 } else { 40.0 }), 110.0, 0),
            (run(&|t| if t < 130.0 { 200.0 } else { 40.0 }), 130.0, 0),
            (run(&|_| 200.0), 210.0, 1),
        ] {
            let (want, alarms) = if on { (want, alarms) } else { (100.0, 0) };
            assert!((got.0 - want).abs() < 0.5 && got.1 == alarms, "on {on}: {got:?}, not {want} s, {alarms} alarms");
        }
    }
}
