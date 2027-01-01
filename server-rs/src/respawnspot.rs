//! Where a downed player gets up when their bleedout runs out with a mate standing (`[Party] RespawnAt=mate`, the default since
//! mq-run round 110; docs/design/coop-combat.md §1): beside a standing party member, at a spot the server checks on its own data.
//! The owner (2026-11-29): "respawn beside a standing party member ... make sure it's a valid location, and won't lead them to
//! death... like falling off a cliff". Leg 5 (mqrun-05-mq105, 1795965378874's predecessor 1795945819981): Freya's bleedout put her at
//! the party's last load door, 76,000 units behind the party.
//!
//! The rule (`pick`): the mates in the downed player's space first, nearest first, then the rest. Around each, candidates on rings of
//! RINGS, eight directions each, the first pointing away from the nearest foe (behind the mate, seen from the fight). A candidate is
//! valid when, on the server's navmesh (gamedata/navmesh.rs, the same data the story's party placement and the fights' spawns use):
//! - there is walkable ground under it within CLIMB of the mate's own ground (a cliff's foot, a ledge below: no ground at that level);
//! - it is not a water triangle (NVNM flag 0x200);
//! - it is at least EDGE_CLEAR from any navmesh edge with nothing across it (a ledge, a wall, a bridge's side);
//! - the navmesh walks from the mate to it (one island) in at most PATH_MAX times the straight line, and nowhere on the walk is the
//!   ground more than CLIMB below the mate's (no fall between);
//! - it is outside every floor trigger the server knows (Story::trap_zones);
//! - it is SPACING from a spot already given this pass (two downed at once get two spots);
//! - and, where another candidate exists, outside FOE_CLEAR of every foe the server fights in that space.
//! A mate where the server has no navmesh at all: their own position exactly (a place a player stands is valid; an offset there would
//! be unchecked). No candidate anywhere: the first mate's own position when it is on the navmesh, dry and clear of triggers; else
//! None (the caller's door).

use crate::gamedata::navmesh::Navmeshes;

/// The rings round the mate a spot is tried on (units: a body is ~30 across, a step ~70).
pub const RINGS: [f32; 3] = [120.0, 200.0, 300.0];
/// The most the ground may rise or fall from the mate's (the fights' spawn rule, fights.rs SPAWN_CLIMB).
pub const CLIMB: f32 = crate::fights::SPAWN_CLIMB;
/// The longest walk to a spot, in straight lines (fights.rs SPAWN_PATH_MAX).
pub const PATH_MAX: f32 = crate::fights::SPAWN_PATH_MAX;
/// How far a spot keeps from a ledge or a wall (a body and a margin).
pub const EDGE_CLEAR: f32 = 40.0;
/// How far apart two spots given at once are.
pub const SPACING: f32 = 60.0;
/// A foe's melee reach and a step to close it: twice fCombatDistance (sk-sim combat.rs, 141).
pub const FOE_CLEAR: f32 = 2.0 * sk_sim::combat::COMBAT_DISTANCE;
/// NVNM triangle flag: under water.
pub const WATER: u16 = 0x200;

/// A standing party member.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Mate {
    pub id: u16,
    pub space: u32,
    pub pos: [f32; 3],
}

/// What the server knows of the ground and the danger round a mate.
pub struct Ground<'a> {
    pub nav: Option<&'a Navmeshes>,
    /// whether a space is an interior cell (the navmesh's (world 0, cell) key) or a worldspace
    pub interior: &'a dyn Fn(u32) -> bool,
    /// floor triggers near (space, at, radius): (where, radius)
    pub traps: &'a dyn Fn(u32, [f32; 3], f32) -> Vec<([f32; 3], f32)>,
    /// foes the server fights: (space, where)
    pub foes: Vec<(u32, [f32; 3])>,
}

/// The spot chosen.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Spot {
    pub mate: u16,
    pub space: u32,
    pub pos: [f32; 3],
    /// how it was chosen: "checked" (a validated candidate), "near-foe" (validated, every one within a foe's reach), "mate" (the
    /// mate's own position, on the navmesh), "no-navmesh" (the mate's own position, no data to check an offset)
    pub how: &'static str,
}

fn d2(a: [f32; 3], b: [f32; 3]) -> f32 {
    ((a[0] - b[0]).powi(2) + (a[1] - b[1]).powi(2)).sqrt()
}

pub(crate) fn key(g: &Ground, space: u32) -> (u32, u32) {
    if (g.interior)(space) {
        (0, space)
    } else {
        (space, 0)
    }
}

/// Whether `p` (on the ground) is dry and outside every trigger.
fn dry_and_clear(nav: &Navmeshes, g: &Ground, space: u32, p: [f32; 3]) -> bool {
    let (w, c) = key(g, space);
    let Some((mi, ti, _)) = nav.locate(w, c, p, 40.0) else { return false };
    nav.tri_flags(mi, ti) & WATER == 0 && (g.traps)(space, p, 50.0).iter().all(|(z, r)| d2(*z, p) >= *r)
}

/// The candidate spots round one mate, best first, each checked; (clean, near a foe). `spacing`: from a spot already given (SPACING for
/// respawns; landspot.rs spreads a landing party wider).
pub(crate) fn around(nav: &Navmeshes, g: &Ground, m: &Mate, ground: [f32; 3], taken: &[(u32, [f32; 3])], spacing: f32) -> (Option<[f32; 3]>, Option<[f32; 3]>) {
    around_counted(nav, g, m, ground, taken, spacing, &mut None)
}

/// (round 472) Why the candidates round a mate were refused, counted: [no ground within CLIMB, water or within EDGE_CLEAR of an
/// edge, in a trap or beside a spot given, no walk or too long or a drop on it, within a foe's reach].
pub type Refusals = [u32; 5];

fn around_counted(nav: &Navmeshes, g: &Ground, m: &Mate, ground: [f32; 3], taken: &[(u32, [f32; 3])], spacing: f32, why: &mut Option<&mut Refusals>) -> (Option<[f32; 3]>, Option<[f32; 3]>) {
    let mut no = |k: usize| {
        if let Some(w) = why.as_deref_mut() {
            w[k] += 1;
        }
    };
    let (w, c) = key(g, m.space);
    let foes: Vec<[f32; 3]> = g.foes.iter().filter(|f| f.0 == m.space && d2(f.1, ground) < 3000.0).map(|f| f.1).collect();
    // behind the mate seen from the nearest foe; no foe: east first (a fixed order, the same on every run)
    let base = foes
        .iter()
        .min_by(|a, b| d2(**a, ground).total_cmp(&d2(**b, ground)))
        .map_or(0.0, |f| (ground[1] - f[1]).atan2(ground[0] - f[0]));
    let traps = (g.traps)(m.space, ground, RINGS[RINGS.len() - 1] + 100.0);
    let mut near_foe: Option<([f32; 3], f32)> = None;
    for r in RINGS {
        for k in [0i32, 1, -1, 2, -2, 3, -3, 4] {
            let a = base + k as f32 * std::f32::consts::FRAC_PI_4;
            let want = [ground[0] + r * a.cos(), ground[1] + r * a.sin(), ground[2]];
            let Some((mi, ti, z)) = nav.locate(w, c, want, CLIMB) else {
                no(0);
                continue;
            };
            let p = [want[0], want[1], z];
            if nav.tri_flags(mi, ti) & WATER != 0 || nav.edge_clearance(w, c, p, EDGE_CLEAR) < EDGE_CLEAR {
                no(1);
                continue;
            }
            if traps.iter().any(|(t, tr)| d2(*t, p) < *tr) || taken.iter().any(|t| t.0 == m.space && d2(t.1, p) < spacing) {
                no(2);
                continue;
            }
            let Some(walk) = nav.route(w, c, ground, p, 32.0, 2000) else {
                no(3);
                continue;
            };
            let len: f32 = walk.windows(2).map(|s| ((s[1][0] - s[0][0]).powi(2) + (s[1][1] - s[0][1]).powi(2) + (s[1][2] - s[0][2]).powi(2)).sqrt()).sum();
            if len > PATH_MAX * r + 20.0 || walk.iter().any(|q| q[2] < ground[2] - CLIMB) {
                no(3);
                continue;
            }
            let foe = foes.iter().map(|f| d2(*f, p)).fold(f32::MAX, f32::min);
            if foe >= FOE_CLEAR {
                return (Some(p), near_foe.map(|n| n.0));
            }
            no(4);
            if near_foe.is_none_or(|n| foe > n.1) {
                near_foe = Some((p, foe));
            }
        }
    }
    (None, near_foe.map(|n| n.0))
}

/// Where `downed` (its space and position, if known) gets up beside one of `mates` (the standing party members). `taken`: spots
/// already given this pass. None: nowhere checked (the caller falls back to the party's door).
pub fn pick(downed: Option<(u32, [f32; 3])>, mates: &[Mate], g: &Ground, taken: &[(u32, [f32; 3])]) -> Option<Spot> {
    let mut order: Vec<&Mate> = mates.iter().filter(|m| m.space != 0).collect();
    order.sort_by(|a, b| {
        let rank = |m: &Mate| match downed {
            Some((s, p)) if s == m.space => (0, d2(p, m.pos)),
            _ => (1, m.id as f32),
        };
        let (ra, rb) = (rank(a), rank(b));
        ra.0.cmp(&rb.0).then(ra.1.total_cmp(&rb.1))
    });
    let mut backup: Option<Spot> = None;
    let mut own: Option<Spot> = None;
    for m in &order {
        let (w, c) = key(g, m.space);
        let Some(nav) = g.nav.filter(|n| n.covers(w, c, m.pos)) else {
            // no data to check an offset with: the mate's own position, exactly
            return Some(Spot { mate: m.id, space: m.space, pos: m.pos, how: "no-navmesh" });
        };
        // the mate on the navmesh (within a jump's height of it); not on it (in the air, on a rock): no ground to measure from
        let Some((_, _, z)) = nav.locate(w, c, m.pos, CLIMB) else { continue };
        let ground = [m.pos[0], m.pos[1], z];
        let (clean, near) = around(nav, g, m, ground, taken, SPACING);
        if let Some(p) = clean {
            return Some(Spot { mate: m.id, space: m.space, pos: p, how: "checked" });
        }
        if backup.is_none() {
            backup = near.map(|p| Spot { mate: m.id, space: m.space, pos: p, how: "near-foe" });
        }
        if own.is_none() && dry_and_clear(nav, g, m.space, ground) {
            own = Some(Spot { mate: m.id, space: m.space, pos: m.pos, how: "mate" });
        }
    }
    backup.or(own)
}

/// (round 472) Why `pick` found nothing beside `mates`, one line per mate, with positions: no navmesh data there, not on the navmesh
/// within CLIMB (the nearest ground within 2000 units if any: a mate standing on a rock or in the air), or the candidates' refusals
/// counted (`Refusals`) and whether its own spot was refused. Called only when there is no spot (it repeats `pick`'s work).
pub fn why_not(mates: &[Mate], g: &Ground, taken: &[(u32, [f32; 3])]) -> Vec<String> {
    let mut out = Vec::new();
    for m in mates {
        let at = format!("#{} at ({:.0}, {:.0}, {:.0}) in {:08X}", m.id, m.pos[0], m.pos[1], m.pos[2], m.space);
        let (w, c) = key(g, m.space);
        let Some(nav) = g.nav.filter(|n| n.covers(w, c, m.pos)) else {
            out.push(format!("{at}: no navmesh data covers it"));
            continue;
        };
        let Some((_, _, z)) = nav.locate(w, c, m.pos, CLIMB) else {
            let near = nav.locate(w, c, m.pos, 2000.0).map_or("none within 2000".to_string(), |(_, _, z)| format!("ground at z {z:.0} ({:+.0})", z - m.pos[2]));
            out.push(format!("{at}: not on the navmesh within CLIMB {CLIMB:.0} ({near}): no ground to measure the rings from"));
            continue;
        };
        let ground = [m.pos[0], m.pos[1], z];
        let mut why: Refusals = [0; 5];
        let _ = around_counted(nav, g, m, ground, taken, SPACING, &mut Some(&mut why));
        out.push(format!(
            "{at}, ground z {z:.0}: {} ring candidates refused: {} no ground within CLIMB, {} water/edge (< {EDGE_CLEAR:.0}), {} trap/taken, {} no walk/too long/a drop, {} near a foe; its own spot {}",
            why.iter().sum::<u32>(), why[0], why[1], why[2], why[3], why[4],
            if dry_and_clear(nav, g, m.space, ground) { "dry and clear" } else { "refused (water, a trap, or off the mesh by > 40)" }
        ));
    }
    out
}

/// (round 472) A checked spot inside a box (`space`, its `centre` and `reach`; story trigger boxes are where the party stands, so a
/// point in one is on the party's side): the centre, then rings at a quarter and a half of the reach (eight directions, east first),
/// each on the navmesh within the larger of the reach and CLIMB of the centre's height, dry, clear of every navmesh edge by
/// EDGE_CLEAR, outside every floor trigger and SPACING from a spot given. Err: each candidate's refusal, with its position.
pub fn in_box(g: &Ground, space: u32, centre: [f32; 3], reach: f32, taken: &[(u32, [f32; 3])]) -> Result<[f32; 3], Vec<String>> {
    let (w, c) = key(g, space);
    let Some(nav) = g.nav.filter(|n| n.covers(w, c, centre)) else {
        return Err(vec![format!("the box at ({:.0}, {:.0}, {:.0}) in {space:08X}: no navmesh data covers it", centre[0], centre[1], centre[2])]);
    };
    let dz = reach.max(CLIMB);
    let mut why = Vec::new();
    for f in [0.0f32, 0.25, 0.5] {
        for k in 0..(if f == 0.0 { 1 } else { 8 }) {
            let a = k as f32 * std::f32::consts::FRAC_PI_4;
            let want = [centre[0] + f * reach * a.cos(), centre[1] + f * reach * a.sin(), centre[2]];
            let at = format!("({:.0}, {:.0})", want[0], want[1]);
            let Some((mi, ti, z)) = nav.locate(w, c, want, dz) else {
                why.push(format!("{at}: no ground within {dz:.0}"));
                continue;
            };
            let p = [want[0], want[1], z];
            let edge = nav.edge_clearance(w, c, p, EDGE_CLEAR);
            if nav.tri_flags(mi, ti) & WATER != 0 || edge < EDGE_CLEAR {
                why.push(format!("{at} z {z:.0}: water or an edge at {edge:.0}"));
                continue;
            }
            if (g.traps)(space, p, 50.0).iter().any(|(t, r)| d2(*t, p) < *r) || taken.iter().any(|t| t.0 == space && d2(t.1, p) < SPACING) {
                why.push(format!("{at} z {z:.0}: a trap or a spot given"));
                continue;
            }
            return Ok(p);
        }
    }
    Err(why)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::gamedata::navmesh::{Mesh, Tri};
    use std::collections::HashMap;

    const W: u32 = 0x3C;

    /// A mesh of square tiles (two triangles each) of `step` over x0..x1, y0..y1 at height `z(x, y)`; `water(x, y)` flags a tile's
    /// triangles. Neighbours across shared edges; the outer edges have none (ledges).
    fn tiles(form: u32, world: u32, cell: u32, (x0, x1, y0, y1): (f32, f32, f32, f32), step: f32, z: &dyn Fn(f32, f32) -> f32, water: &dyn Fn(f32, f32) -> bool) -> Mesh {
        let (nx, ny) = (((x1 - x0) / step).round() as usize, ((y1 - y0) / step).round() as usize);
        let mut m = Mesh { form, world, cell, grid: ((x0 / 4096.0).floor() as i16, (y0 / 4096.0).floor() as i16), ..Default::default() };
        for j in 0..=ny {
            for i in 0..=nx {
                let (x, y) = (x0 + i as f32 * step, y0 + j as f32 * step);
                m.verts.push([x, y, z(x, y)]);
            }
        }
        let v = |i: usize, j: usize| (j * (nx + 1) + i) as u16;
        for j in 0..ny {
            for i in 0..nx {
                let (cx, cy) = (x0 + (i as f32 + 0.5) * step, y0 + (j as f32 + 0.5) * step);
                let f = if water(cx, cy) { WATER } else { 0 };
                m.tris.push(Tri { v: [v(i, j), v(i + 1, j), v(i + 1, j + 1)], edge: [-1; 3], flags: f });
                m.tris.push(Tri { v: [v(i, j), v(i + 1, j + 1), v(i, j + 1)], edge: [-1; 3], flags: f });
            }
        }
        let mut edges: HashMap<(u16, u16), (usize, usize)> = HashMap::new();
        for t in 0..m.tris.len() {
            for k in 0..3 {
                let (a, b) = (m.tris[t].v[k], m.tris[t].v[(k + 1) % 3]);
                let e = (a.min(b), a.max(b));
                if let Some(&(ot, ok)) = edges.get(&e) {
                    m.tris[t].edge[k] = ot as i16;
                    m.tris[ot].edge[ok] = t as i16;
                } else {
                    edges.insert(e, (t, k));
                }
            }
        }
        m
    }

    fn flat(_: f32, _: f32) -> f32 {
        0.0
    }
    fn dry(_: f32, _: f32) -> bool {
        false
    }
    fn exterior(_: u32) -> bool {
        false
    }
    fn no_traps(_: u32, _: [f32; 3], _: f32) -> Vec<([f32; 3], f32)> {
        Vec::new()
    }

    fn ground<'a>(nav: &'a Navmeshes) -> Ground<'a> {
        Ground { nav: Some(nav), interior: &exterior, traps: &no_traps, foes: Vec::new() }
    }

    fn mate(id: u16, pos: [f32; 3]) -> Mate {
        Mate { id, space: W, pos }
    }

    /// Checks a spot the way the rule says it must be: on ground at the mate's level, walkable to from the mate.
    fn on_ground_near(nav: &Navmeshes, s: &Spot, m: [f32; 3]) {
        let (_, _, z) = nav.locate(W, 0, s.pos, 5.0).expect("on the navmesh");
        assert!((z - m[2]).abs() <= CLIMB, "{s:?}");
        assert!(d2(s.pos, m) <= RINGS[2] + 1.0, "{s:?}");
        assert!(nav.route(W, 0, m, s.pos, 32.0, 2000).is_some(), "walkable from the mate: {s:?}");
    }

    #[test]
    fn flat_ground_a_checked_spot_beside_the_nearest_mate() {
        let mut nav = Navmeshes::default();
        nav.add(tiles(1, W, 0, (0.0, 4000.0, 0.0, 4000.0), 100.0, &flat, &dry));
        let g = ground(&nav);
        let mates = [mate(1, [3000.0, 3000.0, 0.0]), mate(3, [1000.0, 1000.0, 0.0])];
        let s = pick(Some((W, [1500.0, 1500.0, 0.0])), &mates, &g, &[]).unwrap();
        assert_eq!((s.mate, s.how), (3, "checked"), "the nearer mate");
        on_ground_near(&nav, &s, [1000.0, 1000.0, 0.0]);
        assert!(d2(s.pos, mates[1].pos) >= RINGS[0] - 1.0, "beside, not on them");
    }

    #[test]
    fn a_mate_on_a_cliff_edge_gets_a_spot_on_the_mates_side_never_over_the_drop() {
        // a plateau at 1000 for x <= 2000; the plain 1000 below for x > 2000 (its own mesh, no walk between: a cliff)
        let mut nav = Navmeshes::default();
        nav.add(tiles(1, W, 0, (0.0, 2000.0, 0.0, 4000.0), 50.0, &|_, _| 1000.0, &dry));
        nav.add(tiles(2, W, 0, (2000.0, 4000.0, 0.0, 4000.0), 50.0, &flat, &dry));
        // the foe below the cliff: "behind the mate" points over the drop first
        let mut g = ground(&nav);
        g.foes = vec![(W, [1700.0, 2000.0, 1000.0])];
        let m = mate(1, [1950.0, 2000.0, 1000.0]);
        let s = pick(Some((W, [1950.0, 2100.0, 1000.0])), &[m], &g, &[]).unwrap();
        assert_eq!(s.how, "checked");
        assert!(s.pos[0] <= 2000.0 - EDGE_CLEAR + 0.1 && (s.pos[2] - 1000.0).abs() < 1.0, "on the plateau, clear of its edge: {s:?}");
        on_ground_near(&nav, &s, [1950.0, 2000.0, 1000.0]);
        // with no foe either: never on the plain below
        let s = pick(None, &[m], &ground(&nav), &[]).unwrap();
        assert!(s.pos[0] < 2000.0 && s.pos[2] > 900.0, "{s:?}");
        // a slope that drops more than CLIMB over the ring (one walkable mesh, a steep hill): the low side is no spot
        let mut nav = Navmeshes::default();
        nav.add(tiles(3, W, 0, (0.0, 4000.0, 0.0, 4000.0), 50.0, &|x, _| if x > 2000.0 { -(x - 2000.0) * 2.0 } else { 0.0 }, &dry));
        let s = pick(None, &[mate(1, [2000.0, 2000.0, 0.0])], &ground(&nav), &[]).unwrap();
        assert!(s.pos[2] > -CLIMB, "{s:?}");
    }

    #[test]
    fn a_mate_on_a_narrow_bridge_gets_a_spot_on_the_bridge() {
        // a bridge 100 wide (y 1950..2050) over nothing, x 500..3500
        let mut nav = Navmeshes::default();
        nav.add(tiles(1, W, 0, (500.0, 3500.0, 1950.0, 2050.0), 25.0, &|_, _| 500.0, &dry));
        let m = mate(2, [2000.0, 2000.0, 500.0]);
        let s = pick(None, &[m], &ground(&nav), &[]).unwrap();
        assert_eq!(s.how, "checked");
        assert!((s.pos[1] - 2000.0).abs() < 1.0, "along the bridge's middle: {s:?}");
        on_ground_near(&nav, &s, m.pos);
        // a bridge too narrow for any spot clear of its sides (60 wide): the mate's own position
        let mut nav = Navmeshes::default();
        nav.add(tiles(1, W, 0, (500.0, 3500.0, 1970.0, 2030.0), 15.0, &|_, _| 500.0, &dry));
        let s = pick(None, &[m], &ground(&nav), &[]).unwrap();
        assert_eq!((s.how, s.pos), ("mate", m.pos));
    }

    #[test]
    fn a_mate_in_water_gets_a_dry_spot_and_none_in_the_water() {
        // a lake for x > 2000; the mate wading at its shore
        let mut nav = Navmeshes::default();
        nav.add(tiles(1, W, 0, (0.0, 4000.0, 0.0, 4000.0), 50.0, &flat, &|x, _| x > 2000.0));
        let m = mate(1, [2050.0, 2000.0, 0.0]);
        let s = pick(None, &[m], &ground(&nav), &[]).unwrap();
        assert_eq!(s.how, "checked");
        assert!(s.pos[0] < 2000.0, "on the dry side: {s:?}");
        // all water round the mate: no spot, and the mate's own place is water too: nowhere (the door)
        let mut nav = Navmeshes::default();
        nav.add(tiles(1, W, 0, (0.0, 4000.0, 0.0, 4000.0), 50.0, &flat, &|_, _| true));
        assert_eq!(pick(None, &[m], &ground(&nav), &[]), None);
    }

    #[test]
    fn a_foe_beside_the_mate_puts_the_spot_away_from_it() {
        let mut nav = Navmeshes::default();
        nav.add(tiles(1, W, 0, (0.0, 4000.0, 0.0, 4000.0), 100.0, &flat, &dry));
        let mut g = ground(&nav);
        g.foes = vec![(W, [2100.0, 2000.0, 0.0])];
        let m = mate(1, [2000.0, 2000.0, 0.0]);
        let s = pick(None, &[m], &g, &[]).unwrap();
        assert_eq!(s.how, "checked");
        assert!(d2(s.pos, [2100.0, 2000.0, 0.0]) >= FOE_CLEAR && s.pos[0] < 2000.0, "behind the mate, out of the foe's reach: {s:?}");
        // foes all round, every candidate in reach: the farthest of them (validated), not the door
        g.foes = [[0.0f32, 1.0], [1.0, 0.0], [0.0, -1.0], [-1.0, 0.0]].iter().map(|d| (W, [2000.0 + 200.0 * d[0], 2000.0 + 200.0 * d[1], 0.0])).collect();
        let s = pick(None, &[m], &g, &[]).unwrap();
        assert_eq!(s.how, "near-foe");
        on_ground_near(&nav, &s, m.pos);
        // a foe in another space counts for nothing here
        g.foes = vec![(0x1234, [2100.0, 2000.0, 0.0])];
        assert_eq!(pick(None, &[m], &g, &[]).unwrap().how, "checked");
    }

    #[test]
    fn a_trap_trigger_is_never_the_spot() {
        let mut nav = Navmeshes::default();
        nav.add(tiles(1, W, 0, (0.0, 4000.0, 0.0, 4000.0), 100.0, &flat, &dry));
        let plates = |_: u32, _: [f32; 3], _: f32| vec![([2120.0f32, 2000.0, 0.0], 154.0), ([1880.0, 2000.0, 0.0], 154.0)];
        let g = Ground { nav: Some(&nav), interior: &exterior, traps: &plates, foes: Vec::new() };
        let s = pick(None, &[mate(1, [2000.0, 2000.0, 0.0])], &g, &[]).unwrap();
        for (p, r) in plates(0, [0.0; 3], 0.0) {
            assert!(d2(s.pos, p) >= r, "{s:?}");
        }
    }

    #[test]
    fn no_navmesh_gives_the_mates_own_position() {
        let nav = Navmeshes::default();
        let m = mate(1, [123.0, 456.0, 789.0]);
        assert_eq!(pick(None, &[m], &ground(&nav), &[]), Some(Spot { mate: 1, space: W, pos: m.pos, how: "no-navmesh" }));
        let g = Ground { nav: None, interior: &exterior, traps: &no_traps, foes: Vec::new() };
        assert_eq!(pick(None, &[m], &g, &[]).unwrap().pos, m.pos);
        // no standing mate (a wipe is the caller's door): nothing
        assert_eq!(pick(None, &[], &g, &[]), None);
    }

    #[test]
    fn a_mate_in_another_cell_gets_the_spot_in_that_cell_and_the_same_space_comes_first() {
        const INN: u32 = 0x0001_33C6;
        let interior = |s: u32| s == INN;
        let mut nav = Navmeshes::default();
        nav.add(tiles(1, 0, INN, (0.0, 1000.0, 0.0, 1000.0), 50.0, &|_, _| 64.0, &dry));
        nav.add(tiles(2, W, 0, (0.0, 4000.0, 0.0, 4000.0), 100.0, &flat, &dry));
        let g = Ground { nav: Some(&nav), interior: &interior, traps: &no_traps, foes: Vec::new() };
        let inside = Mate { id: 3, space: INN, pos: [500.0, 500.0, 64.0] };
        let s = pick(Some((W, [3000.0, 3000.0, 0.0])), &[inside], &g, &[]).unwrap();
        assert_eq!((s.mate, s.space, s.how), (3, INN, "checked"));
        assert!(nav.locate(0, INN, s.pos, 5.0).is_some() && d2(s.pos, inside.pos) <= RINGS[2] + 1.0);
        // a mate in the downed player's own space is preferred, however far
        let out = mate(1, [500.0, 3500.0, 0.0]);
        assert_eq!(pick(Some((W, [3000.0, 3000.0, 0.0])), &[inside, out], &g, &[]).unwrap().mate, 1);
    }

    #[test]
    fn two_downed_at_once_get_two_spots_apart() {
        let mut nav = Navmeshes::default();
        nav.add(tiles(1, W, 0, (0.0, 4000.0, 0.0, 4000.0), 100.0, &flat, &dry));
        let g = ground(&nav);
        let m = [mate(1, [2000.0, 2000.0, 0.0])];
        let a = pick(None, &m, &g, &[]).unwrap();
        let b = pick(None, &m, &g, &[(a.space, a.pos)]).unwrap();
        assert!(d2(a.pos, b.pos) >= SPACING, "{a:?} {b:?}");
        on_ground_near(&nav, &b, m[0].pos);
    }
}
