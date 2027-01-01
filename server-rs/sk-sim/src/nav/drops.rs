//! (r1125, 12-29, `SK_DROP_LINKS`) The places a navmesh leads down off a ledge: its type-2 edge links.
//!
//! What type 2 is, measured (docs/re/AI.md section 7, "Link types"): over every navmesh the game ships, links of type 1 and 2 come in 2353
//! pairs, one each way; the edge of the type-2 side lies higher in 2352 of them (median 116, 95% under 599) and level in one, never lower. The
//! engine's path search takes type 2 and refuses type 1 (`FUN_141148490`, cost.rs). So a type-2 link is the way DOWN and its pair the way up,
//! which nobody walks. How the engine moves a body over one (`FUN_1411642B0`, the link object on the break node) is not decompiled.

use super::mesh::NavSet;
use super::ray::across;

/// A type-2 link: the edge it leaves by (`a`..`b`) and the height of the edge it leads to.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct DropLink {
    pub a: [f32; 3],
    pub b: [f32; 3],
    pub low: f32,
}

/// How far (units, level) from its link's edge a body may step off the ledge, and how far over or under that edge it may stand there. Ours:
/// navmesh and rock disagree at a lip (the 7000 Steps' ledge ends some 90 short of the link's edge, and 45 under it).
pub const LIP: f32 = 128.0;
/// How far under the link's lower edge the ground may lie: a navmesh runs a little over the ground it was made on.
pub const LOW_REACH: f32 = 60.0;

impl DropLink {
    /// How far down a body at `p` may step here; None: `p` is not at this link's lip.
    pub fn depth_at(&self, p: [f32; 3]) -> Option<f32> {
        let d = [self.b[0] - self.a[0], self.b[1] - self.a[1]];
        let l2 = d[0] * d[0] + d[1] * d[1];
        let t = if l2 > 0.0 { (((p[0] - self.a[0]) * d[0] + (p[1] - self.a[1]) * d[1]) / l2).clamp(0.0, 1.0) } else { 0.0 };
        let (x, y, z) = (self.a[0] + d[0] * t - p[0], self.a[1] + d[1] * t - p[1], self.a[2] + (self.b[2] - self.a[2]) * t - p[2]);
        (x * x + y * y <= LIP * LIP && z.abs() <= LIP).then_some(p[2] - self.low + LOW_REACH)
    }
}

/// Every type-2 link of `set` whose two sides are both in it.
pub fn of(set: &NavSet) -> Vec<DropLink> {
    let mut out = Vec::new();
    for (mi, m) in set.meshes.iter().enumerate() {
        for (t, tri) in m.tris.iter().enumerate() {
            for k in 0..3usize {
                if tri.flags >> k & 1 == 0 || m.links.get(tri.e[k] as usize).map_or(true, |l| l.kind != 2) {
                    continue;
                }
                let Some((ni, nt, ne)) = across(set, mi, t as u16, k) else { continue };
                let n = &set.meshes[ni];
                let v = |j: usize| n.verts[n.tris[nt as usize].v[j % 3] as usize][2];
                let low = v(ne as usize).min(v(ne as usize + 1));
                out.push(DropLink { a: m.verts[tri.v[k] as usize], b: m.verts[tri.v[(k + 1) % 3] as usize], low });
            }
        }
    }
    out
}
