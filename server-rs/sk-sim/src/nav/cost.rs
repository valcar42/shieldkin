//! The request's cost filter for the triangle search: the object `FUN_141147E40` builds (vtable 0x1418A8BA8) and its
//! edge-cost method `FUN_141148000`. It gets the 2D centroid distance and returns the cost after, in this order:
//! the allowed-navmesh test for a cross-mesh step, the triangle-flag table (`FUN_140496010`), the search-radius limit,
//! the edge-link type test (`FUN_141148490`), the door-triangle test (`FUN_140495FC0`), the bad-edge penalty
//! (`FUN_141148260`), and the portal-width factor (`FUN_1411483D0`). docs/re/AI.md 7.2.
use super::mesh::NavSet;

/// Pathing settings (`[Pathfinding]` in the exe's INI table, Skyrim.esm does not override them).
pub mod settings {
    /// 0x141ED2528
    pub const AVOID_PREFERRED_TRIANGLE_MULTIPLIER: f32 = 3.0;
    /// 0x141ED2540
    pub const AVOID_PREFERRED_TRIANGLE_CROSSING_MULTIPLIER: f32 = 10.0;
    /// 0x141ED2510 (also the heuristic weight)
    pub const PREFERRED_TRIANGLE_MULTIPLIER: f32 = 0.01;
    /// 0x141ED2558
    pub const BAD_TRIANGLE_MULTIPLIER: f32 = 100.0;
    /// 0x141ED2570
    pub const MAX_EDGE_LENGTH: f32 = 512.0;
    /// 0x141ED2588
    pub const WATER_TRIANGLE_COST_MULTIPLIER: f32 = 4.0;
    /// 0x141ED25A0
    pub const WATER_TRIANGLE_CROSSING_COST_MULTIPLIER: f32 = 5.0;
    /// 0x141ED24F8
    pub const PATHING_LARGE_ACTOR_RADIUS: f32 = 80.0;
}
use settings::*;

/// The request fields the filter reads (`BSPathingRequest`, constructor 0x1411163B0; docs/re/AI.md 7.2).
#[derive(Clone, Copy, Debug)]
pub struct Req {
    /// +0xD0. Default 0x435. Bit 4 clear: only 0x200 triangles may be used; bits 5 and 6 both clear: 0x200 triangles are
    /// forbidden; otherwise 0x200 triangles cost more. Bits 2..3 (mask 0xC) == 8: door triangles are not allowed at all.
    pub flags: u32,
    /// +0xBA (u16). Default 9. Bit 5: avoid the preferred triangles instead of seeking them.
    pub flags_ba: u16,
    /// +0xC0: the actor's radius (default 35.0).
    pub radius: f32,
    /// +0xA0 and +0xAC: a centre and a search radius that bounds the search (default: none).
    pub limit: Option<([f32; 3], f32)>,
    /// +0x8C: the arrival radius (default 35.0; Travel sets it to the Location's radius).
    pub arrive: f32,
    /// +0xB8: how many times the search may run again after a smoothing failure (`iDefaultRetryCount`, 3).
    pub passes: u32,
    /// +0xBA bit 2: when smoothing fails on the last pass, use the triangle centres instead of failing the request. The engine's default
    /// is off (the request then fails); here it is ON because the extra nodes the engine builds near a start or goal that is close to a
    /// wall (`FUN_141180060`) are not ported, and those are what let it succeed there (docs/re/AI.md 7.2).
    pub centres_fallback: bool,
    /// (r1125) look for the goal on its own exterior grid cell's navmesh from the first search on (route.rs `SK_PATH_GOAL_CELL`: a fight's request)
    pub goal_cell: bool,
    /// Every door-gated triangle (flag 0x1000) may be entered, at no extra cost, as if the actor had opened its door: for asking whether a route exists through doors a
    /// step beyond what the sim lets an NPC open today (the engine's request has a door handler, +0xC8: the actor opens the unlocked ones). Off by default.
    pub doors_pass: bool,
}

impl Default for Req {
    fn default() -> Req {
        Req { flags: 0x435, flags_ba: 9, radius: 35.0, limit: None, arrive: 35.0, passes: 3, centres_fallback: true, goal_cell: false, doors_pass: false }
    }
}

impl Req {
    /// The request an actor's travel builds (`FUN_140728410`, called for a package's travel/follow path): the plain `PathingRequest`
    /// (radius 35 only until this overwrites it), with the radius `+0xC0` from the actor's bounds (`FUN_14060A360`, the Actor vfunc
    /// +0x48 of its sub-object at +0xB8): `scale x max(bound width x, bound width y) x 0.5`, at least 16, where `scale` is
    /// `refScale x 0.01` (x the race/NPC height factor for an NPC, `FUN_14029E390`) and the bounds are the base form's OBND. The
    /// walks/swims bits (0x10 / 0x20 of +0xD0) come from the race flags (bits 8 and 6 of its data flags). A Nord at scale 1 (OBND
    /// 44 x 28, race height 1.03) asks for radius 22.66: far narrower than the request default 35, which is why the inn's gaps
    /// are passable for it.
    pub fn for_actor(obnd_min: [f32; 3], obnd_max: [f32; 3], scale: f32, race_flags: u32) -> Req {
        let mut r = Req::default();
        r.radius = actor_radius(obnd_min, obnd_max, scale);
        r.flags = (r.flags & !0x30) | if race_flags >> 8 & 1 != 0 { 0x10 } else { 0 } | if race_flags >> 6 & 1 != 0 { 0x20 } else { 0 };
        r
    }
}

/// `FUN_14060A360`: the radius an actor's path requests carry.
pub fn actor_radius(obnd_min: [f32; 3], obnd_max: [f32; 3], scale: f32) -> f32 {
    let w = (obnd_max[0] - obnd_min[0]).max(obnd_max[1] - obnd_min[1]);
    if w <= 0.0 {
        return 16.0;
    }
    (scale * w * 0.5).max(16.0)
}

/// `FUN_1405E9950`: the actor's height for the request (`+0xC4`).
pub fn actor_height(obnd_min: [f32; 3], obnd_max: [f32; 3], scale: f32) -> f32 {
    scale * (obnd_max[2] - obnd_min[2])
}

/// One cost-table entry (`FUN_140495720`, `FUN_1404957D0`): the triangle-flag mask, the cost factor when the entered
/// triangle has the flag (`a`) and when it does not (`b`), and the factor when the flag differs between the two
/// triangles (`c`).
#[derive(Clone, Copy, Debug)]
struct Entry {
    mask: u32,
    a: f32,
    b: f32,
    c: f32,
}

/// What the request's door handler (request +0xC8) answers for a door-gated triangle (`FUN_141104900` calls its vfunc
/// +0x10 for each door on the triangle; the answer adds a cost). Without a handler a door-gated triangle is a wall.
pub trait DoorHandler {
    /// (mesh form, triangle): `Some(extra cost)` if the actor can pass every door there.
    fn passes(&self, mesh: u32, tri: u16) -> Option<f32>;
}

pub struct Filter<'a> {
    /// Mesh indices a step may enter from another mesh (`None`: every loaded mesh).
    pub allowed: Option<&'a [usize]>,
    table: Vec<Entry>,
    required: u32,
    forbidden: u32,
    pub(super) limit: Option<([f32; 3], f32)>,
    doors_ok: bool,
    pass_doors: bool,
    pub door: Option<&'a dyn DoorHandler>,
    /// (mesh index, triangle, edge): crossing one of these costs `BAD_TRIANGLE_MULTIPLIER` times more
    pub bad_edges: &'a [(usize, u16, u32)],
}

impl<'a> Filter<'a> {
    /// `FUN_141147E40` + `FUN_140495080`.
    pub fn new(req: &Req, allowed: Option<&'a [usize]>, door: Option<&'a dyn DoorHandler>, bad_edges: &'a [(usize, u16, u32)]) -> Filter<'a> {
        let (a, c) = if req.flags_ba >> 5 & 1 == 0 { (PREFERRED_TRIANGLE_MULTIPLIER, 1.0) } else { (AVOID_PREFERRED_TRIANGLE_MULTIPLIER, AVOID_PREFERRED_TRIANGLE_CROSSING_MULTIPLIER) };
        let mut table = vec![Entry { mask: 0x40, a, b: 1.0, c }];
        let mut required = 0u32;
        let mut forbidden = 0u32;
        let need = req.flags >> 4 & 1 == 0;
        let ban = req.flags >> 5 & 1 == 0 && req.flags >> 6 & 1 == 0;
        if need {
            required |= 0x200;
        }
        if ban {
            forbidden |= 0x200;
        }
        if !need && !ban {
            table.push(Entry { mask: 0x200, a: WATER_TRIANGLE_COST_MULTIPLIER, b: 1.0, c: WATER_TRIANGLE_CROSSING_COST_MULTIPLIER });
        }
        if PATHING_LARGE_ACTOR_RADIUS < req.radius {
            forbidden |= 0x10;
        }
        Filter { allowed, table, required, forbidden, limit: req.limit.filter(|(_, r)| *r != f32::MAX && *r > 0.0), doors_ok: req.flags & 0xC != 8, pass_doors: req.doors_pass, door, bad_edges }
    }

    /// `FUN_141148000`. `d` = the 2D distance between the centroids; `None` = the step is not allowed.
    #[allow(clippy::too_many_arguments)]
    pub fn edge_cost(&self, set: &NavSet, cm: usize, ct: u16, k: usize, nm: usize, nt: u16, _cpos: [f32; 3], npos: [f32; 3], d: f32) -> Option<f32> {
        // a step into another mesh: that mesh must be one of the search's
        if cm != nm {
            if let Some(list) = self.allowed {
                if !list.contains(&nm) {
                    return None;
                }
            }
        }
        let from = set.meshes[cm].tris[ct as usize].bits();
        let to = set.meshes[nm].tris[nt as usize].bits();
        let mut cost = d;
        // FUN_140496010: the flag table
        if self.forbidden & to != 0 || self.required & to != self.required {
            return None;
        }
        for e in &self.table {
            if (from ^ to) & e.mask != 0 {
                cost = e.c * cost;
            }
            let f = if to & e.mask == 0 { e.b } else { e.a };
            cost = f * cost;
        }
        // the search-radius limit: the entered centroid must lie within it (the limit is squared in the filter)
        if let Some((c, r)) = self.limit {
            let (dx, dy, dz) = (npos[0] - c[0], npos[1] - c[1], npos[2] - c[2]);
            if r * r < dx * dx + dy * dy + dz * dz {
                return None;
            }
        }
        // FUN_141148490: a link on the edge we leave by, of a blocked type
        let tri = &set.meshes[cm].tris[ct as usize];
        if k < 3 && tri.flags >> k & 1 != 0 {
            if let Some(link) = set.meshes[cm].links.get(tri.e[k] as usize) {
                if link.kind & 0xFFFF_FFFD != 0 {
                    return None;
                }
            }
        }
        // FUN_140495FC0: the entered triangle is door-gated (flag bit 12)
        if to >> 12 & 1 != 0 {
            let mut ok = false;
            if self.doors_ok && self.pass_doors {
                ok = true;
            } else if self.doors_ok {
                if let Some(h) = self.door {
                    if let Some(extra) = h.passes(set.meshes[nm].form, nt) {
                        cost += extra;
                        ok = true;
                    }
                }
            }
            if !ok {
                return None;
            }
        }
        // FUN_141148260: edges that made an earlier smoothing fail
        if self.bad_edges.iter().any(|&(m, t, e)| m == cm && t == ct && e as usize == k) {
            cost = BAD_TRIANGLE_MULTIPLIER * cost;
        }
        // FUN_1411483D0: wide portals are cheaper: (1 - len / 512, clamped to [0, 1]) + 1, halved
        let m = &set.meshes[cm];
        let a = m.verts[tri.v[k] as usize];
        let b = m.verts[tri.v[(k + 1) % 3] as usize];
        let (ex, ey) = (a[0] - b[0], a[1] - b[1]);
        let len = (ex * ex + ey * ey).sqrt();
        let mut w = 1.0 - len * (1.0 / MAX_EDGE_LENGTH);
        if w > 1.0 {
            w = 1.0;
        } else if w < 0.0 {
            w = 0.0;
        }
        cost = (w + 1.0) * 0.5 * cost;
        Some(cost)
    }
}
