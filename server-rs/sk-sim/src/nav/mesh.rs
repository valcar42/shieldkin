//! Navmesh data as SkyrimVR.exe 1.4.15 holds it in memory (`BSNavmesh`): vertices, 16-byte triangles, edge links to other
//! navmeshes, door triangles and the spatial grid. The layout is the NVNM subrecord's (docs/re/AI.md 7.2); this file is
//! the sim's copy, loaded from the `.sknav` cache the exporter writes (tools/re/navmesh_export.py, never committed).
//!
//! Triangle flag bits (the engine reads flags and cover as one u32 at triangle +0xC): bits 0..2 = edge k is a link to
//! another navmesh (the edge value then indexes `links`); bit 4 (0x10), bit 5 (0x20: never a start or goal triangle),
//! bit 6 (0x40: "preferred" pathing triangle), bit 9 (0x200: water in the cost table), bit 12 (0x1000: door-gated).
use std::collections::BTreeMap;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Tri {
    pub v: [u16; 3],
    /// Neighbour across v0-v1, v1-v2, v2-v0: a triangle index, a link index when the flag bit is set, -1 for none.
    pub e: [i16; 3],
    pub flags: u16,
    pub cover: u16,
}

impl Tri {
    /// The u32 the engine's filters read at triangle +0xC.
    pub fn bits(&self) -> u32 {
        self.flags as u32 | (self.cover as u32) << 16
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct EdgeLink {
    /// Link type: the engine blocks every type but 0 and 2 (`FUN_141148490`).
    pub kind: u32,
    /// The other navmesh's form id (0: none).
    pub mesh: u32,
    pub tri: u16,
    pub edge: u8,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct DoorTri {
    pub tri: u16,
    pub crc: u32,
    pub door: u32,
}

/// The triangle lookup grid (`FUN_1411270c0`): `divisor` x `divisor` cells over the mesh's x/y box, each a list of
/// triangle indices in file order (the order matters: the first triangle within 40 units of the point wins).
#[derive(Clone, Debug, Default)]
pub struct Grid {
    pub divisor: u32,
    pub cell: [f32; 2],
    pub min: [f32; 3],
    pub max: [f32; 3],
    pub cells: Vec<Vec<u16>>,
}

#[derive(Clone, Debug, Default)]
pub struct NavMesh {
    pub form: u32,
    /// 0 for an interior; otherwise the worldspace.
    pub world: u32,
    /// Interior: the cell.
    pub cell: u32,
    /// Exterior: the cell grid (x, y).
    pub grid_xy: (i16, i16),
    pub verts: Vec<[f32; 3]>,
    pub tris: Vec<Tri>,
    pub links: Vec<EdgeLink>,
    pub doors: Vec<DoorTri>,
    pub grid: Grid,
}

impl NavMesh {
    /// (v0 + v1 + v2) * 0.333333f, per component, summed in that order (0x141148740, constant at 0x1415DE734).
    pub fn centroid(&self, t: u16) -> [f32; 3] {
        let tr = &self.tris[t as usize];
        let (a, b, c) = (self.verts[tr.v[0] as usize], self.verts[tr.v[1] as usize], self.verts[tr.v[2] as usize]);
        const K: f32 = 0.333_333; // 0x3EAAAA9F
        [(a[0] + b[0] + c[0]) * K, (a[1] + b[1] + c[1]) * K, (a[2] + b[2] + c[2]) * K]
    }
}

/// Every loaded navmesh, ordered by form id.
#[derive(Clone, Debug, Default)]
pub struct NavSet {
    pub meshes: Vec<std::sync::Arc<NavMesh>>,
    by_form: BTreeMap<u32, usize>,
}

impl NavSet {
    pub fn new(meshes: Vec<NavMesh>) -> NavSet {
        Self::from_arcs(meshes.into_iter().map(std::sync::Arc::new).collect())
    }
    /// A set over shared meshes (the streaming store hands the same parsed mesh to every set that needs it).
    pub fn from_arcs(mut meshes: Vec<std::sync::Arc<NavMesh>>) -> NavSet {
        meshes.sort_by_key(|m| m.form);
        let by_form = meshes.iter().enumerate().map(|(i, m)| (m.form, i)).collect();
        NavSet { meshes, by_form }
    }
    pub fn index(&self, form: u32) -> Option<usize> {
        self.by_form.get(&form).copied()
    }
    pub fn get(&self, form: u32) -> Option<&NavMesh> {
        self.index(form).map(|i| &*self.meshes[i])
    }
    /// The triangle across edge `k` of triangle `t` of mesh `mi`: `FUN_1411295f0`. `Some((mesh index, triangle))`.
    /// The engine does not bounds-check an inner edge; a bad index is corrupt data and reads as no edge here.
    pub fn neighbour(&self, mi: usize, t: u16, k: usize) -> Option<(usize, u16)> {
        let m = &self.meshes[mi];
        let tri = m.tris.get(t as usize)?;
        let e = tri.e[k];
        if e == -1 {
            return None;
        }
        if tri.flags >> k & 1 != 0 {
            let link = m.links.get(e as usize)?;
            if link.mesh == 0 {
                return None;
            }
            let ni = self.index(link.mesh)?;
            return ((link.tri as usize) < self.meshes[ni].tris.len()).then_some((ni, link.tri));
        }
        ((e as usize) < m.tris.len()).then_some((mi, e as u16))
    }
    /// Meshes of an interior cell, by index, ascending.
    pub fn of_cell(&self, cell: u32) -> Vec<usize> {
        self.meshes.iter().enumerate().filter(|(_, m)| m.world == 0 && m.cell == cell).map(|(i, _)| i).collect()
    }
    /// Meshes of an exterior cell grid, by index, ascending.
    pub fn of_grid(&self, world: u32, gx: i16, gy: i16) -> Vec<usize> {
        self.meshes.iter().enumerate().filter(|(_, m)| m.world == world && m.grid_xy == (gx, gy)).map(|(i, _)| i).collect()
    }
}
