//! (r632) The navmesh as the ground of a world with no collision under a body: a server-walked actor outdoors stands and walks on the
//! navmesh's triangles where its world (the Open world, or a cell bank's collision with no cell there) has nothing under it.
//!
//! Why the navmesh: the engine walks a high-process actor on collision (the character controller over terrain and statics); the
//! navmesh is built over that same collision and follows it closely (r630's stale-collision.tsv: 94-100 % of the sampled navmesh points
//! of 130 exterior bank blocks have a collision surface within 40 units of their height; tools/linux/gym/col_check.py TOL). Where the
//! server has no collision for a place (an exterior alias region before r632 had none at all: the Open world, so an actor kept the
//! height it was adopted at for a 19 km walk), the triangle under the body is the best ground the data has, and every step of a
//! Travel's path lies on such a triangle (the path's nodes are on them: nav::path `Node`).
//!
//! The rule, per move: the inner world moves the body (its collision, its walls); where the inner world has collision under the end
//! (`ground_within`), that is the ground (the controller's own landing). Where it has none, the body's height is the navmesh's at
//! its new (x, y): the triangle under it nearest in z (a bridge over a road keeps the actor on the level it is on), grounded, no
//! vertical speed. Off every triangle (no navmesh there) the inner world's answer stands. Deterministic: f32 in a fixed order over
//! the set's meshes (ordered by form) and each mesh's grid cell list.
use crate::nav::locate;
use crate::nav::mesh::NavSet;
use crate::state::{EntityId, State, Vec3};
use crate::world::{MoveReq, Struck, World};

/// How far under a body the inner world's collision counts as its ground (units): a step's riser, a slope's dip within one move.
pub const COLLISION_DEPTH: f32 = 60.0;

pub struct NavGround {
    inner: Box<dyn World>,
    set: NavSet,
    /// the worldspace whose meshes are the ground (a window may hold another space's meshes, at the same coordinates: the far side of a
    /// city's gate); 0: every mesh of the set
    world: u32,
    identity: u64,
}

impl NavGround {
    pub fn new(inner: Box<dyn World>, set: NavSet, world: u32) -> NavGround {
        // the identity mixes the meshes' forms into the inner world's: a game's world without this ground follows the server here
        let mut h = inner.identity() ^ 0x6e61_7667_726f_756e ^ world as u64; // "navgroun"
        for m in set.meshes.iter().filter(|m| world == 0 || m.world == world) {
            h = h.rotate_left(5) ^ (m.form as u64).wrapping_mul(0x9E37_79B9_7F4A_7C15);
        }
        NavGround { inner, set, world, identity: h }
    }

    /// The navmesh's height under (p.x, p.y): the triangle there nearest p.z in height. None: no triangle under it.
    pub fn height(&self, p: Vec3) -> Option<f32> {
        height_in(&self.set, self.world, [p.x, p.y, p.z])
    }

    pub fn inner(&self) -> &dyn World {
        &*self.inner
    }
}

/// The navmesh's height under (p[0], p[1]) in `set`'s meshes of `world` (0: all): of the triangles under it (every such mesh whose grid
/// box holds the point; flag bit 5 triangles too: they are floor, only never a path's end), the one nearest p[2] in height. None: no
/// triangle under it.
pub fn height_in(set: &NavSet, world: u32, p: [f32; 3]) -> Option<f32> {
    let mut best: Option<f32> = None;
    for m in set.meshes.iter().filter(|m| world == 0 || m.world == world) {
        let gb = &m.grid;
        if !(gb.min[0] <= p[0] && p[0] <= gb.max[0] && gb.min[1] <= p[1] && p[1] <= gb.max[1]) {
            continue;
        }
        for &t in locate::cell_tris(gb, p[0], p[1]) {
            let Some(tri) = m.tris.get(t as usize) else { continue };
            let v = |i: usize| m.verts[tri.v[i] as usize];
            if let Some(dz) = locate::point_in_tri(v(0), v(1), v(2), p) {
                if best.map_or(true, |b: f32| dz.abs() < (b - p[2]).abs()) {
                    best = Some(p[2] + dz);
                }
            }
        }
    }
    best
}

impl World for NavGround {
    fn identity(&self) -> u64 {
        self.identity
    }
    fn sync(&mut self, state: &State) {
        self.inner.sync(state)
    }
    fn move_character(&mut self, id: EntityId, pos: Vec3, vel: Vec3, ground: bool, dt: f32) -> (Vec3, Vec3, bool) {
        // (r968) outside the cells the inner world was built from (one the bank lacks, or not built yet) that world holds a body where it
        // is: there the navmesh alone is the world, as where there is no collision at all
        let end = Vec3::new(pos.x + vel.x * dt, pos.y + vel.y * dt, pos.z);
        if !(self.inner.covers(pos) && self.inner.covers(end)) {
            if let Some(z) = self.height(end) {
                return (Vec3::new(end.x, end.y, z), Vec3::new(vel.x, vel.y, 0.0), true);
            }
        }
        let (new, out, g) = self.inner.move_character(id, pos, vel, ground, dt);
        if self.inner.ground_within(new, COLLISION_DEPTH) == Some(true) {
            return (new, out, g);
        }
        // nothing of the inner world's under the end: the navmesh's triangle there is the ground (looked for from the body's height
        // before the move, so a fall the inner world began does not pick a lower level)
        match self.height(Vec3::new(new.x, new.y, pos.z)) {
            Some(z) => (Vec3::new(new.x, new.y, z), Vec3::new(out.x, out.y, 0.0), true),
            None => (new, out, g),
        }
    }
    fn prefetch_moves(&mut self, reqs: &[MoveReq]) {
        self.inner.prefetch_moves(reqs)
    }
    fn void_holds(&mut self) -> Vec<(EntityId, Vec3)> {
        self.inner.void_holds()
    }
    fn ground_within(&self, p: Vec3, depth: f32) -> Option<bool> {
        // a triangle under p within `depth` (or a little over it: a body resting on it) is ground; else the inner world's answer (the
        // Open world's None: this ground only adds floor, it never makes a void the inner world would not)
        if self.height(p).is_some_and(|z| z <= p.z + 50.0 && p.z - z <= depth) {
            return Some(true);
        }
        self.inner.ground_within(p, depth)
    }
    fn floor_under(&self, p: Vec3, lift: f32, depth: f32) -> Option<f32> {
        self.inner.floor_under(p, lift, depth)
    }
    fn covers(&self, p: Vec3) -> bool {
        self.inner.covers(p)
    }
    fn set_held_open(&mut self, forms: &[(u32, bool)]) {
        self.inner.set_held_open(forms)
    }
    fn line_of_sight(&mut self, a: Vec3, b: Vec3) -> bool {
        self.inner.line_of_sight(a, b)
    }
    fn ray_hit(&mut self, a: Vec3, b: Vec3) -> Option<f32> {
        self.inner.ray_hit(a, b)
    }
    fn door_distance(&self, a: Vec3, b: Vec3, form: u32) -> Option<f32> {
        self.inner.door_distance(a, b, form)
    }
    fn probe(&self) -> Option<&dyn crate::nav::probe::Probe> {
        self.inner.probe()
    }
    fn wakes(&self, pos: Vec3) -> bool {
        self.inner.wakes(pos)
    }
    fn post_step(&mut self, state: &mut State) {
        self.inner.post_step(state)
    }
    fn start_ragdoll(&mut self, state: &mut State, id: EntityId, cause: &crate::ragdoll_rules::Cause) -> bool {
        self.inner.start_ragdoll(state, id, cause)
    }
    fn push_ragdoll_body(&mut self, state: &mut State, id: EntityId, bone: usize, lin: Vec3, ang: Vec3) -> bool {
        self.inner.push_ragdoll_body(state, id, bone, lin, ang)
    }
    fn impact_model(&self) -> bool {
        self.inner.impact_model()
    }
    fn actor_kg(&self, state: &State, id: EntityId) -> f32 {
        self.inner.actor_kg(state, id)
    }
    fn gates(&self) -> u32 {
        self.inner.gates()
    }
    fn set_gates(&mut self, gates: u32) {
        self.inner.set_gates(gates)
    }
    fn strike_actor(&mut self, state: &mut State, id: EntityId, j: Vec3, contact: &str, local: f32) -> Struck {
        self.inner.strike_actor(state, id, j, contact, local)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::nav::mesh::{Grid, NavMesh, Tri};
    use crate::world::Open;

    /// A square of two triangles from (0,0) to (1000,1000) rising from z 0 at x 0 to z 100 at x 1000.
    fn slope(form: u32, z0: f32) -> NavMesh {
        let verts = vec![[0.0, 0.0, z0], [1000.0, 0.0, z0 + 100.0], [1000.0, 1000.0, z0 + 100.0], [0.0, 1000.0, z0]];
        let tris = vec![Tri { v: [0, 1, 2], e: [-1, -1, 1], flags: 0, ..Default::default() }, Tri { v: [0, 2, 3], e: [0, -1, -1], flags: 0, ..Default::default() }];
        let grid = Grid { divisor: 1, cell: [1000.0, 1000.0], min: [0.0, 0.0, z0], max: [1000.0, 1000.0, z0 + 100.0], cells: vec![vec![0, 1]] };
        NavMesh { form, world: 0x3C, verts, tris, grid, ..Default::default() }
    }

    #[test]
    fn r632_a_body_with_no_collision_walks_on_the_navmesh_slope() {
        let mut w = NavGround::new(Box::new(Open), NavSet::new(vec![slope(1, 0.0)]), 0x3C);
        let mut p = Vec3::new(100.0, 500.0, 300.0); // adopted 290 over the slope
        for _ in 0..500 {
            let (n, v, g) = w.move_character(1, p, Vec3::new(100.0, 0.0, 0.0), true, 1.0 / 60.0);
            assert!(g && v.z == 0.0);
            p = n;
            assert!((p.z - p.x / 10.0).abs() < 0.01, "on the slope at every step: {p:?}");
        }
        assert!(p.x > 900.0, "walked: {p:?}");
        // off the navmesh: the inner world's answer (the Open world keeps the height)
        let (n, _, _) = w.move_character(1, Vec3::new(2000.0, 500.0, 7.0), Vec3::new(60.0, 0.0, 0.0), true, 1.0);
        assert_eq!(n, Vec3::new(2060.0, 500.0, 7.0));
        let mut open = Open;
        assert_eq!(open.identity(), 0);
        assert_ne!(w.identity(), 0, "a world with this ground is not the Open world");
    }

    #[test]
    fn r632_two_levels_the_nearer_one_is_the_ground() {
        // a road at z 0 and a bridge 400 over it: a body on the bridge stays on it, one on the road stays there
        let w = NavGround::new(Box::new(Open), NavSet::new(vec![slope(1, 0.0), slope(2, 400.0)]), 0);
        assert_eq!(w.height(Vec3::new(0.0, 500.0, 380.0)), Some(400.0));
        assert_eq!(w.height(Vec3::new(0.0, 500.0, 20.0)), Some(0.0));
        assert_eq!(w.height(Vec3::new(-5.0, 500.0, 20.0)), None);
        assert_eq!(w.ground_within(Vec3::new(500.0, 500.0, 60.0), 100.0), Some(true));
        assert_eq!(w.ground_within(Vec3::new(500.0, 500.0, 600.0), 100.0), None, "none near: the Open world's answer");
        // another worldspace's mesh at the same place is not this one's ground
        let other = NavGround::new(Box::new(Open), NavSet::new(vec![slope(1, 0.0)]), 0x1A26F);
        assert_eq!(other.height(Vec3::new(500.0, 500.0, 50.0)), None);
    }

    /// (r968) An inner world of the cells left of x 100 only: it holds a body outside them where it is, as a `CellWorld`'s extent does.
    struct Held;
    impl World for Held {
        fn identity(&self) -> u64 {
            7
        }
        fn sync(&mut self, _: &State) {}
        fn move_character(&mut self, _: EntityId, pos: Vec3, _: Vec3, _: bool, _: f32) -> (Vec3, Vec3, bool) {
            (pos, Vec3::ZERO, true)
        }
        fn line_of_sight(&mut self, _: Vec3, _: Vec3) -> bool {
            true
        }
        fn covers(&self, p: Vec3) -> bool {
            p.x < 100.0
        }
        fn floor_under(&self, _: Vec3, _: f32, _: f32) -> Option<f32> {
            Some(3.0)
        }
    }

    #[test]
    fn r968_outside_the_inner_worlds_cells_the_navmesh_alone_carries_the_body() {
        let mut w = NavGround::new(Box::new(Held), NavSet::new(vec![slope(1, 0.0)]), 0);
        let v = Vec3::new(100.0, 0.0, 0.0);
        let (n, _, g) = w.move_character(1, Vec3::new(300.0, 500.0, 30.0), v, true, 1.0);
        assert!(g && n.x == 400.0 && (n.z - 40.0).abs() < 0.01, "outside: along the navmesh: {n:?}");
        let (n, _, g) = w.move_character(1, Vec3::new(50.0, 500.0, 5.0), v, true, 1.0);
        assert!(g && n.x == 150.0 && (n.z - 15.0).abs() < 0.01, "over the border: {n:?}");
        let (n, _, _) = w.move_character(1, Vec3::new(20.0, 500.0, 2.0), Vec3::new(10.0, 0.0, 0.0), true, 1.0);
        assert_eq!(n.x, 20.0, "inside: the inner world's answer");
        assert_eq!(w.floor_under(Vec3::ZERO, 60.0, 200.0), Some(3.0), "the collision's floor, never the navmesh's");
    }
}
