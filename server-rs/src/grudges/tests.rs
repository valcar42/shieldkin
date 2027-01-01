use super::*;

const PA: &str = "aaaaaaaaaaaaaaaa";
const PB: &str = "bbbbbbbbbbbbbbbb";
const PC: &str = "cccccccccccccccc";

fn hit(kind: char, flags: u8, target: u32) -> Hit {
    Hit { target, dmg: 10.0, kind, base: 7.0, flags: flags | crate::hits::FLAG_FOE, src: 0, power: 0.0 }
}

fn view(id: u16, pid: &str, x: f32, y: f32) -> PlayerView {
    PlayerView { id, pid: pid.into(), pos: [x, y, 0.0], space: 0x3C }
}

struct Fixed(Option<Ambush>);
impl Placer for Fixed {
    fn ambush(&self, _: &PlaceCtx) -> Option<Ambush> {
        self.0
    }
}

fn ctx<'a>(players: &'a [PlayerView], unix: u64, placer: &'a dyn Placer) -> Ctx<'a> {
    Ctx { players, host: 1, unix, near_wipe: false, story_busy: false, placer }
}

const AMB: Fixed = Fixed(Some(Ambush { pos: [9000.0, 0.0, 0.0], yaw: 3.0 }));

fn party3() -> Vec<PlayerView> {
    vec![view(1, PA, 0.0, 0.0), view(2, PB, 100.0, 0.0), view(3, PC, 0.0, 100.0)]
}

/// A Grudges with everyone in the open, the party at levels 12, 10 and 8.
fn ready(squads: bool) -> Grudges {
    let mut g = Grudges::new(true, squads, None);
    let c = ctx(&[], 0, &AMB);
    for (id, pid, lvl) in [(1u16, PA, 12), (2, PB, 10), (3, PC, 8)] {
        g.on_event(id, pid, "tac", &format!("level {lvl}"), 0.0, &c);
        g.on_event(id, pid, "tac", "area wild", 0.0, &c);
    }
    g.on_event(1, PA, "tac", "day 10.0", 0.0, &c);
    g
}

fn fight(g: &mut Grudges, t: f64, kind: char, flags: u8, n: u32, target: u32) {
    for i in 0..n {
        g.on_hit(1, PA, &hit(kind, flags, target), t + i as f64 * 0.1, None);
    }
}

const BANDIT: u32 = 0x00039D01; // EncBandit02Melee1HNordM
const SURV_ID: u32 = 0x000A1B2C;

fn report(g: &mut Grudges, t: f64, unix: u64, id: u32, base: u32, flags: u8, fled: u8) {
    let c = ctx(&[], unix, &AMB);
    g.on_event(1, PA, "surv", &format!("{id:08X} {base:08X} 8 {flags} 100 200 0 0000003C {fled}"), t, &c);
}

/// Walk the party east for a minute, every game reporting its area each second as the real ones do (`areas`: id -> kind).
fn walk_with(g: &mut Grudges, t0: f64, unix: u64, placer: &dyn Placer, areas: &dyn Fn(u16) -> &'static str, near_wipe: bool, story_busy: bool) -> Vec<Out> {
    let mut all = Vec::new();
    for k in 0..=140 {
        let x = k as f32 * 40.0;
        let ps = vec![view(1, PA, x, 0.0), view(2, PB, x + 100.0, 0.0), view(3, PC, x, 100.0)];
        for (id, pid) in [(1u16, PA), (2, PB), (3, PC)] {
            g.on_event(id, pid, "tac", &format!("area {}", areas(id)), t0 + k as f64, &ctx(&[], 0, placer));
        }
        let mut c = ctx(&ps, unix, placer);
        c.near_wipe = near_wipe;
        c.story_busy = story_busy;
        all.extend(g.tick(t0 + k as f64, &c));
        if hunt_msg(&all).is_some() {
            break; // (the walk stops where the hunt starts; the test goes on from there)
        }
    }
    all
}

fn walk(g: &mut Grudges, t0: f64, unix: u64, placer: &dyn Placer) -> Vec<Out> {
    walk_with(g, t0, unix, placer, &|_| "wild", false, false)
}

// ---- slice 1: the profile ------------------------------------------------------------------------------------------------

#[test]
fn hits_and_tac_lines_build_a_per_character_profile() {
    let mut g = Grudges::new(true, true, None);
    let c = ctx(&[], 0, &AMB);
    g.on_event(1, PA, "tac", "char Brynja", 0.0, &c);
    g.on_event(2, PB, "tac", "char Eirik", 0.0, &c);
    fight(&mut g, 1.0, 'm', 1, 6, 0xA1);
    g.on_hit(2, PB, &hit('s', 2, 0xA1), 2.0, Some(900.0));
    g.on_hit(2, PB, &hit('r', 0, 0xA1), 2.1, Some(1500.0));
    for tag in ["school fire", "school fire", "shout", "heal", "armor heavy", "armor light", "armor none", "range 800"] {
        g.on_event(2, PB, "tac", tag, 3.0, &c);
    }
    let a = g.profile_of(PA, "Brynja");
    assert_eq!((a.get("melee"), a.get("power")), (6, 6));
    let b = g.profile_of(PB, "Eirik");
    assert_eq!((b.get("spell"), b.get("ranged"), b.get("sneak"), b.get("fire"), b.get("shout"), b.get("heal")), (1, 1, 1, 2, 1, 1));
    assert_eq!((b.get("heavy"), b.get("light"), b.get("bare")), (1, 1, 1));
    assert_eq!(b.range_n, 3);
    // the same player's other character is a different profile
    assert!(g.profile_of(PB, "Other").is_empty());
    // junk is dropped: an unknown tag, a school that is not one, a silly range, an unparsable day
    g.on_event(2, PB, "tac", "school plasma", 4.0, &c);
    g.on_event(2, PB, "tac", "range -4", 4.0, &c);
    g.on_event(2, PB, "tac", "range nan", 4.0, &c);
    g.on_event(2, PB, "tac", "bogus 1", 4.0, &c);
    assert_eq!(g.profile_of(PB, "Eirik").range_n, 3);
}

#[test]
fn the_profile_is_bounded_and_follows_recent_play() {
    let mut t = Tactics::default();
    t.add("melee", 1500);
    t.add("spell", 400);
    t.add("fire", 200); // total reaches WINDOW: everything halves
    assert_eq!((t.get("melee"), t.get("spell"), t.get("fire")), (750, 200, 100));
    for _ in 0..50_000 {
        t.add("ranged", 1);
    }
    assert!(t.n.iter().sum::<u32>() < WINDOW, "a long campaign never grows the profile past its window");
    assert!(t.share("ranged") > 0.8, "and what the player does now outweighs what they did long ago");
}

#[test]
fn a_flood_of_tac_lines_is_rate_limited() {
    let mut g = Grudges::new(true, true, None);
    let c = ctx(&[], 0, &AMB);
    for _ in 0..200 {
        g.on_event(1, PA, "tac", "shout", 1.0, &c);
    }
    assert!(g.profile_of(PA, "-").get("shout") <= 31, "{}", g.profile_of(PA, "-").get("shout"));
    assert!(g.stats.refused >= 170);
}

#[test]
fn the_ledger_restores_profiles_and_stays_bounded() {
    let dir = std::env::temp_dir().join(format!("sk-grudges-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let path = dir.join("grudges.txt");
    let _ = std::fs::remove_file(&path);
    {
        let mut g = Grudges::new(true, true, Some(path.clone()));
        let c = ctx(&[], 0, &AMB);
        g.on_event(1, PA, "tac", "char Brynja", 0.0, &c);
        fight(&mut g, 1.0, 'm', 2, 5, 0xA1);
        for i in 0..900 {
            // 900 snapshots' worth of changes: compaction keeps the file small
            g.on_event(1, PA, "tac", "shout", 100.0 + i as f64, &c);
        }
    }
    let lines = std::fs::read_to_string(&path).unwrap().lines().count();
    assert!(lines <= LEDGER_MAX_LINES + 1, "{lines} lines");
    let g = Grudges::new(true, true, Some(path.clone()));
    let p = g.profile_of(PA, "Brynja");
    assert_eq!((p.get("melee"), p.get("sneak")), (5, 5));
    assert!(p.get("shout") > 100, "{}", p.get("shout"));
    // a hand-written seed line gives every player a starting profile (the gym's all-melee party)
    std::fs::write(&path, "tac * * melee=60 power=10\n").unwrap();
    let g = Grudges::new(true, true, Some(path));
    assert_eq!(g.profile_of(PB, "x").get("melee"), 60);
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn weaknesses_come_from_the_shares() {
    let mut t = Tactics::default();
    t.add("melee", 30);
    assert_eq!(t.weaknesses().iter().map(|w| w.0).collect::<Vec<_>>(), vec![Weakness::MeleeHeavy]);
    let mut t = Tactics::default();
    t.add("spell", 20);
    t.add("melee", 10);
    t.add("sneak", 6);
    t.add("heal", 6);
    t.add("heavy", 8);
    t.add("shout", 4);
    let w: Vec<_> = t.weaknesses().into_iter().map(|w| w.0).collect();
    for want in [Weakness::Mage, Weakness::Sneak, Weakness::Healer, Weakness::HeavyArmour, Weakness::Shouter] {
        assert!(w.contains(&want), "{want:?} in {w:?}");
    }
    assert!(!w.contains(&Weakness::MeleeHeavy));
    // too few blows to say anything about a style
    let mut t = Tactics::default();
    t.add("melee", 3);
    assert!(t.weaknesses().is_empty());
}

// ---- the catalog and the squad ---------------------------------------------------------------------------------------------

#[test]
fn the_vanilla_catalog_has_the_families_and_the_counters_answer_each_tactic() {
    let cat = Catalog::vanilla();
    assert!(cat.entries.len() > 400 && cat.lists.len() >= 14);
    assert_eq!(cat.family_of(BANDIT), Some("bandit"));
    assert_eq!(cat.family_of(0x00044267), Some("forsworn")); // EncForsworn03MagicBretonF03
    assert_eq!(cat.family_of(0x00023ABE), Some("beast")); // EncWolf
    assert_eq!(cat.family_of(0x00013BBF), None, "a unique is no encounter base");
    assert!(!cat.res.is_empty() && !cat.wards.is_empty() && cat.detect.is_some() && !cat.shields.is_empty());
    for fam in ["bandit", "forsworn", "warlock"] {
        assert!(cat.factions.iter().any(|(f, _)| f == fam), "{fam} faction");
    }
    // each tactic has a counter in the bandit lists at the level band (a tracker for the sneak comes from the beast list)
    let party = [1u16, 2, 3];
    let _ = party;
    for (w, tag) in [
        (Weakness::Mage, "ward"),
        (Weakness::MeleeHeavy, "archer"),
        (Weakness::Sneak, "tracker"),
        (Weakness::Healer, "brute"),
        (Weakness::HeavyArmour, "flanker"),
        (Weakness::Shouter, "bash"),
    ] {
        let sq = pick_squad(&cat, "bandit", 12, 4, &[(w, 1.0)], 40, 7);
        let c: Vec<&Member> = sq.members.iter().filter(|m| m.counter == Some(w)).collect();
        assert_eq!(c.len(), 1, "{w:?}: {sq:?}");
        let e = cat.entry_of(c[0].base).unwrap();
        assert!(e.has(tag), "{w:?} -> {} {:?}", e.edid, e.tags);
    }
}

#[test]
fn a_squad_is_unmodified_vanilla_members_at_the_band_and_half_at_most_counters() {
    let cat = Catalog::vanilla();
    let weak: Vec<(Weakness, f64)> = vec![(Weakness::Mage, 0.9), (Weakness::MeleeHeavy, 0.8), (Weakness::Sneak, 0.7), (Weakness::Healer, 0.6), (Weakness::Shouter, 0.5)];
    for family in ["bandit", "forsworn", "warlock"] {
        for band in [1u32, 5, 12, 20, 30, 60] {
            for size in 1..=5usize {
                for seed in 0..12u64 {
                    let sq = pick_squad(&cat, family, band, size, &weak, 2 * size as u32 + 2, seed);
                    assert!(sq.members.len() <= size);
                    assert!(sq.counters() <= size / 2, "{family} band {band} size {size}: {} counters", sq.counters());
                    assert!(sq.cost <= sq.budget, "{sq:?}");
                    let mut seen = Vec::new();
                    for m in &sq.members {
                        // a member is an entry of a vanilla list, exactly as the catalog has it, never above the band
                        let e = cat.entries.iter().find(|e| e.base == m.base && e.list == m.list && e.level == m.level && e.edid == m.edid).expect("a catalog member, exactly as the vanilla list has it");
                        assert!(e.level <= band.max(1), "{} (level {}) above band {band}", e.edid, e.level);
                        let fam = cat.lists.iter().find(|l| l.form == e.list).unwrap().family.as_str();
                        assert!(fam == family || (fam == "beast" && m.counter == Some(Weakness::Sneak)), "{fam} in a {family} squad");
                        // one counter per tactic
                        if let Some(w) = m.counter {
                            assert!(!seen.contains(&w), "two counters for {w:?}");
                            seen.push(w);
                        }
                    }
                }
            }
        }
    }
}

#[test]
fn a_squad_is_deterministic_and_grows_with_the_party() {
    let cat = Catalog::vanilla();
    let weak = vec![(Weakness::Mage, 0.9), (Weakness::MeleeHeavy, 0.8)];
    let a = pick_squad(&cat, "bandit", 14, 3, &weak, 12, 99);
    let b = pick_squad(&cat, "bandit", 14, 3, &weak, 12, 99);
    assert_eq!(a, b, "the same hunt picks the same members");
    let sizes: Vec<usize> = (1..=5).map(|n| pick_squad(&cat, "bandit", 14, n, &weak, 2 * n as u32 + 2, 5).members.len()).collect();
    assert_eq!(sizes, vec![1, 2, 3, 4, 5], "{sizes:?}");
    // no weakness, no counters: a plain encounter of the family
    let plain = pick_squad(&cat, "bandit", 14, 4, &[], 10, 5);
    assert_eq!((plain.members.len(), plain.counters()), (4, 0));
    // a tactic the family cannot answer is skipped, never forced (a sneak against a squad of mages has a wolf to call on; with the beast list gone it has nothing)
    let mut no_beasts = Catalog::vanilla();
    no_beasts.lists.retain(|l| l.family != "beast");
    let sq = pick_squad(&no_beasts, "bandit", 14, 4, &[(Weakness::Sneak, 1.0)], 10, 5);
    assert_eq!(sq.counters(), 0);
    // the budget caps the cost: a small one makes a small, cheaper squad
    let tight = pick_squad(&cat, "bandit", 30, 5, &weak, 4, 3);
    assert!(tight.cost <= 4 && tight.members.len() < 5, "{tight:?}");
}

#[test]
fn the_level_band_follows_the_highest_and_the_mean() {
    assert_eq!(level_band(&[10]), 10);
    assert_eq!(level_band(&[12, 10, 8]), 11); // 0.5 x 12 + 0.5 x 10
    assert_eq!(level_band(&[30, 5]), 24); // 0.5 x 30 + 0.5 x 17.5 = 23.75
    assert_eq!(level_band(&[]), 1);
    assert_eq!(level_band(&[500]), MAX_LEVEL);
}

#[test]
fn the_survivors_own_counters_come_from_its_fight() {
    let cat = Catalog::vanilla();
    let mut f = Tactics::default();
    f.add("spell", 8);
    f.add("fire", 6);
    f.add("ranged", 4);
    f.add("melee", 2);
    f.add("sneak", 3);
    let cs = counters_for(&cat, &f, 12);
    assert!(cs.len() <= 3 && cs.len() >= 2, "{cs:?}");
    assert!(cs.iter().any(|c| matches!(c, Counter::Resist { element, grade: 50, .. } if element == "fire")), "{cs:?}");
    assert!(cs.iter().any(|c| matches!(c, Counter::Ward(_))), "{cs:?}");
    // a melee-only fight earns none
    let mut m = Tactics::default();
    m.add("melee", 20);
    assert!(counters_for(&cat, &m, 12).is_empty());
    // the potion's grade follows the level; every id is a vanilla record in the catalog
    let hot = |lvl| counters_for(&cat, &f, lvl).into_iter().find_map(|c| if let Counter::Resist { grade, potion, .. } = c { Some((grade, potion)) } else { None }).unwrap();
    assert_eq!(hot(5).0, 25);
    assert_eq!(hot(40).0, 75);
    assert!(cat.res.iter().any(|(_, g, p)| *p == hot(5).1 && *g == 25));
}

#[test]
fn the_simple_budget_is_the_directors_seam() {
    let d = SimpleBudget::default();
    assert_eq!((d.budget(1, 10), d.budget(3, 10), d.budget(5, 10), d.budget(9, 10)), (4, 8, 12, 12));
    assert!(d.allows(0.0, false));
    assert!(!d.allows(10.0, true), "a near-wipe is a relax");
    assert!(!d.allows(100.0, false) && d.allows(10.0 + NEAR_WIPE_COOLDOWN + 1.0, false));
}

#[test]
fn the_ring_placer_puts_the_ambush_ahead_and_out_of_reach() {
    let ps = [[0.0f32, 0.0, 0.0], [100.0, 50.0, 0.0]];
    for seed in 0..50u64 {
        let c = PlaceCtx { space: 0x3C, centre: [50.0, 25.0, 0.0], heading: [1.0, 0.0], players: &ps, seed };
        let a = RingPlacer.ambush(&c).expect("a point");
        assert!(a.pos[0] > 1800.0, "ahead of an eastbound party: {:?}", a.pos);
        assert!(ps.iter().all(|p| ((p[0] - a.pos[0]).powi(2) + (p[1] - a.pos[1]).powi(2)).sqrt() >= AMBUSH_MIN));
    }
}

// ---- part A: the survivor remembers -------------------------------------------------------------------------------------

#[test]
fn only_an_ordinary_foe_the_party_fought_in_the_open_is_remembered() {
    let mut g = ready(true);
    fight(&mut g, 1.0, 'm', 0, 4, SURV_ID);
    // a vanilla encounter base the party struck, exterior, a placed ref: remembered
    report(&mut g, 40.0, 1000, SURV_ID, BANDIT, 1 | 4, 0);
    assert_eq!(g.survivors().len(), 1);
    // refused: the game says story (flag 8); no encounter base (Ulfric); a spawn or a ref bit missing; not exterior; never struck
    report(&mut g, 41.0, 1000, SURV_ID, BANDIT, 1 | 4 | 8, 0);
    report(&mut g, 41.0, 1000, SURV_ID, 0x00013BBF, 1 | 4, 0);
    report(&mut g, 41.0, 1000, SURV_ID, BANDIT, 4, 0);
    report(&mut g, 41.0, 1000, SURV_ID, BANDIT, 1, 0);
    report(&mut g, 41.0, 1000, 0x000A9999, BANDIT, 1 | 4, 0);
    report(&mut g, 41.0, 1000, SURV_ID, 0x00023ABE, 1 | 4, 0); // a wolf is no survivor either (it is a tracker for a hunting party)
    let c = ctx(&[], 1000, &AMB);
    g.on_event(1, PA, "surv", "garbage", 41.0, &c);
    g.on_event(1, PA, "surv", "zz 1 8 5 1 2 3 3C 0", 41.0, &c);
    assert_eq!(g.survivors().len(), 1);
    assert!(g.stats.refused >= 8, "{}", g.stats.refused);
}

#[test]
fn a_survivor_keeps_what_the_party_did_in_its_fight_and_gets_cautious_when_it_flees() {
    let mut g = ready(true);
    fight(&mut g, 1.0, 'r', 0, 5, SURV_ID);
    fight(&mut g, 2.0, 's', 0, 5, SURV_ID);
    report(&mut g, 40.0, 1000, SURV_ID, BANDIT, 1 | 4, 1);
    let s = g.survivors()[0].clone();
    assert_eq!((s.fight.get("ranged"), s.fight.get("spell"), s.fled, s.cautious, s.family.as_str()), (5, 5, true, 1, "bandit"));
    // a second fight it runs from: more cautious (capped), the record keeps both fights, nobody is ranked up (no field for it)
    fight(&mut g, 400.0, 'm', 0, 3, SURV_ID);
    report(&mut g, 440.0, 2000, SURV_ID, BANDIT, 1 | 4, 1);
    report(&mut g, 441.0, 2000, SURV_ID, BANDIT, 1 | 4, 1);
    let s = &g.survivors()[0];
    assert_eq!((s.cautious, s.fight.get("ranged"), s.fight.get("melee")), (2, 5, 3));
    assert_eq!(g.survivors().len(), 1, "one record per actor");
}

#[test]
fn a_survivor_is_forgotten_after_three_game_days_and_when_it_dies() {
    let mut g = ready(true);
    fight(&mut g, 1.0, 'm', 0, 4, SURV_ID);
    report(&mut g, 40.0, 1000, SURV_ID, BANDIT, 1 | 4, 0);
    let ps = party3();
    g.tick(100.0, &ctx(&ps, 1100, &AMB));
    assert_eq!(g.survivors().len(), 1);
    // 2.9 days on: still there; 3.0: gone
    g.on_event(1, PA, "tac", "day 12.9", 101.0, &ctx(&[], 0, &AMB));
    g.tick(101.0, &ctx(&ps, 1200, &AMB));
    assert_eq!(g.survivors().len(), 1);
    g.on_event(1, PA, "tac", "day 13.0", 102.0, &ctx(&[], 0, &AMB));
    g.tick(102.0, &ctx(&ps, 1300, &AMB));
    assert!(g.survivors().is_empty());
    assert_eq!(g.stats.forgotten, 1);
    // a blow on it in the meantime keeps it
    let mut g = ready(true);
    fight(&mut g, 1.0, 'm', 0, 4, SURV_ID);
    report(&mut g, 40.0, 1000, SURV_ID, BANDIT, 1 | 4, 0);
    g.on_event(1, PA, "tac", "day 12.0", 50.0, &ctx(&[], 0, &AMB));
    fight(&mut g, 60.0, 'm', 0, 1, SURV_ID);
    g.on_event(1, PA, "tac", "day 14.5", 70.0, &ctx(&[], 0, &AMB));
    g.tick(80.0, &ctx(&ps, 1400, &AMB));
    assert_eq!(g.survivors().len(), 1, "seen again at day 12: 2.5 days");
    // and when it dies, the record ends
    g.on_killed(SURV_ID);
    assert!(g.survivors().is_empty());
}

#[test]
fn the_survivor_records_are_bounded_and_survive_a_restart() {
    let dir = std::env::temp_dir().join(format!("sk-grudges-s-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let path = dir.join("grudges.txt");
    let _ = std::fs::remove_file(&path);
    {
        let mut g = Grudges::new(true, true, Some(path.clone()));
        let c = ctx(&[], 0, &AMB);
        g.on_event(1, PA, "tac", "day 5.0", 0.0, &c);
        for i in 0..40u32 {
            let id = 0x000A0000 + i;
            g.on_hit(1, PA, &hit('m', 0, id), 1.0 + i as f64, None);
            g.on_event(1, PA, "surv", &format!("{id:08X} {BANDIT:08X} 8 5 1 2 3 0000003C {}", i % 2), 2.0 + i as f64, &ctx(&[], 1000 + i as u64, &AMB));
        }
        assert_eq!(g.survivors().len(), MAX_SURVIVORS);
    }
    let g = Grudges::new(true, true, Some(path));
    assert_eq!(g.survivors().len(), MAX_SURVIVORS);
    assert!(g.survivors().iter().all(|s| s.base == BANDIT && s.placed));
    let _ = std::fs::remove_dir_all(&dir);
}

// ---- the trigger, the caps and the flow --------------------------------------------------------------------------------

fn with_survivor(squads: bool, profile: &str) -> Grudges {
    let mut g = ready(squads);
    for tag in profile.split(';').filter(|s| !s.is_empty()) {
        g.on_event(1, PA, "tac", tag, 0.5, &ctx(&[], 0, &AMB));
    }
    fight(&mut g, 1.0, 'm', 0, 10, SURV_ID);
    report(&mut g, 40.0, 1000, SURV_ID, BANDIT, 1 | 4, 1);
    g.on_event(1, PA, "tac", "day 10.5", 41.0, &ctx(&[], 0, &AMB));
    g
}

fn area_static(a: &str) -> &'static str {
    match a {
        "town" => "town",
        "interior" => "interior",
        _ => "scene",
    }
}

/// What the host would answer a `hunt`: every base it was asked for, placed under NetIds.
fn placed_for(m: &Out) -> String {
    let p: Vec<&str> = m.payload.split_whitespace().collect();
    let mut bases = vec![p[8]];
    bases.extend(p.iter().skip_while(|x| **x != "M").skip(1).filter(|x| **x != "-").map(|x| x.split(':').next().unwrap()));
    format!("{} {}", p[0], bases.iter().enumerate().map(|(i, b)| format!("FF{:06X}:{b}", i + 1)).collect::<Vec<_>>().join(","))
}

fn hunt_msg(o: &[Out]) -> Option<&Out> {
    o.iter().find(|x| x.name == "hunt")
}

#[test]
fn a_hunt_goes_to_the_host_only_when_everything_allows_it() {
    let mut g = with_survivor(true, "");
    // too soon: it has not been gone long enough
    assert!(hunt_msg(&walk(&mut g, 100.0, 1100, &AMB)).is_none());
    // later (5 real minutes, a tenth of a game day), the party walking on open ground
    g.on_event(1, PA, "tac", "day 11.0", 200.0, &ctx(&[], 0, &AMB));
    let o = walk(&mut g, 300.0, 2000, &AMB);
    let m = hunt_msg(&o).expect("a hunt");
    assert_eq!(m.to, To::One(1), "only the host's game places it");
    let p: Vec<&str> = m.payload.split_whitespace().collect();
    assert_eq!(p[0], "1");
    assert_eq!(&p[1..7], ["0000003C", "9000", "0", "0", "3.000", "11"], "{}", m.payload);
    assert_eq!(&p[7..12], ["S", "00039D01", "000A1B2C", "1", "1"], "{}", m.payload);
    assert!(p.contains(&"M"));
    let members = p.iter().skip_while(|x| **x != "M").skip(1).count();
    assert_eq!(members, 2, "round(0.6 x 3 players) members");
    // the survivor is told what it carries (a melee fight: none) and it is the same actor (its ref)
    assert_eq!(p[13], "-");
    assert_eq!(g.active_hunt(), Some(1));
}

#[test]
fn why_idle_names_the_first_condition_that_holds_a_hunt_back() {
    let setup = || {
        let mut g = with_survivor(true, "");
        g.on_event(1, PA, "tac", "day 11.0", 200.0, &ctx(&[], 0, &AMB));
        g
    };
    let ps = party3();
    // the party stands (it has not walked): the route is the first thing missing; everything else holds
    let g = setup();
    let c = ctx(&ps, 2000, &AMB);
    let why = g.why_idle(300.0, &c);
    assert!(why.contains("not every game says its ground is wild") || why.contains("route"), "{why}");
    let mut g = setup();
    for (id, pid) in [(1u16, PA), (2, PB), (3, PC)] {
        g.on_event(id, pid, "tac", "area wild", 300.0, &ctx(&[], 0, &AMB));
    }
    assert!(g.why_idle(300.5, &c).contains("route is not clear"), "{}", g.why_idle(300.5, &c));
    let mut busy = ctx(&ps, 2000, &AMB);
    busy.story_busy = true;
    assert!(g.why_idle(300.5, &busy).contains("quest stage"));
    let mut wipe = ctx(&ps, 2000, &AMB);
    wipe.near_wipe = true;
    assert!(g.why_idle(300.5, &wipe).contains("director"));
    // a town in one game
    g.on_event(2, PB, "tac", "area town", 300.0, &ctx(&[], 0, &AMB));
    let why = g.why_idle(300.5, &c);
    assert!(why.contains("#2 town") && why.contains("not every game says its ground is wild"), "{why}");
    // too soon: the survivor has not been gone long enough
    let g = with_survivor(true, "");
    let mut g2 = g;
    for (id, pid) in [(1u16, PA), (2, PB), (3, PC)] {
        g2.on_event(id, pid, "tac", "area wild", 100.0, &ctx(&[], 0, &AMB));
    }
    let why = g2.why_idle(100.5, &ctx(&ps, 1100, &AMB));
    assert!(why.contains("no survivor is ready") && why.contains("away 100 s"), "{why}");
    // a walk to the point of a hunt: nothing is missing any more
    let mut g = setup();
    let _ = walk(&mut g, 300.0, 2000, &AMB);
    assert!(g.why_idle(500.0, &c).contains("a hunt is under way"));
}

#[test]
fn the_hunts_conditions_each_hold_it_back() {
    let setup = || {
        let mut g = with_survivor(true, "");
        g.on_event(1, PA, "tac", "day 11.0", 200.0, &ctx(&[], 0, &AMB));
        g
    };
    // a near-wipe, a story busy, a town / an interior / a scene in any one game
    {
        let mut g = setup();
        assert!(hunt_msg(&walk_with(&mut g, 300.0, 2000, &AMB, &|_| "wild", true, false)).is_none(), "a near-wipe holds it back");
        let mut g = setup();
        assert!(hunt_msg(&walk_with(&mut g, 300.0, 2000, &AMB, &|_| "wild", false, true)).is_none(), "a busy story holds it back");
        for area in ["town", "interior", "scene"] {
            let mut g = setup();
            assert!(hunt_msg(&walk_with(&mut g, 300.0, 2000, &AMB, &|id| if id == 2 { area_static(area) } else { "wild" }, false, false)).is_none(), "{area}");
        }
        // and the same walk with all of them in the wild does hunt (the test is not passing by accident)
        let mut g = setup();
        assert!(hunt_msg(&walk(&mut g, 300.0, 2000, &AMB)).is_some());
    }
    // a stale area report (a game gone quiet) is no report
    {
        let mut g = setup();
        let mut got = Vec::new();
        for k in 0..=100 {
            let x = k as f32 * 40.0;
            let ps = vec![view(1, PA, x, 0.0), view(2, PB, x + 100.0, 0.0), view(3, PC, x, 100.0)];
            got.extend(g.tick(1000.0 + k as f64, &ctx(&ps, 2000, &AMB))); // 1000 s after the area reports
        }
        assert!(hunt_msg(&got).is_none());
    }
    // standing still: no route to ambush on
    {
        let mut g = setup();
        let mut got = Vec::new();
        let ps = party3();
        for k in 0..=100 {
            for (id, pid) in [(1u16, PA), (2, PB), (3, PC)] {
                g.on_event(id, pid, "tac", "area wild", 300.0 + k as f64, &ctx(&[], 0, &AMB));
            }
            got.extend(g.tick(300.0 + k as f64, &ctx(&ps, 2000, &AMB)));
        }
        assert!(hunt_msg(&got).is_none());
    }
    // in a fight: the party struck something a moment ago
    {
        let mut g = setup();
        let mut got = Vec::new();
        for k in 0..=50 {
            g.on_hit(1, PA, &hit('m', 0, 0xB0B0), 300.0 + k as f64, None);
            for (id, pid) in [(1u16, PA), (2, PB), (3, PC)] {
                g.on_event(id, pid, "tac", "area wild", 300.0 + k as f64, &ctx(&[], 0, &AMB));
            }
            let x = k as f32 * 40.0;
            let ps = vec![view(1, PA, x, 0.0), view(2, PB, x + 100.0, 0.0), view(3, PC, x, 100.0)];
            got.extend(g.tick(300.0 + k as f64, &ctx(&ps, 2000, &AMB)));
        }
        assert!(hunt_msg(&got).is_none());
    }
    // the placer finds no ambush point: no hunt
    {
        let mut g = setup();
        let none = Fixed(None);
        assert!(hunt_msg(&walk(&mut g, 300.0, 2000, &none)).is_none());
    }
    // the feature off: nothing at all, not even a profile
    {
        let mut g = Grudges::new(false, false, None);
        g.on_hit(1, PA, &hit('m', 0, 1), 0.0, None);
        assert!(g.profile_of(PA, "-").is_empty());
        assert!(g.tick(1.0, &ctx(&party3(), 0, &AMB)).is_empty());
        assert!(g.on_event(1, PA, "surv", "x", 1.0, &ctx(&[], 0, &AMB)).is_empty());
    }
}

#[test]
fn the_host_places_it_everyone_is_told_once_and_a_late_joiner_hears_it_too() {
    let mut g = with_survivor(true, "");
    g.on_event(1, PA, "tac", "day 11.0", 200.0, &ctx(&[], 0, &AMB));
    let o = walk(&mut g, 300.0, 2000, &AMB);
    let placed = placed_for(hunt_msg(&o).expect("hunt"));
    let ids = placed.split_once(' ').unwrap().1.to_string();
    assert_eq!(ids.split(',').count(), 3, "the survivor and two members: {placed}");
    let c = ctx(&[], 2000, &AMB);
    let c = Ctx { host: 1, ..c };
    // a player who is not the host cannot place it; a stale hunt number does nothing
    assert!(g.on_event(2, PB, "hunt_placed", &placed, 400.0, &c).is_empty());
    assert!(g.on_event(1, PA, "hunt_placed", &placed.replacen("1 ", "7 ", 1), 400.0, &c).is_empty());
    // the host cannot add actors to the hunt: a base it was not asked for is not part of it
    assert!(g.on_event(1, PA, "hunt_placed", "1 FF000009:0003DEAD", 400.0, &c).is_empty());
    let o = g.on_event(1, PA, "hunt_placed", &format!("{placed},FF000099:00039D01"), 401.0, &c);
    assert_eq!(o.len(), 1);
    assert_eq!((o[0].name, o[0].to), ("hunt_roster", To::All));
    assert!(o[0].payload.starts_with("1 FF000001:00039D01:"), "{}", o[0].payload);
    assert_eq!(o[0].payload.split(',').count(), 3, "the extra, unasked one was dropped: {}", o[0].payload);
    // the same report again changes nothing: exactly once, no second roster, no second cap mark
    assert!(g.on_event(1, PA, "hunt_placed", &placed, 402.0, &c).is_empty());
    assert_eq!(g.stats.hunts, 1);
    // a game that joins while it lasts is told the roster
    let j = g.on_join(3);
    assert_eq!(j.len(), 1);
    assert_eq!((j[0].to, j[0].name), (To::One(3), "hunt_roster"));
    assert_eq!(j[0].payload, o[0].payload);
    // exactly one counter is marked in the roster: the party fought in melee, so archers answer (one tactic, one counter)
    assert_eq!(j[0].payload.matches(":c").count(), 1, "{}", j[0].payload);
    // the squad dissolves when all are dead
    assert!(g.on_killed(0xFF000001).is_empty());
    assert!(g.on_killed(0xFF000002).is_empty());
    let e = g.on_killed(0xFF000003);
    assert_eq!((e.len(), e[0].name, e[0].payload.as_str()), (1, "hunt_end", "1"));
    assert!(g.on_join(3).is_empty(), "nothing persists for the members");
    assert_eq!(g.active_hunt(), None);
}

#[test]
fn a_squad_that_outlives_its_time_dissolves_and_a_silent_host_cancels_the_hunt() {
    let mut g = with_survivor(true, "");
    g.on_event(1, PA, "tac", "day 11.0", 200.0, &ctx(&[], 0, &AMB));
    let o = walk(&mut g, 300.0, 2000, &AMB);
    assert!(hunt_msg(&o).is_some());
    // the host never answers: the hunt is dropped after the wait, and costs no cap
    let ps = party3();
    let t = 480.0;
    g.tick(t, &ctx(&ps, 2100, &AMB));
    assert_eq!((g.active_hunt(), g.stats.hunts, g.stats.denied), (None, 0, 1));
    // placed later (after the backoff), then the TTL ends it
    let mut g = with_survivor(true, "");
    g.on_event(1, PA, "tac", "day 11.0", 200.0, &ctx(&[], 0, &AMB));
    walk(&mut g, 300.0, 2000, &AMB);
    let c = ctx(&[], 2000, &AMB);
    g.on_event(1, PA, "hunt_placed", "1 FF000001:00039D01", 362.0, &c);
    assert_eq!(g.tick(362.0 + HUNT_TTL - 1.0, &ctx(&ps, 2900, &AMB)).len(), 0);
    let e = g.tick(362.0 + HUNT_TTL + 1.0, &ctx(&ps, 3000, &AMB));
    assert!(e.iter().any(|x| x.name == "hunt_end"));
}

#[test]
fn a_refusal_by_the_hosts_engine_costs_nothing_and_waits_before_trying_again() {
    let mut g = with_survivor(true, "");
    g.on_event(1, PA, "tac", "day 11.0", 200.0, &ctx(&[], 0, &AMB));
    walk(&mut g, 300.0, 2000, &AMB);
    assert_eq!(g.active_hunt(), Some(1));
    let c = ctx(&[], 2000, &AMB);
    g.on_event(1, PA, "hunt_denied", "1 town", 362.0, &c);
    assert_eq!((g.active_hunt(), g.stats.denied, g.stats.hunts), (None, 1, 0));
    // not again for 45 s, whatever the conditions
    let ps = vec![view(1, PA, 3000.0, 0.0), view(2, PB, 3100.0, 0.0), view(3, PC, 3000.0, 100.0)];
    for k in 0..40 {
        let x = 3000.0 + k as f32 * 40.0;
        let ps2 = vec![view(1, PA, x, 0.0), view(2, PB, x + 100.0, 0.0), view(3, PC, x, 100.0)];
        assert!(hunt_msg(&g.tick(363.0 + k as f64, &ctx(&ps2, 2050, &AMB))).is_none());
    }
    let _ = ps;
}

#[test]
fn at_most_one_hunt_per_two_game_days_and_per_real_hour() {
    let mut g = with_survivor(true, "");
    g.on_event(1, PA, "tac", "day 11.0", 200.0, &ctx(&[], 0, &AMB));
    walk(&mut g, 300.0, 2000, &AMB);
    let c = ctx(&[], 2000, &AMB);
    g.on_event(1, PA, "hunt_placed", "1 FF000001:00039D01", 362.0, &c);
    g.on_killed(0xFF000001);
    assert_eq!(g.active_hunt(), None);
    // another survivor to come back
    fight(&mut g, 400.0, 'm', 0, 5, 0x000A5555);
    report(&mut g, 440.0, 2100, 0x000A5555, BANDIT, 1 | 4, 0);
    // 1.9 game days and 3500 real seconds later: neither cap is up
    g.on_event(1, PA, "tac", "day 12.9", 500.0, &ctx(&[], 0, &AMB));
    assert!(hunt_msg(&walk(&mut g, 600.0, 2000 + 3500, &AMB)).is_none(), "both caps");
    // game days up (2.0 since day 11.0 = 13.0), real hour not
    g.on_event(1, PA, "tac", "day 13.0", 700.0, &ctx(&[], 0, &AMB));
    assert!(hunt_msg(&walk(&mut g, 800.0, 2000 + 3599, &AMB)).is_none(), "the real-hour cap");
    // real hour up (3600 since 2000), game days not: day 12.9 -> would be only 1.9; set back is impossible, so check with a fresh pair
    let mut h = with_survivor(true, "");
    h.on_event(1, PA, "tac", "day 11.0", 200.0, &ctx(&[], 0, &AMB));
    walk(&mut h, 300.0, 2000, &AMB);
    h.on_event(1, PA, "hunt_placed", "1 FF000001:00039D01", 362.0, &ctx(&[], 2000, &AMB));
    h.on_killed(0xFF000001);
    fight(&mut h, 400.0, 'm', 0, 5, 0x000A5555);
    report(&mut h, 440.0, 2100, 0x000A5555, BANDIT, 1 | 4, 0);
    h.on_event(1, PA, "tac", "day 12.5", 500.0, &ctx(&[], 0, &AMB));
    assert!(hunt_msg(&walk(&mut h, 600.0, 2000 + 4000, &AMB)).is_none(), "the game-day cap (1.5 days)");
    // both up: it hunts
    h.on_event(1, PA, "tac", "day 13.0", 700.0, &ctx(&[], 0, &AMB));
    let o = walk(&mut h, 800.0, 2000 + 3600, &AMB);
    assert!(hunt_msg(&o).is_some(), "both caps up");
}

#[test]
fn the_caps_survive_a_server_restart() {
    let dir = std::env::temp_dir().join(format!("sk-grudges-c-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let path = dir.join("grudges.txt");
    let _ = std::fs::remove_file(&path);
    {
        let mut g = Grudges::new(true, true, Some(path.clone()));
        let c = ctx(&[], 0, &AMB);
        for (id, pid, lvl) in [(1u16, PA, 12), (2, PB, 10), (3, PC, 8)] {
            g.on_event(id, pid, "tac", &format!("level {lvl}"), 0.0, &c);
            g.on_event(id, pid, "tac", "area wild", 0.0, &c);
        }
        g.on_event(1, PA, "tac", "day 10.0", 0.0, &c);
        fight(&mut g, 1.0, 'm', 0, 10, SURV_ID);
        report(&mut g, 40.0, 1000, SURV_ID, BANDIT, 1 | 4, 0);
        g.on_event(1, PA, "tac", "day 11.0", 200.0, &c);
        assert!(hunt_msg(&walk(&mut g, 300.0, 2000, &AMB)).is_some());
        g.on_event(1, PA, "hunt_placed", "1 FF000001:00039D01", 362.0, &ctx(&[], 2000, &AMB));
    }
    let mut g = Grudges::new(true, true, Some(path.clone()));
    let c = ctx(&[], 0, &AMB);
    for (id, pid) in [(1u16, PA), (2, PB), (3, PC)] {
        g.on_event(id, pid, "tac", "area wild", 0.0, &c);
    }
    g.on_event(1, PA, "tac", "day 11.5", 0.0, &c);
    assert!(hunt_msg(&walk(&mut g, 300.0, 2000 + 600, &AMB)).is_none(), "the restart did not reset the caps");
    assert_eq!(g.survivors().len(), 1);
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn the_squad_answers_the_parties_tactics_and_the_survivor_its_own_fight() {
    // an all-melee party (the gym's seed): archers come, at most half the squad, the rest ordinary
    let mut g = with_survivor(true, "");
    let c = ctx(&[], 0, &AMB);
    // the three players' profiles: all melee
    for (id, pid) in [(1u16, PA), (2, PB), (3, PC)] {
        for _ in 0..20 {
            g.on_hit(id, pid, &hit('m', 0, 0xB0B0), 0.1, None);
        }
        let _ = &c;
    }
    g.on_event(1, PA, "tac", "day 11.0", 200.0, &ctx(&[], 0, &AMB));
    let o = walk(&mut g, 300.0, 2000, &AMB);
    let m = hunt_msg(&o).expect("hunt");
    let ms: Vec<&str> = m.payload.split_whitespace().skip_while(|x| *x != "M").skip(1).collect();
    assert_eq!(ms.len(), 2);
    let counters: Vec<&&str> = ms.iter().filter(|x| x.contains(":c:")).collect();
    assert_eq!(counters.len(), 1, "one tactic (melee), one counter: {ms:?}");
    assert!(counters[0].ends_with(":archer"), "{ms:?}");
    // squads off (--grudges only): the survivor returns alone, with its own counters and no squad
    let mut g = with_survivor(false, "");
    g.on_event(1, PA, "tac", "day 11.0", 200.0, &ctx(&[], 0, &AMB));
    let o = walk(&mut g, 300.0, 2000, &AMB);
    let m = hunt_msg(&o).expect("hunt");
    assert!(m.payload.ends_with("M -"), "{}", m.payload);
    assert_eq!(g.stats.squad_members, 0);
}

#[test]
fn a_survivors_counters_ride_on_its_own_return() {
    let mut g = ready(true);
    // the fight: spells and fire, then sneak attacks
    for _ in 0..6 {
        g.on_event(1, PA, "tac", "school fire", 0.5, &ctx(&[], 0, &AMB));
    }
    fight(&mut g, 1.0, 's', 0, 8, SURV_ID);
    fight(&mut g, 2.0, 'm', 2, 2, SURV_ID);
    report(&mut g, 40.0, 1000, SURV_ID, BANDIT, 1 | 4, 0);
    g.on_event(1, PA, "tac", "day 11.0", 200.0, &ctx(&[], 0, &AMB));
    let o = walk(&mut g, 300.0, 2000, &AMB);
    let m = hunt_msg(&o).expect("hunt");
    let cs = m.payload.split_whitespace().skip_while(|x| *x != "C").nth(1).unwrap();
    assert!(cs.contains("res:fire:"), "{cs}");
    assert!(cs.contains("ward:"), "{cs}");
    assert!(cs.contains("detect:") || cs.matches(',').count() == 1, "{cs}");
    // no ranks, no rank card: the payload has no field for either
    assert!(!m.payload.to_lowercase().contains("rank"));
}

#[test]
fn a_spawn_is_remembered_by_its_levelled_base() {
    let mut g = ready(true);
    fight(&mut g, 1.0, 'm', 0, 5, 0xFF000009);
    report(&mut g, 40.0, 1000, 0xFF000009, BANDIT, 2 | 4, 0);
    let s = &g.survivors()[0];
    assert_eq!((s.key.as_str(), s.placed, s.base), ("b00039D01", false, BANDIT));
    g.on_event(1, PA, "tac", "day 11.0", 200.0, &ctx(&[], 0, &AMB));
    let o = walk(&mut g, 300.0, 2000, &AMB);
    let m = hunt_msg(&o).expect("hunt");
    assert!(m.payload.contains(" S 00039D01 00000000 "), "no ref to find: it comes back as a fresh actor of its base: {}", m.payload);
}

#[test]
fn golden_squads_for_the_python_port() {
    // tools/train/grudge_squad.py ports pick_squad for the arena sim (tools/train/coop_balance.py); tools/train/test_grudge_squad.py holds the same cases and answers.
    let cat = Catalog::vanilla();
    let w = |v: &[(Weakness, f64)]| v.to_vec();
    #[allow(clippy::type_complexity)]
    let cases: Vec<(&str, u32, usize, Vec<(Weakness, f64)>, u32, u64, &str)> = vec![
        ("bandit", 11, 2, w(&[(Weakness::MeleeHeavy, 0.9)]), 6, 1, "00037C33:c:3 0003DE77:o:2 (cost 5)"),
        ("bandit", 11, 3, w(&[(Weakness::Mage, 0.8), (Weakness::Sneak, 0.5)]), 8, 2, "00039D48:c:3 0003DE74:o:2 00037C31:o:2 (cost 7)"),
        ("bandit", 20, 5, w(&[(Weakness::MeleeHeavy, 0.9), (Weakness::Healer, 0.7), (Weakness::Shouter, 0.5)]), 12, 3, "00037C3E:c:3 0003DE7D:c:3 0003DEA9:o:2 00039D6E:o:2 0003DE81:o:2 (cost 12)"),
        ("forsworn", 8, 4, w(&[(Weakness::Mage, 0.9), (Weakness::HeavyArmour, 0.6)]), 10, 4, "00043BF1:c:3 000F9617:c:3 000AD7B6:o:2 000AD7B7:o:2 (cost 10)"),
        ("warlock", 30, 3, w(&[(Weakness::MeleeHeavy, 0.9)]), 8, 5, "00045CC6:o:2 000551D0:o:2 00045CE2:o:2 (cost 6)"),
        ("bandit", 1, 2, vec![], 6, 6, "000C3CA0:o:2 00037C00:o:2 (cost 4)"),
    ];
    for (fam, band, size, weak, budget, seed, want) in cases {
        let sq = pick_squad(&cat, fam, band, size, &weak, budget, seed);
        let line: Vec<String> = sq.members.iter().map(|m| format!("{:08X}:{}:{}", m.base, if m.counter.is_some() { "c" } else { "o" }, m.cost)).collect();
        assert_eq!(format!("{} (cost {})", line.join(" "), sq.cost), want, "{fam} {band} {size} {budget} {seed}");
    }
}

#[test]
fn an_operators_seed_survivor_is_seen_half_a_day_before_the_first_day_a_game_reports() {
    let dir = std::env::temp_dir().join(format!("sk-grudges-seed-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let path = dir.join("grudges.txt");
    std::fs::write(&path, format!("tac * * melee=60 power=10\nsurv b{BANDIT:08X} 00000000 {BANDIT:08X} 8 bandit 0 0 0 -0.500 1 0 0 0 0000003C melee=4\n")).unwrap();
    let mut g = Grudges::new(true, true, Some(path));
    assert_eq!(g.survivors().len(), 1);
    g.on_event(1, PA, "tac", "day 77.25", 0.0, &ctx(&[], 0, &AMB));
    assert!((g.survivors()[0].seen_day - 76.75).abs() < 1e-9, "{}", g.survivors()[0].seen_day);
    // a later day report does not move it again
    g.on_event(1, PA, "tac", "day 78.0", 1.0, &ctx(&[], 0, &AMB));
    assert!((g.survivors()[0].seen_day - 76.75).abs() < 1e-9);
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn only_the_world_host_moves_the_day_and_only_the_host_can_refuse_a_hunt() {
    let mut g = with_survivor(true, "");
    g.on_event(1, PA, "tac", "day 11.0", 200.0, &ctx(&[], 0, &AMB));
    // another game's day report moves nothing (the caps and the fading follow the host's clock)
    g.on_event(2, PB, "tac", "day 500.0", 201.0, &ctx(&[], 0, &AMB));
    assert_eq!(g.day(), 11.0);
    let o = walk(&mut g, 300.0, 2000, &AMB);
    assert!(hunt_msg(&o).is_some());
    // a refusal from a player who is not the host does not cancel it
    g.on_event(2, PB, "hunt_denied", "1 town", 400.0, &ctx(&[], 2000, &AMB));
    assert_eq!(g.active_hunt(), Some(1));
    g.on_event(1, PA, "hunt_denied", "1 town", 401.0, &ctx(&[], 2000, &AMB));
    assert_eq!(g.active_hunt(), None);
}

#[test]
fn the_squad_is_about_six_tenths_of_the_party_and_a_tunable() {
    let g = Grudges::new(true, true, None);
    let sizes: Vec<usize> = (1..=6).map(|n| g.squad_size(n)).collect();
    assert_eq!(sizes, vec![1, 1, 2, 2, 3, 4], "round(0.6 n), at least 1");
    let g = Grudges::new(true, true, None).with_squad_scale(1.0);
    assert_eq!((g.squad_size(3), g.squad_size(9)), (3, 5));
    let g = Grudges::new(true, true, None).with_squad_scale(f64::NAN);
    assert_eq!(g.squad_scale, SQUAD_SCALE, "a silly value changes nothing");
}

/// A setpos / load door / fast travel is no route: the party standing, moved 16 800 at once, and standing again has not walked
/// (grudge-ambush, batch-1117-2144: the scene's setpos read as walking and the hunt was asked before the walk began).
#[test]
fn a_jump_is_no_route() {
    let mut g = with_survivor(true, "");
    g.on_event(1, PA, "tac", "day 11.0", 200.0, &ctx(&[], 0, &AMB));
    let at = |x: f32| vec![view(1, PA, x, 0.0), view(2, PB, x + 100.0, 0.0), view(3, PC, x, 100.0)];
    let mut out = Vec::new();
    for k in 0..25 {
        let ps = at(if k < 5 { 0.0 } else { -16800.0 });
        for (id, pid) in [(1u16, PA), (2, PB), (3, PC)] {
            g.on_event(id, pid, "tac", "area wild", 300.0 + k as f64, &ctx(&[], 0, &AMB));
        }
        out.extend(g.tick(300.0 + k as f64, &ctx(&ps, 2000, &AMB)));
    }
    assert!(hunt_msg(&out).is_none(), "no hunt from a jump");
    let ps = at(-16800.0);
    let why = g.why_idle(324.5, &ctx(&ps, 2000, &AMB));
    assert!(why.contains("route is not clear"), "{why}");
    // and walking on from there is a route again
    let mut g2 = with_survivor(true, "");
    g2.on_event(1, PA, "tac", "day 11.0", 200.0, &ctx(&[], 0, &AMB));
    let out = walk(&mut g2, 400.0, 2000, &AMB);
    assert!(hunt_msg(&out).is_some(), "a walk still starts a hunt");
}
