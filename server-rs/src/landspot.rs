//! Where a party trip sets each player down (mq-run round 145; docs/design/party-travel.md "Landing spots"): a spot the server checks
//! on its own navmesh, one per member, the same rule a respawn beside a mate uses (respawnspot.rs). The games used to MoveTo the map
//! marker reference itself (client Travel.cpp); High Hrothgar's marker 00016352 stands 770 from the navmesh in a rock hollow under the
//! porch, and in the peace-council leg (batch-1130-1513/285677df) the three bots wedged there for 8 to 17 minutes each. The owner's
//! rule for a respawn (2026-11-29: "make sure it's a valid location, and won't lead them to death... like falling off a cliff") holds
//! for any placed player: on walkable ground, not inside rock, not at a fall edge, and the party spread, not stacked.
//!
//! The rule (`pick`):
//! - **The centre.** The game's own fast travel sets the player down at the marker's linked reference with no keyword when it has one
//!   (an XMarkerHeading in the marker's cell: High Hrothgar's 00085302 on the Seven Thousand Steps' landing below the hall's doors; the
//!   pilot's rehearsal has used it since mq-run round 18). That arrival is the centre when navmesh ground lies under it within
//!   ARRIVE_DZ; otherwise the marker's own place.
//! - **The first spot**: the triangle centre nearest the centre (height counted twice: a spot on the same level beats one down a
//!   gorge), searched out to SEARCH, that is dry (no NVNM water flag), EDGE_CLEAR from any open navmesh edge (a ledge, a wall),
//!   outside every floor trigger the server knows, on a stretch of navmesh that walks on at least ISLAND (not a scrap on a rock or a
//!   roof), and round which every other member gets a spot.
//! - **The others**: respawnspot's ring rule round the first spot (120/200/300 in eight directions; on the ground within CLIMB, dry,
//!   clear of edges and triggers, walked to from the first spot in at most PATH_MAX times the straight line with no drop on the way),
//!   SPREAD apart. Where the ground holds fewer, respawnspot's SPACING, then the first spot itself ("shared").
//! - No navmesh within SEARCH of the marker or its arrival (the cells round them have none): None (the games keep the marker, as before).

use crate::gamedata::navmesh::Navmeshes;
use crate::respawnspot::{self, Ground, Mate};

/// How far round the centre the first spot is looked for, in turn.
pub const SEARCH: [f32; 5] = [200.0, 500.0, 1000.0, 2000.0, 3500.0];
/// The arrival heading counts as on the mesh when navmesh ground lies this near its height under it.
pub const ARRIVE_DZ: f32 = 150.0;
/// A landing keeps this far from an open navmesh edge (a body, a margin, and a step's slack after the load).
pub const EDGE_CLEAR: f32 = 60.0;
/// The navmesh at a landing walks on at least this far.
pub const ISLAND: f32 = 800.0;
/// How far apart the party lands.
pub const SPREAD: f32 = 100.0;
/// Candidates checked per centre (nearest first), a bound on the work of one grant.
pub const MAX_CANDIDATES: usize = 600;

/// The spots chosen for one trip.
#[derive(Clone, Debug, PartialEq)]
pub struct Landing {
    /// one per member asked for, in order
    pub spots: Vec<[f32; 3]>,
    /// the centre used: "arrival" (the marker's linked heading) or "marker"
    pub from: &'static str,
    /// "spread" (all SPREAD apart), "tight" (some only SPACING apart), "shared" (some on the first spot)
    pub how: &'static str,
    /// the first spot's distance from the marker itself (3D)
    pub off: f32,
}

fn d3(a: [f32; 3], b: [f32; 3]) -> f32 {
    ((a[0] - b[0]).powi(2) + (a[1] - b[1]).powi(2) + (a[2] - b[2]).powi(2)).sqrt()
}

fn rank(c: [f32; 3], p: [f32; 3]) -> f32 {
    (c[0] - p[0]).powi(2) + (c[1] - p[1]).powi(2) + (2.0 * (c[2] - p[2])).powi(2)
}

/// Whether `p` (a triangle's centre, on the ground) is a good first spot, without the partners.
fn good(nav: &Navmeshes, g: &Ground, space: u32, mi: usize, ti: usize, p: [f32; 3]) -> bool {
    let (w, c) = respawnspot::key(g, space);
    nav.tri_flags(mi, ti) & respawnspot::WATER == 0
        && (g.traps)(space, p, 50.0).iter().all(|(z, r)| ((z[0] - p[0]).powi(2) + (z[1] - p[1]).powi(2)).sqrt() >= *r)
        && nav.edge_clearance(w, c, p, EDGE_CLEAR) >= EDGE_CLEAR
        && nav.island_extent(w, c, p, ISLAND, 6000) >= ISLAND
}

/// The partners round a first spot `p`: (spots, how); `need` more than the first.
fn partners(nav: &Navmeshes, g: &Ground, space: u32, p: [f32; 3], need: usize, spacing: f32) -> Vec<[f32; 3]> {
    let m = Mate { id: 0, space, pos: p };
    let mut taken = vec![(space, p)];
    let mut out = Vec::new();
    for _ in 0..need {
        let (clean, near) = respawnspot::around(nav, g, &m, p, &taken, spacing);
        let Some(q) = clean.or(near) else { break };
        taken.push((space, q));
        out.push(q);
    }
    out
}

/// The landing spots of `n` members for a trip to the marker at `marker` in `space` (`arrive`: its linked heading's place, if any).
pub fn pick(g: &Ground, space: u32, marker: [f32; 3], arrive: Option<[f32; 3]>, n: usize) -> Option<Landing> {
    let nav = g.nav?;
    let (w, c) = respawnspot::key(g, space);
    let n = n.max(1);
    let mut centres: Vec<(&'static str, [f32; 3])> = Vec::new();
    if let Some(a) = arrive.filter(|a| nav.locate(w, c, *a, ARRIVE_DZ).is_some()) {
        centres.push(("arrival", a));
    }
    centres.push(("marker", marker));
    // (the best partial: a good first spot with fewer partners than wanted)
    let mut partial: Option<(&'static str, [f32; 3], usize)> = None;
    for (from, centre) in centres {
        let mut tried = std::collections::HashSet::new();
        let mut checked = 0usize;
        for r in SEARCH {
            let mut cands: Vec<(usize, usize, [f32; 3])> = nav.triangles_near(w, c, centre, r).into_iter().filter(|(mi, ti, _)| !tried.contains(&(*mi, *ti))).collect();
            cands.sort_by(|a, b| rank(centre, a.2).total_cmp(&rank(centre, b.2)));
            for (mi, ti, p) in cands {
                if checked >= MAX_CANDIDATES {
                    break;
                }
                tried.insert((mi, ti));
                checked += 1;
                if !good(nav, g, space, mi, ti, p) {
                    continue;
                }
                let rest = partners(nav, g, space, p, n - 1, SPREAD);
                if rest.len() == n - 1 {
                    let mut spots = vec![p];
                    spots.extend(rest);
                    return Some(Landing { spots, from, how: "spread", off: d3(p, marker) });
                }
                if partial.is_none_or(|(_, _, k)| rest.len() > k) {
                    partial = Some((from, p, rest.len()));
                }
            }
        }
    }
    // no stretch holds the whole party SPREAD apart: the best first spot, the rest closer, then on it
    let (from, p, _) = partial?;
    let mut spots = vec![p];
    spots.extend(partners(nav, g, space, p, n - 1, respawnspot::SPACING));
    let how = if spots.len() == n { "tight" } else { "shared" };
    while spots.len() < n {
        spots.push(p);
    }
    Some(Landing { spots, from, how, off: d3(p, marker) })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::gamedata::navmesh::{Mesh, Tri};

    const W: u32 = 0x3C;

    /// A flat square of tiles over x0..x1, y0..y1 at height z (one mesh in grid cell (0,0); neighbours across shared edges).
    fn square(form: u32, (x0, x1, y0, y1): (f32, f32, f32, f32), step: f32, z: f32) -> Mesh {
        let (nx, ny) = (((x1 - x0) / step) as usize, ((y1 - y0) / step) as usize);
        let mut m = Mesh { form, world: W, cell: 0, grid: ((x0 / 4096.0).floor() as i16, (y0 / 4096.0).floor() as i16), ..Default::default() };
        for j in 0..=ny {
            for i in 0..=nx {
                m.verts.push([x0 + i as f32 * step, y0 + j as f32 * step, z]);
            }
        }
        let v = |i: usize, j: usize| (j * (nx + 1) + i) as u16;
        for j in 0..ny {
            for i in 0..nx {
                m.tris.push(Tri { v: [v(i, j), v(i + 1, j), v(i + 1, j + 1)], edge: [-1; 3], flags: 0 });
                m.tris.push(Tri { v: [v(i, j), v(i + 1, j + 1), v(i, j + 1)], edge: [-1; 3], flags: 0 });
            }
        }
        let mut edges: std::collections::HashMap<(u16, u16), (usize, usize)> = std::collections::HashMap::new();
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

    fn ground(nav: &Navmeshes) -> Ground<'_> {
        Ground { nav: Some(nav), interior: &|_| false, traps: &|_, _, _| Vec::new(), foes: Vec::new() }
    }

    #[test]
    fn a_marker_off_the_mesh_lands_the_party_on_it_spread() {
        let mut nav = Navmeshes::default();
        nav.add(square(0xA1, (0.0, 3000.0, 0.0, 3000.0), 100.0, 0.0));
        // the marker 700 east of the mesh's edge, 150 up a rock
        let l = pick(&ground(&nav), W, [3700.0, 1500.0, 150.0], None, 3).unwrap();
        assert_eq!(l.spots.len(), 3);
        assert_eq!((l.from, l.how), ("marker", "spread"));
        for (i, s) in l.spots.iter().enumerate() {
            assert!(nav.locate(W, 0, *s, 5.0).is_some() && nav.edge_clearance(W, 0, *s, 40.0) >= 40.0, "{s:?}");
            for t in &l.spots[i + 1..] {
                assert!(d3(*s, *t) >= SPREAD - 0.5, "{s:?} {t:?}");
            }
        }
        assert!(l.spots[0][0] > 2700.0 && l.off < 1000.0, "{l:?}");
    }

    #[test]
    fn the_linked_arrival_on_the_mesh_is_the_centre() {
        let mut nav = Navmeshes::default();
        nav.add(square(0xA1, (0.0, 3000.0, 0.0, 3000.0), 100.0, 0.0));
        let l = pick(&ground(&nav), W, [3700.0, 1500.0, 150.0], Some([500.0, 500.0, 0.0]), 3).unwrap();
        assert_eq!(l.from, "arrival");
        assert!(d3(l.spots[0], [500.0, 500.0, 0.0]) < 100.0, "{l:?}");
        // an arrival off the mesh (300 above it) is not used
        let l = pick(&ground(&nav), W, [3700.0, 1500.0, 150.0], Some([500.0, 500.0, 300.0]), 3).unwrap();
        assert_eq!(l.from, "marker");
    }

    #[test]
    fn a_scrap_of_mesh_on_a_rock_is_never_the_landing() {
        let mut nav = Navmeshes::default();
        nav.add(square(0xA1, (0.0, 3000.0, 0.0, 3000.0), 100.0, 0.0));
        // a 300 x 300 scrap right under the marker, 400 up (no link to the ground)
        nav.add(square(0xA2, (3400.0, 3700.0, 1400.0, 1700.0), 100.0, 400.0));
        let l = pick(&ground(&nav), W, [3550.0, 1550.0, 400.0], None, 3).unwrap();
        assert!(l.spots.iter().all(|s| s[2] == 0.0 && s[0] <= 3000.0), "{l:?}");
    }

    #[test]
    fn water_and_traps_are_never_the_landing_and_no_navmesh_is_none() {
        let mut nav = Navmeshes::default();
        let mut m = square(0xA1, (0.0, 3000.0, 0.0, 3000.0), 100.0, 0.0);
        for t in &mut m.tris {
            let x = m.verts[t.v[0] as usize][0];
            if x >= 1000.0 {
                t.flags |= respawnspot::WATER;
            }
        }
        nav.add(m);
        let traps = |_: u32, _: [f32; 3], _: f32| vec![([900.0, 1500.0, 0.0], 150.0)];
        let g = Ground { nav: Some(&nav), interior: &|_| false, traps: &traps, foes: Vec::new() };
        let l = pick(&g, W, [1500.0, 1500.0, 0.0], None, 3).unwrap();
        for s in &l.spots {
            assert!(s[0] < 1000.0, "{s:?} in the water");
            assert!(((s[0] - 900.0).powi(2) + (s[1] - 1500.0).powi(2)).sqrt() >= 150.0, "{s:?} on the trap");
        }
        assert_eq!(pick(&g, W, [50000.0, 50000.0, 0.0], None, 3), None);
        assert_eq!(pick(&Ground { nav: None, interior: &|_| false, traps: &|_, _, _| Vec::new(), foes: Vec::new() }, W, [0.0; 3], None, 3), None);
    }

    #[test]
    fn a_narrow_ledge_shares_rather_than_fails() {
        let mut nav = Navmeshes::default();
        // a 200-wide, 2000-long ledge: one spot 60 from both sides at most
        nav.add(square(0xA1, (0.0, 2000.0, 0.0, 200.0), 50.0, 0.0));
        let l = pick(&ground(&nav), W, [1000.0, 100.0, 0.0], None, 3).unwrap();
        assert_eq!(l.spots.len(), 3);
        assert!(l.spots.iter().all(|s| s[1] >= 59.0 && s[1] <= 141.0), "{l:?}");
    }
}
