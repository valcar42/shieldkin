//! (r609) A hostile NPC the server runs starts its own fight on the server's detection of a player.
//!
//! Before r609 the server started a fight for an NPC it ran (an interior region's actor, interiors.rs; a story puppet,
//! storyactors.rs) only when a player struck it, a script called StartCombat, the story turned it on the players (fights.rs
//! `story_turned`, which skips a foe by its own record and locates actors by a game's report only) or a game reported combat (refused
//! for a server-run actor). A foe by its own record therefore sat still until struck: Helgen Keep's storeroom Stormcloaks (0005CEED,
//! 0005CEEF) at MQ101 320 (out/reports/r607), and the same in every dungeon of the main quest. In the engine such an NPC attacks as
//! soon as it detects the player (`Character::sub_1405E7610`'s on-sight rule on a detected target, docs/re/AI.md 19).
//!
//! **The rule** (one for every space, the same as the created foes' rule, createdfoes.rs `seen`): an NPC the server runs now (an
//! interior region drives it, or it is the story's puppet), not in a server fight yet, enabled and alive as the story has it, that
//! attacks the players on sight by the engine's rule (fights.rs `Data::attacks_on_sight_known`: its relationship and faction
//! reactions toward the player with the ALFC alias factions, script factions, Aggression and reactions the story has; its AI data
//! known, else no start) starts the server's fight (`Fights::start`) on the nearest player it detects: a player in its space within
//! detection's reach (the engine's `max_distance`: fSneakMaxDistance 2500, x fSneakExteriorDistanceMult 2.1 outdoors; AI.md 11.1) and
//! in its line of sight (the engine's `RequestLOS`: pick rays from its eye to the player's torso, head and feet through the cell
//! bank's collision with the story's open doors and gates and disabled references taken out: createdfoes.rs `Sight::sees`).
//! Every game is told the same fight (the fight's puppets and batches); its scripts hear OnCombatStateChanged from the fight's start
//! (fights.rs `Out::Combat`) and OnDeath from its kill.
//!
//! **What is not ported** (named, not guessed): the detection score itself (AI.md 11.2: light, the player's sneak state, skill and
//! armour weight, the detector's heading for the view cone, sound). The data for it exists for 729 cells (detection.txt CX lines)
//! but only the inn's region computes it (simhost.rs `detect`); the fights and the leg replay do not hold the players' sneak reports.
//! So "in reach and in line of sight" is detected, as for the created foes: a sneaking player in shadow is detected here where the
//! engine might not. **A cell without collision in the bank:** the sight world is the Open world and everything in reach is seen
//! (logged once per space by `Sight`).
//!
//! `SK_SERVER_FOE_DETECT=0` (or `--no-server-foe-detect`) turns it off; **default on** since r613: mq_legs_0_13 (the four known reds at
//! their counts: leg04 41>39, leg06 11>8, leg07 18>17, leg13 11>10), mq_legs_14_16 and stall_talk measured with it on, no pin rose.
//! Off: the r607 gap (such a foe waits for a blow). **Leveled actors:** a placed actor whose base is a leveled list (most dungeon draugr: Bleak Falls
//! Sanctum's 5 placed actors) has no AI data under its base in the catalogue, so `attacks_on_sight_known` is false and the rule
//! starts nothing for it (no guess). (r613) The rule reads the PICKED NPC_ (fights.rs `attacks_on_sight_known_of`: the server's roll,
//! the same one every game shows, leveledpick.rs): its AI data (Aggression) and factions where the record takes them from its
//! leveled template (`Catalog::ai_data_with_pick`, `factions_with_pick`). A placed actor whose record keeps its own AI data
//! (no "use AI data" template flag) is judged by that: Bleak Falls Sanctum's sleepers in their sarcophagi (0009BCD6, 0009BCB9: bases
//! 000B7989, 000567CB, Aggression 0, ambushSleepPackage) attack nobody on sight, as their record says; an ambush wakes them by a script
//! (not this rule). A disabled one is never started (`is_enabled`). Determinism: candidates in ascending
//! reference order, players in ascending id (createdfoes.rs `seen`); no hash map decides an order.

use crate::createdfoes::{Seen, Standing};
use sk_sim::ai::assault::{aggro_step, AggroAct, AggroWatch, AiData};
use std::collections::BTreeMap;

/// (r1004, 12-24) The aggro radii (docs/re/AI.md 19.11), default on. `0`: as before, an actor whose record has them (a wolf, a bear, a
/// giant, a troll) started no fight on sight unless its factions are the player's enemies.
pub fn aggro_radius_on() -> bool {
    std::env::var("SK_AGGRO_RADIUS").map_or(true, |v| v != "0")
}

/// (r1004, 12-24) An actor warned a player out of its warn radii long enough attacks (3 warnings, 5 s apart, then 5 s), default OFF: no
/// game shows the warning yet, and the engine's timer stops while the actor speaks its line, whose length is not in the server's data. Off:
/// the warnings are counted and logged, and only the attack radius starts a fight. `1`: on.
pub fn aggro_warn_out_on() -> bool {
    std::env::var("SK_AGGRO_WARN_OUT").is_ok_and(|v| v == "1")
}

/// The package bit an aggro radius needs (PKDT interrupt flags, TESPackage +0x28 bit 6: "aggro radius behavior").
const AGGRO_RADIUS_BEHAVIOR: u16 = 1 << 6;

/// (r1004) What each NPC with aggro radii is doing about the player it watches (the engine's guard package, pushed on the actor when it
/// detects one inside its largest radius). One watch an actor, whatever the number of players: the engine keeps one count and one timer.
#[derive(Default)]
pub struct Radii {
    watch: BTreeMap<u32, (AggroWatch, u16, f64)>,
    /// said once each: the actors in a player's radii whose package the server does not know
    unjudged: std::collections::BTreeSet<u32>,
}

impl Radii {
    /// One pass over the NPCs with radii (`cands`, ascending reference order): the fights that start now. `sees`: createdfoes.rs `Sight`;
    /// `package`: the interrupt flags of the package the server runs for the actor (None: not known; it is then not judged, never
    /// guessed); `interval`: fWarningTimer; `warn_out`: `aggro_warn_out_on`. The nearest player it sees is watched; one it has watched
    /// already stays watched out of its sight until it has left every radius.
    #[allow(clippy::too_many_arguments)]
    pub fn step(
        &mut self,
        cands: &[(Standing, AiData)],
        players: &[(u16, u32, [f32; 3])],
        now: f64,
        interval: f32,
        warn_out: bool,
        package: impl Fn(u32) -> Option<u16>,
        mut sees: impl FnMut(&Standing, [f32; 3]) -> bool,
    ) -> Vec<Seen> {
        let mut out = Vec::new();
        let mut kept = BTreeMap::new();
        for (s, ai) in cands {
            let d2 = |p: [f32; 3]| (0..3).map(|i| (p[i] - s.pos[i]).powi(2)).sum::<f32>();
            let max = (ai.warn.max(ai.warn_attack).max(ai.attack) as f32).min(crate::createdfoes::reach(s.exterior));
            let mut near: Vec<(f32, u16, [f32; 3])> = players.iter().filter(|p| p.1 == s.space).map(|p| (d2(p.2), p.0, p.2)).filter(|x| x.0 < max * max).collect();
            if near.is_empty() {
                continue;
            }
            match package(s.r) {
                Some(f) if f & AGGRO_RADIUS_BEHAVIOR == 0 => continue,
                Some(_) => {}
                None => {
                    if self.unjudged.insert(s.r) {
                        println!("aggro: {:08X} (base {:08X}) has aggro radii and a player is inside them: not judged until the server knows the package it runs", s.r, s.base);
                    }
                    continue;
                }
            }
            near.sort_by(|a, b| a.0.total_cmp(&b.0).then(a.1.cmp(&b.1)));
            let old = self.watch.get(&s.r).copied();
            let seen = near.iter().find(|x| sees(s, x.2)).copied();
            let Some((d2, player, _)) = seen.or_else(|| near.iter().find(|x| old.is_some_and(|o| o.1 == x.1)).copied()) else { continue };
            let (mut w, _, since) = old.unwrap_or((AggroWatch::default(), player, now));
            let act = aggro_step(&mut w, ai, d2, (now - since).max(0.0) as f32, interval, seen.is_some());
            let radii = || format!("warn {}, warn and attack {}, attack {}", ai.warn, ai.warn_attack, ai.attack);
            if old.is_none() && act != AggroAct::Left {
                println!("aggro: {:08X} (base {:08X}) watches #{player} {:.0} away in {:08X} ({})", s.r, s.base, d2.sqrt(), s.space, radii());
            }
            match act {
                AggroAct::Warn => println!("aggro: {:08X} warns #{player} {:.0} away (counted {})", s.r, d2.sqrt(), w.warnings),
                AggroAct::Attack { warned_out } if !warned_out || warn_out => {
                    println!("aggro: {:08X} attacks #{player} {:.0} away: {} ({})", s.r, d2.sqrt(), if warned_out { "its warnings ran out" } else { "inside its attack radius" }, radii());
                    out.push(Seen { foe: s.clone(), player, dist: d2.sqrt() });
                    continue; // the fight has it
                }
                AggroAct::Left => continue,
                _ => {}
            }
            kept.insert(s.r, (w, player, now));
        }
        self.watch = kept;
        out
    }
}

/// The flag (env): default on (r613: measured over mq_legs_0_13, mq_legs_14_16 and stall_talk, every pin held); "0" off.
pub const FLAG: &str = "SK_SERVER_FOE_DETECT";

pub fn on() -> bool {
    std::env::var(FLAG).map_or(true, |v| v != "0")
}

/// The candidates: `actors` (reference, space, position) the server runs now, as the story has them (enabled, alive, a base known),
/// each with what the on-sight rule reads (`Story::live_of_ref`). Ascending reference order, once each. `skip`: already the fight's.
pub fn standing(st: &crate::story::Story, actors: &[(u32, u32, [f32; 3])], skip: &dyn Fn(u32) -> bool) -> Vec<Standing> {
    // (12-14, Codex) SK_FIGHT_OWNS_STORY_REF also applies before either driver starts.
    // A quest-created actor can already have a walking body. Its one fight is made by
    // story_foe under a net id, not a second time as a placed NPC under its story id.
    // Checking fights.drives alone misses both orders of arrival (and the same tick).
    let one_owner = std::env::var("SK_FIGHT_OWNS_STORY_REF").map_or(true, |v| v != "0");
    let mut v: Vec<(u32, u32, [f32; 3])> = actors.iter().copied().filter(|a| a.1 != 0 && !skip(a.0)).collect();
    v.sort_by_key(|a| a.0);
    v.dedup_by_key(|a| a.0);
    let mut out = Vec::new();
    let by_ref = st.model().alias_factions_by_ref();   // (r711: one walk of the alias factions for every actor of the pass)
    for (r, space, pos) in v {
        if one_owner && st.model().created_actor(r).is_some() {
            continue;
        }
        if !st.is_enabled(r) || st.is_dead(r) {
            continue;
        }
        let base = st.base_of(r);
        if base == 0 {
            continue;
        }
        let live = st.live_of_ref_in(r, by_ref.get(&r).map_or(&[][..], Vec::as_slice));
        out.push(Standing { r, quest: 0, alias: -1, base, space, pos, exterior: st.space_is_exterior(space), live });
    }
    out
}

/// (r613) The placed NPCs of the party's interior cells (interiors.rs `residents`: world.txt's) that no region drives: an NPC the
/// region refuses (an ambush sleeper, a package the server cannot run) is a game's to show idle, but its fight is the server's all
/// the same (the owner's decision: every fight server-run). (reference, cell, where the story has it, else where it is placed);
/// one that the story has moved to another space is left out.
pub fn residents_of(st: &crate::story::Story, ints: &crate::interiors::Interiors, cells: &[u32]) -> Vec<(u32, u32, [f32; 3])> {
    let mut out = Vec::new();
    let mut seen = std::collections::BTreeSet::new();
    for &cell in cells {
        if !seen.insert(cell) {
            continue;
        }
        for &(r, _, p, _) in ints.residents(cell) {
            match st.ref_place(r) {
                Some((sp, pos)) if sp == cell => out.push((r, cell, pos)),
                Some(_) => {}
                None => out.push((r, cell, p)),
            }
        }
    }
    out
}

/// The log line of a start (main.rs and the leg replay print the same words).
pub fn line(s: &crate::createdfoes::Seen, driver: &str) -> String {
    format!(
        "fights: {:08X} (base {:08X}, {driver}) attacks on sight: the server's detection of #{} {:.0} away in {:08X} (reach {:.0}, in its line of sight)",
        s.foe.r,
        s.foe.base,
        s.player,
        s.dist,
        s.foe.space,
        crate::createdfoes::reach(s.foe.exterior)
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::fights::Live;

    // PC 01e6d426 and 8237514f started fights for aliases 68, 69 and 96 under both ids,
    // in opposite orders. Include the earlier stage's created prisoners and a placed control.
    #[test]
    fn quest_alias_has_one_foe_owner() {
        let Some(dir) = std::env::var("SK_CATALOG").ok().or_else(|| std::env::var("SK_GAMEDATA_CACHE").ok()) else { return };
        let Ok(mut story) = crate::story::Story::load(std::path::Path::new(&dir)) else { return };
        let q = 0x3372B;
        let stages = [10, 210, 250, 252, 255, 256, 258, 260, 265, 267, 268, 270, 280, 292, 300, 305, 310, 315, 320, 340, 350, 360, 365];
        for (i, stage) in stages.into_iter().enumerate() {
            story.set_stage(q, stage, i as f64 + 1.0);
            let aliases: &[i32] = match stage {
                270 => &[152, 170],
                365 => &[69, 96], // (r1025: not 68, Initially Disabled and enabled by no fragment)
                _ => continue,
            };
            let created = story.created_standing();
            let mut bodies = Vec::new();
            for alias in aliases {
                let actor = created.iter().find(|s| s.quest == q && s.alias == *alias).expect("missing quest actor");
                bodies.push((actor.r, actor.space, actor.pos));
            }
            let hadvar = 0xD1D3D;
            bodies.push((hadvar, bodies[0].1, bodies[0].2));
            let placed = standing(&story, &bodies, &|_| false);
            let ids: Vec<_> = placed.iter().map(|s| s.r).collect();
            println!("MQ101 {stage}: placed candidates {ids:08X?}, created aliases {aliases:?}");
            assert_eq!(ids, vec![hadvar], "only the placed actor should be a candidate");
        }
    }

    fn st(r: u32, pos: [f32; 3]) -> Standing {
        Standing { r, quest: 0, alias: -1, base: r, space: 7, pos, exterior: false, live: Live::default() }
    }

    /// The rule is createdfoes.rs `seen`: a hostile one in reach and in sight starts on the nearest player it sees; a friendly one
    /// never; one behind a wall (not seen) never.
    #[test]
    fn hostile_in_reach_and_sight_starts_friendly_and_hidden_do_not() {
        let cands = vec![st(1, [0.0; 3]), st(2, [0.0; 3]), st(3, [5000.0, 0.0, 0.0])];
        let players = vec![(1u16, 7u32, [300.0, 0.0, 0.0]), (2, 7, [200.0, 0.0, 0.0])];
        let hostile = |b: u32, _: &Live| b != 2;
        let seen = crate::createdfoes::seen(&cands, &players, hostile, |_, p| p[0] > 250.0);
        assert_eq!(seen.len(), 1, "{seen:?}");
        assert_eq!((seen[0].foe.r, seen[0].player), (1, 1), "the nearest player it SEES (#2 is nearer but hidden)");
        let none = crate::createdfoes::seen(&cands, &players, hostile, |_, _| false);
        assert!(none.is_empty(), "out of sight: nothing starts");
    }

    // ---- (r1004) the aggro radii, on the real records ----

    /// This machine's data and the placed actors (world.txt), each with its base; None: not checked here.
    fn real() -> Option<(crate::fights::Data, BTreeMap<u32, String>)> {
        let world = crate::simhost::find_catalog("world.txt").filter(|_| crate::simhost::find_catalog("assault.txt").is_some());
        let world = crate::proofinputs::or_not_checked(world, "no catalogue (world.txt, assault.txt)")?;
        let world = std::fs::read_to_string(world).ok()?;
        let d = crate::fights::Data::installed(Some(&world));
        let names = d.races.npcs.iter().filter_map(|(&n, r)| Some((n, d.races.races.get(r)?.edid.clone()))).collect(); // the race's name
        Some((d, names))
    }

    /// One actor of `base` at the origin (outdoors), one player `dist` away for `secs`, the pass every 0.1 s as the server's: when its
    /// fight starts. `flags`: its package's interrupt flags.
    fn starts_at(d: &crate::fights::Data, base: u32, dist: f32, secs: f32, warn_out: bool, flags: Option<u16>) -> Option<f32> {
        let mut s = st(1, [0.0; 3]);
        (s.base, s.exterior) = (base, true);
        let players = [(1u16, 7u32, [dist, 0.0, 0.0])];
        if d.starts_on_sight(base, None, &s.live) {
            return (!crate::createdfoes::seen(&[s], &players, |_, _| true, |_, _| true).is_empty()).then_some(0.0);
        }
        let ai = d.aggro_radii(base, None, &s.live)?;
        let mut r = Radii::default();
        (0..=(secs * 10.0) as u32).map(|i| i as f64 / 10.0).find(|&t| !r.step(&[(s.clone(), ai)], &players, t, 5.0, warn_out, |_| flags, |_, _| true).is_empty()).map(|t| t as f32)
    }

    const SANDBOX: Option<u16> = Some(0xFEFD); // DefaultSandboxEditorLocation1024NoConv 0010F587, what the wolf 0009B0DD runs

    /// The proof: wolf 0009B0DD's record, the bears, a sabre cat, a mammoth's herder, inside and outside each radius.
    #[test]
    fn an_animal_attacks_a_player_inside_its_attack_radius() {
        let Some((d, _)) = real() else { return };
        let wolf = d.refs.get(&0x0009_B0DD).expect("the wolf of probe-r973-fight-is-the-servers").0;
        assert_eq!(wolf, 0x0002_3ABE);
        // (record, attack, warn and attack, warn)
        for (base, attack, warn_attack, warn) in [(wolf, 1500.0, 2000.0, 0.0), (0x0002_3A8A, 1500.0, 2000.0, 2500.0), (0x000B_70F7, 400.0, 750.0, 1300.0), (0x0002_3AB5, 1500.0, 2000.0, 0.0), (0x0002_3AAE, 375.0, 750.0, 1024.0)] {
            assert!(!d.attacks_on_sight_known(base, &Live::default()), "{base:08X}: the off case (SK_AGGRO_RADIUS=0) starts nothing, however near");
            assert!(!d.starts_on_sight(base, None, &Live::default()), "{base:08X}: not on sight alone");
            let at = |dist: f32, warn_out: bool| starts_at(&d, base, dist, 60.0, warn_out, SANDBOX);
            assert_eq!(at(attack * 0.5, false), Some(0.0), "{base:08X}: at once inside the attack radius");
            assert_eq!(at(attack - 1.0, false), Some(0.0), "{base:08X}");
            assert_eq!(at(attack, false), None, "{base:08X}: the engine compares with <");
            assert_eq!(at(warn_attack - 1.0, false), None, "{base:08X}: warned only (SK_AGGRO_WARN_OUT off)");
            let t = at(warn_attack - 1.0, true).expect("its warnings run out");
            assert!((19.9..20.6).contains(&t), "{base:08X}: warnings at 5, 10 and 15 s, the attack at 20 (got {t})");
            if warn > 0.0 {
                assert_eq!(at(warn - 1.0, true), None, "{base:08X}: the outer radius warns for ever");
            }
            assert_eq!(at(warn.max(warn_attack) + 1.0, true), None, "{base:08X}: outside");
            assert_eq!(starts_at(&d, base, 100.0, 60.0, true, Some(0xFFFF & !AGGRO_RADIUS_BEHAVIOR)), None, "{base:08X}: its package forbids it");
            assert_eq!(starts_at(&d, base, 100.0, 60.0, true, None), None, "{base:08X}: an unknown package is not guessed");
        }
    }

    /// Whom the change touches among the placed actors of the game: every one that starts now and did not is a record with aggro radii;
    /// nobody else's answer moves; the animals and people that must stay peaceful do.
    #[test]
    fn only_records_with_aggro_radii_change() {
        let Some((d, names)) = real() else { return };
        let live = Live::default();
        let cat = d.assault.clone().expect("assault.txt");
        let bases: std::collections::BTreeSet<u32> = d.refs.values().map(|r| r.0).filter(|&b| cat.ai_data(b).is_some()).collect();
        let name = |b: u32| names.get(&b).map_or("?", |n| n.as_str());
        let mut n = BTreeMap::<&str, Vec<u32>>::new();
        for &b in &bases {
            let (was, now, radii) = (d.attacks_on_sight_known(b, &live), d.starts_on_sight(b, None, &live), d.aggro_radii(b, None, &live));
            let has = cat.ai_data_resolved(b).is_some_and(|a| a.aggro_radius);
            assert!(has || (was == now && radii.is_none()), "{b:08X} {}: no radii, its answer must not move", name(b));
            let kind = match (was, now, radii) {
                (true, true, _) => "on sight, as before",
                (true, false, Some(a)) if a.attack > 0 => "on sight before, by its attack radius now",
                (true, false, _) => "LOST",
                (false, true, _) => "on sight now",
                (false, false, Some(a)) if a.aggression == 0 && a.confidence == 0 => "flees, never fights",
                (false, false, Some(a)) if a.attack > 0 => "by its attack radius now",
                (false, false, Some(_)) => "only warns",
                (false, false, None) => "never",
            };
            n.entry(kind).or_default().push(b);
        }
        for (k, v) in &n {
            println!("{k}: {} bases", v.len());
            if !matches!(*k, "never" | "on sight, as before") {
                v.iter().for_each(|&b| println!("  {b:08X} {} {:?}", name(b), cat.ai_data_resolved(b).map(|a| (a.aggression, a.confidence, a.warn, a.warn_attack, a.attack))));
            }
        }
        assert!(!n.contains_key("LOST"), "what attacked before still does");
        // the neighbours: the farm animals, the horses and the people a hold's law protects (Riverwood's, Helgen's, the guards)
        let starts = |b: u32| d.starts_on_sight(b, None, &live) || d.aggro_radii(b, None, &live).is_some_and(|a| a.attack > 0);
        for race in ["ChickenRace", "CowRace", "HorseRace"] {
            let of: Vec<u32> = bases.iter().copied().filter(|&b| name(b) == race).collect();
            assert!(!of.is_empty(), "no placed {race}: the check would prove nothing");
            println!("{race}: {} bases", of.len());
            of.iter().for_each(|&b| assert!(!starts(b), "{b:08X} {race} must stay peaceful"));
        }
        let lawful: Vec<u32> = bases.iter().copied().filter(|b| d.crime.get(b).is_some_and(|&c| c != 0)).collect();
        let moved: Vec<u32> = lawful.iter().copied().filter(|&b| starts(b) != d.attacks_on_sight_known(b, &live)).collect();
        println!("{} bases with a crime faction; moved: {moved:08X?}", lawful.len());
        assert!(lawful.len() > 300 && moved == [0x0003_B0E5], "a townsperson or guard whose answer moved: {moved:08X?}"); // Yag gra-Gortwog of Alftand (dunAlftandYagGraGortwog), aggro radii of her own
        assert!(!starts(0x0001_3479) && !starts(0x0001_3478), "Orgnar and Delphine of Riverwood");
    }

    /// One watch an animal, whatever the party's size: the nearest player it sees, the warnings shared; out of its sight inside the radii
    /// it still watches; outside every radius the count is gone; another space is nobody.
    #[test]
    fn a_party_shares_one_watch() {
        let ai = AiData { confidence: 4, aggro_radius: true, warn: 0, warn_attack: 2000, attack: 1500, ..Default::default() };
        let cands = [(st(9, [0.0; 3]), ai)];
        let at = |x: f32| (1u16, 7u32, [x, 0.0, 0.0]);
        let mut r = Radii::default();
        let mut go = |t: f64, players: &[(u16, u32, [f32; 3])], sees: bool| r.step(&cands, players, t, 5.0, true, |_| SANDBOX, |_, _| sees).first().map(|s| s.player);
        assert_eq!(go(0.0, &[at(100.0)], false), None, "never seen: it knows nobody, however near");
        assert_eq!(go(0.1, &[(2, 8, [0.0; 3])], true), None, "in another space");
        for t in 1..=16 {
            assert_eq!(go(t as f64, &[at(1900.0), (2, 7, [1800.0, 0.0, 0.0])], true), None, "warned at 6, 11 and 16 s");
        }
        assert_eq!(go(17.0, &[at(2100.0)], true), None, "they step back");
        for t in 18..=37 {
            assert_eq!(go(t as f64, &[at(1900.0)], true), None, "it counts from none again");
        }
        assert_eq!(go(38.0, &[at(1900.0), (2, 7, [1400.0, 0.0, 0.0])], true), Some(2), "player 2 walks into the attack radius");
        assert_eq!(go(39.0, &[at(1900.0)], true), None);
        assert_eq!(go(40.0, &[at(1400.0)], false), Some(1), "one it watches is attacked behind a rock too");
    }
}
