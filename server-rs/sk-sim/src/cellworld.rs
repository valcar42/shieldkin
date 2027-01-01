//! A physics world over a set of loaded cells (docs/design/world-stream.md): the cells' colliders in one Rapier statics set, built in a
//! fixed order (cells by key, references by index, memberships ascending) so the same cells give bit-identical worlds on any machine. A hinged
//! door's panels carry `user_data = form` , so `CellWorld::sync` finds them by the door entity's
//! form; everything else carries 0.
use crate::cellbank::CellData;
use crate::colimport::{build, metres, Built as Shape};
use crate::nif::Part;
use crate::phys::{membership, CellWorld, CollisionKey, WorldError};
use rapier3d::prelude::*;
use std::collections::BTreeMap;
use std::sync::Arc;

/// Marks a collider as a placed reference's (the form in the low bits) without making it a door: see `build_cell`.
pub const REACH_MARK: u128 = 1 << 64;

type Group3 = (Vec<Vector>, Vec<[u32; 3]>);
/// a mesh group's triangles in game units with their stairs flags (the character controller's step test, CHARCTL.md)
type StairTris = (Vec<[Vector; 3]>, Vec<bool>);
type Shapes = Vec<(Pose, SharedShape)>;

const FLAGS: TriMeshFlags = TriMeshFlags::from_bits_truncate(TriMeshFlags::MERGE_DUPLICATE_VERTICES.bits() | TriMeshFlags::DELETE_DEGENERATE_TRIANGLES.bits());

fn finish(bits: u32, shape: SharedShape, pose: Pose, ud: u128) -> Collider {
    let ig = InteractionGroups::new(Group::from_bits_truncate(bits), Group::ALL, InteractionTestMode::And);
    ColliderBuilder::new(shape).position(pose).collision_groups(ig).friction(0.7).user_data(ud).build()
}

/// One collider per (reference, membership) in ascending order, `user_data` from `ud_of(ref)`, memberships cut to `mask`.
fn emit(parts: &[(i32, Part)], ud_of: &dyn Fn(i32) -> u128, mask: u32, out: &mut Vec<Collider>, stairs: &mut Vec<Option<Vec<bool>>>, tris: &mut usize) {
    let mut groups: BTreeMap<(i32, u32), (Shapes, Group3, StairTris)> = BTreeMap::new();
    for (r, p) in parts {
        let mem = membership(p.layer).bits() & mask;
        if mem == 0 {
            continue;
        }
        let Some(b) = build(p) else { continue };
        let g = groups.entry((*r, mem)).or_default();
        match b {
            Shape::Shape(s, pose) => g.0.push((pose, s)),
            Shape::Mesh(ts) => {
                let st = crate::phys::STAIRS_MATERIALS.contains(&p.material);
                for t in ts {
                    let base = g.1 .0.len() as u32;
                    g.1 .0.extend(t.iter().map(|&q| metres(q)));
                    g.1 .1.push([base, base + 1, base + 2]);
                    g.2 .0.push(t.map(metres));
                    g.2 .1.push(st);
                }
            }
        }
    }
    for ((r, bits), (mut shapes, (mv, mi), (gt, gs))) in groups {
        let ud = ud_of(r);
        let n = mi.len();
        if !mi.is_empty() {
            if let Ok(tm) = SharedShape::trimesh_with_flags(mv, mi, FLAGS) {
                *tris += n;
                let c = finish(bits, tm, Pose::IDENTITY, ud);
                stairs.push(crate::phys::mesh_stairs_m(&c, &gt, &gs));
                out.push(c);
            }
        }
        match shapes.len() {
            0 => {}
            1 => {
                let (pose, s) = shapes.pop().unwrap();
                stairs.push(None);
                out.push(finish(bits, s, pose, ud));
            }
            _ => {
                stairs.push(None);
                out.push(finish(bits, SharedShape::compound(shapes), Pose::IDENTITY, ud));
            }
        }
    }
}

/// A cell's colliders, built once: the Rapier shapes (and their BVHs) are shared by every world that includes the cell, so a world over a
/// moved window of cells costs only the cells that came in and the broad phase.
struct Built {
    cols: Vec<Collider>,
    /// per collider (same order): which of a mesh's triangles are stairs
    stairs: Vec<Option<Vec<bool>>>,
    tris: usize,
    doors: Vec<(u32, Option<(crate::nif::DoorAnim, [f32; 2])>)>,
}

const BUILT_KEPT: usize = 128;

type BuiltKey = (u64, u8);

fn built_cache() -> &'static std::sync::Mutex<(BTreeMap<BuiltKey, (Arc<Built>, u64)>, u64)> {
    static C: std::sync::OnceLock<std::sync::Mutex<(BTreeMap<BuiltKey, (Arc<Built>, u64)>, u64)>> = std::sync::OnceLock::new();
    C.get_or_init(|| std::sync::Mutex::new((BTreeMap::new(), 0)))
}

fn built(c: &CellData, phase: u8) -> Arc<Built> {
    let id = (c.identity(), phase);
    {
        let mut g = built_cache().lock().unwrap();
        g.1 += 1;
        let t = g.1;
        if let Some(e) = g.0.get_mut(&id) {
            e.1 = t;
            return e.0.clone();
        }
    }
    let b = Arc::new(build_cell(c, phase));
    let mut g = built_cache().lock().unwrap();
    g.1 += 1;
    let t = g.1;
    let kept = g.0.entry(id).or_insert((b, t)).0.clone();
    while g.0.len() > BUILT_KEPT {
        let old = g.0.iter().min_by_key(|(k, v)| (v.1, **k)).map(|(k, _)| *k).unwrap();
        g.0.remove(&old);
    }
    kept
}

/// (r952) Build `c`'s colliders now, on the caller's thread, for the first `from_cells` that asks: that world is then assembly only.
pub fn warm(c: &CellData) {
    built(c, crate::cellbank::PHASE_START);
}

fn build_cell(c: &CellData, phase: u8) -> Built {
    let _w = crate::worklog::span("cell colliders", || format!("{:08X} {} {}", c.key.world, c.key.x, c.key.y)); // (r990: a measure)
    crate::worklog::work(1);
    let mut cols: Vec<Collider> = Vec::new();
    let mut stairs: Vec<Option<Vec<bool>>> = Vec::new();
    let mut tris = 0usize;
    let imp = c.import_phase(phase);
    let door_of: BTreeMap<i32, &crate::cellbank::DoorEntry> = c.doors.iter().map(|d| (d.placed as i32, d)).collect();
    // a hinged door's panels carry its form; every other placed reference's colliders carry `REACH_MARK | form`, which no door pose
    // ever matches (`door_pass` only compares the open doors' forms): the activation reach test measures to a reference's collision
    let ud = |r: i32| door_of.get(&r).map_or_else(|| c.placed.get(r as usize).map_or(0u128, |p| REACH_MARK | p.form as u128), |d| d.form as u128);
    emit(&imp.parts, &ud, u32::MAX, &mut cols, &mut stairs, &mut tris);
    let doors = c.doors.iter().map(|d| (d.form, d.swing.as_ref().map(|s| (s.anim.clone(), s.hinge)))).collect();
    // the landscape: one trimesh per membership
    let mut land: BTreeMap<u32, Group3> = BTreeMap::new();
    for (t, &l) in imp.land.iter().zip(&imp.land_layer) {
        let mem = membership(l).bits();
        if mem == 0 {
            continue;
        }
        let g = land.entry(mem).or_default();
        let base = g.0.len() as u32;
        g.0.extend(t.iter().map(|q| Vector::new(q[0] / crate::phys::UNITS_PER_M, q[1] / crate::phys::UNITS_PER_M, q[2] / crate::phys::UNITS_PER_M)));
        g.1.push([base, base + 1, base + 2]);
    }
    for (bits, (mv, mi)) in land {
        let n = mi.len();
        if let Ok(tm) = SharedShape::trimesh_with_flags(mv, mi, FLAGS) {
            tris += n;
            stairs.push(None);
            cols.push(finish(bits, tm, Pose::IDENTITY, 0));
        }
    }
    Built { cols, stairs, tris, doors }
}

impl CellWorld {
    /// The world of a set of cells (any order: they are sorted by key). Cells that are the same key twice are an error of the caller. No cells, or cells with
    /// no collision, is `WorldError::Empty`.
    pub fn from_cells(cells: &[Arc<CellData>]) -> Result<CellWorld, WorldError> {
        Self::from_cells_phase(cells, crate::cellbank::PHASE_START)
    }

    /// As `from_cells` with the references enabled in `phase` (Helgen after the attack, say). The phase is part of the world's key.
    pub fn from_cells_phase(cells: &[Arc<CellData>], phase: u8) -> Result<CellWorld, WorldError> {
        let _w = crate::worklog::span("world made", || format!("{} cells", cells.len())); // (bosgame tick-cost: a measure)
        crate::worklog::work(1);
        let mut order: Vec<&Arc<CellData>> = cells.iter().collect();
        order.sort_by_key(|c| c.key);
        let mut cols: Vec<Collider> = Vec::new();
        let mut stairs: Vec<Option<Vec<bool>>> = Vec::new();
        let mut tris = 0usize;
        let mut doors: Vec<(u32, Option<(crate::nif::DoorAnim, [f32; 2])>)> = Vec::new();
        let mut id = Vec::<u8>::new();
        for c in order {
            id.extend_from_slice(&c.identity().to_le_bytes());
            let b = built(c, phase);
            id.push(phase);
            cols.extend(b.cols.iter().cloned());
            stairs.extend(b.stairs.iter().cloned());
            tris += b.tris;
            doors.extend(b.doors.iter().cloned());
        }
        doors.sort_by_key(|d| d.0);
        doors.dedup_by_key(|d| d.0);
        let mut w = CellWorld::build_keyed(CollisionKey(xxhash_rust::xxh3::xxh3_64(&id)), cols, tris, &doors, stairs)?;
        // an exterior is bounded to the cells it was built from: the world ends where the collision does
        if cells.iter().all(|c| !c.key.is_interior()) {
            w = w.with_extent(cells.iter().map(|c| (c.key.x, c.key.y)).collect());
        }
        Ok(w)
    }
}
