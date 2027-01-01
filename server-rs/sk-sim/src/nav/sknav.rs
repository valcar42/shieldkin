//! The `.sknav` cache (SKNAV1), written by tools/re/navmesh_export.py from the operator's own game files (never
//! committed): navmeshes, the NAVI infos (high-level graph), the load doors. Layout: that script's docstring.
use super::mesh::*;
use std::collections::BTreeMap;
use std::path::PathBuf;

#[derive(Clone, Debug, Default)]
pub struct Info {
    pub form: u32,
    pub flags: u32,
    pub centre: [f32; 3],
    pub discount: f32,
    pub world: u32,
    pub cell: u32,
    pub grid: (i16, i16),
    /// neighbour infos, cost factor 3.0 (first) and 1.0 (second)
    pub a: Vec<u32>,
    pub b: Vec<u32>,
    pub doors: Vec<u32>,
}

#[derive(Clone, Debug, Default)]
pub struct LoadDoor {
    pub door: u32,
    pub dest: u32,
    pub cell: u32,
    pub dest_cell: u32,
    pub pos: [f32; 3],
    pub dest_pos: [f32; 3],
    pub dest_rot_z: f32,
    pub flags: u32,
}

#[derive(Clone, Debug, Default)]
pub struct NavData {
    pub set: NavSet,
    pub infos: BTreeMap<u32, Info>,
    pub doors: BTreeMap<u32, LoadDoor>,
    /// worldspace -> its persistent cell (the `cell` of its exterior load doors; Tamriel 0x3C -> 0xD74). Empty in files made before the table.
    pub worlds: BTreeMap<u32, u32>,
}

pub(crate) struct R<'a> {
    pub(crate) b: &'a [u8],
    pub(crate) o: usize,
}
impl<'a> R<'a> {
    fn u32(&mut self) -> Result<u32, String> {
        let v = self.b.get(self.o..self.o + 4).ok_or("truncated")?;
        self.o += 4;
        Ok(u32::from_le_bytes(v.try_into().unwrap()))
    }
    fn u16(&mut self) -> Result<u16, String> {
        let v = self.b.get(self.o..self.o + 2).ok_or("truncated")?;
        self.o += 2;
        Ok(u16::from_le_bytes(v.try_into().unwrap()))
    }
    fn f32(&mut self) -> Result<f32, String> {
        Ok(f32::from_bits(self.u32()?))
    }
    fn skip(&mut self, n: usize) {
        self.o += n;
    }
    fn pad4(&mut self, bytes: usize) {
        self.o += (4 - bytes % 4) % 4;
    }
}

pub fn parse(b: &[u8]) -> Result<NavData, String> {
    if b.get(..8) != Some(b"SKNAV1\0\0") {
        return Err("not SKNAV1".into());
    }
    let mut r = R { b, o: 8 };
    let (nm, ni, nd) = (r.u32()?, r.u32()?, r.u32()?);
    r.u32()?;
    let mut meshes = Vec::with_capacity(nm as usize);
    for _ in 0..nm {
        meshes.push(parse_mesh(&mut r)?);
    }
    let (infos, doors) = parse_tail(&mut r, ni, nd)?;
    let worlds = parse_worlds(&mut r);
    Ok(NavData { set: NavSet::new(meshes), infos, doors, worlds })
}

/// One mesh record at the reader's position (its layout: tools/re/navmesh_export.py).
pub(crate) fn parse_mesh(r: &mut R) -> Result<NavMesh, String> {
    let b = r.b;
        let form = r.u32()?;
        let world = r.u32()?;
        let cell = r.u32()?;
        let gx = r.u16()? as i16;
        let gy = r.u16()? as i16;
        let (nv, nt, nl, ndt, nc, ncm, nw) = (r.u32()?, r.u32()?, r.u32()?, r.u32()?, r.u32()?, r.u32()?, r.u32()?);
        if ncm != 0 || nw != 0 {
            return Err("cover map / waypoints are not part of SKNAV1 v12".into());
        }
        let mut m = NavMesh { form, world, cell, grid_xy: (gx, gy), ..Default::default() };
        for _ in 0..nv {
            m.verts.push([r.f32()?, r.f32()?, r.f32()?]);
        }
        for _ in 0..nt {
            let v = [r.u16()?, r.u16()?, r.u16()?];
            let e = [r.u16()? as i16, r.u16()? as i16, r.u16()? as i16];
            m.tris.push(Tri { v, e, flags: r.u16()?, cover: r.u16()? });
        }
        for _ in 0..nl {
            let kind = r.u32()?;
            let mesh = r.u32()?;
            let tri = r.u16()?;
            let edge = *b.get(r.o).ok_or("truncated")?;
            r.skip(2);
            m.links.push(EdgeLink { kind, mesh, tri, edge });
        }
        for _ in 0..ndt {
            let tri = r.u16()?;
            r.u16()?;
            m.doors.push(DoorTri { tri, crc: r.u32()?, door: r.u32()? });
        }
        r.skip(2 * nc as usize);
        r.pad4(2 * nc as usize);
        let divisor = r.u32()?;
        let cell_sz = [r.f32()?, r.f32()?];
        let min = [r.f32()?, r.f32()?, r.f32()?];
        let max = [r.f32()?, r.f32()?, r.f32()?];
        let mut cells = Vec::with_capacity((divisor * divisor) as usize);
        for _ in 0..divisor * divisor {
            let k = r.u32()?;
            let mut c = Vec::with_capacity(k as usize);
            for _ in 0..k {
                c.push(r.u16()?);
            }
            r.pad4(2 * k as usize);
            cells.push(c);
        }
        m.grid = Grid { divisor, cell: cell_sz, min, max, cells };
    Ok(m)
}

/// The infos and the load doors (after the last mesh).
pub(crate) fn parse_tail(r: &mut R, ni: u32, nd: u32) -> Result<(BTreeMap<u32, Info>, BTreeMap<u32, LoadDoor>), String> {
    let mut infos = BTreeMap::new();
    for _ in 0..ni {
        let form = r.u32()?;
        let flags = r.u32()?;
        let centre = [r.f32()?, r.f32()?, r.f32()?];
        let discount = r.f32()?;
        let world = r.u32()?;
        let cell = r.u32()?;
        let gx = r.u16()? as i16;
        let gy = r.u16()? as i16;
        let (na, nb, ndr, has_island, int, inv) = (r.u32()?, r.u32()?, r.u32()?, r.u32()?, r.u32()?, r.u32()?);
        let mut i = Info { form, flags, centre, discount, world, cell, grid: (gx, gy), ..Default::default() };
        for _ in 0..na {
            i.a.push(r.u32()?);
        }
        for _ in 0..nb {
            i.b.push(r.u32()?);
        }
        for _ in 0..ndr {
            i.doors.push(r.u32()?);
        }
        if has_island != 0 {
            r.skip(24);
            r.skip(6 * int as usize);
            r.pad4(6 * int as usize);
            r.skip(12 * inv as usize);
        }
        infos.insert(form, i);
    }
    let mut doors = BTreeMap::new();
    for _ in 0..nd {
        let door = r.u32()?;
        let dest = r.u32()?;
        let cell = r.u32()?;
        let dest_cell = r.u32()?;
        let pos = [r.f32()?, r.f32()?, r.f32()?];
        let dest_pos = [r.f32()?, r.f32()?, r.f32()?];
        let dest_rot_z = r.f32()?;
        let flags = r.u32()?;
        doors.insert(door, LoadDoor { door, dest, cell, dest_cell, pos, dest_pos, dest_rot_z, flags });
    }
    Ok((infos, doors))
}

/// The worldspace -> persistent cell table appended after NVPP (older files end before it): skips NVSI and NVPP first.
pub(crate) fn parse_worlds(r: &mut R) -> BTreeMap<u32, u32> {
    let mut out = BTreeMap::new();
    let mut go = || -> Result<(), String> {
        let k = r.u32()?;
        r.skip(4 * k as usize);
        let k = r.u32()?;
        for _ in 0..k {
            let m = r.u32()?;
            r.skip(4 * m as usize);
        }
        let k = r.u32()?;
        r.skip(8 * k as usize);
        if r.o < r.b.len() {
            let k = r.u32()?;
            for _ in 0..k {
                let (w, c) = (r.u32()?, r.u32()?);
                out.insert(w, c);
            }
        }
        Ok(())
    };
    let _ = go();
    out
}

impl NavData {
    /// The exterior worldspace whose persistent cell is `space` (a load door's `cell`); Tamriel when the file has no world table.
    pub fn world_of(&self, space: u32) -> Option<u32> {
        world_of(&self.worlds, space)
    }
}

/// The worldspace whose persistent cell is `space`: from the table, else Tamriel's built-in pair (0xD74 -> 0x3C).
pub fn world_of(worlds: &BTreeMap<u32, u32>, space: u32) -> Option<u32> {
    worlds.iter().find(|(_, c)| **c == space).map(|(w, _)| *w).or((space == 0xD74).then_some(0x3C))
}

pub fn load(path: &std::path::Path) -> Result<NavData, String> {
    parse(&std::fs::read(path).map_err(|e| e.to_string())?)
}

/// Where the Riverwood cache is on our machines (SK_NAV_CACHE overrides): `~/.cache/sk-allq/nav` on the Mac, `~/sk-allq/nav`
/// on the game PC. None when absent (tests skip).
pub fn find(name: &str) -> Option<PathBuf> {
    let mut dirs: Vec<PathBuf> = Vec::new();
    if let Ok(d) = std::env::var("SK_NAV_CACHE") {
        dirs.push(d.into());
    }
    if let Some(h) = crate::devdirs::home() {
        dirs.push(std::path::Path::new(&h).join(".cache/sk-allq/nav"));
        dirs.push(std::path::Path::new(&h).join("sk-allq/nav"));
    }
    dirs.into_iter().map(|d| d.join(name)).find(|p| p.exists())
}
