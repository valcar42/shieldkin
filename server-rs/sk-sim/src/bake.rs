//! Baking cells from the player's own game install: the plugins (esm.rs) and archives (bsa.rs) to the same cell files `skcells build` makes from the training
//! catalog (cellbank.rs), byte for byte, so a client's cell has the server's digest. The unit is the catalog's site (an aligned 2 x 2 block of exterior cells, or
//! one interior cell): a cell's references depend on its site's scan range, and the equality with the PC's bank is cell by cell.
use crate::bsa::Archives;
use crate::cellbank::{build_site, CellData, CellKey, SiteSource};
use crate::colimport::Placement;
use crate::esm::{enabled_mask, land_tris, EsmSet, Scene, SiteDef};
use crate::npz::CellCollision;
use std::collections::BTreeMap;
use std::path::Path;
use std::sync::Arc;

/// An installed game: plugins indexed once, archives opened once.
pub struct Install {
    pub esm: EsmSet,
    pub archives: Arc<Archives>,
}

impl Install {
    /// `cache`: where the plugin indexes are kept between runs (None: built every time).
    pub fn open(data: &Path, cache: Option<&Path>) -> Result<Install, String> {
        let esm = EsmSet::open(data, cache)?;
        let archives = Arc::new(Archives::open(data));
        let a = archives.clone();
        // models come from the archives from now on (the first Install wins)
        let _ = crate::colimport::MODEL_SOURCE.set(Box::new(move |p| a.read(p)));
        Ok(Install { esm, archives })
    }
}

/// The site a cell belongs to (tools/train/sites.py `site_for`): its aligned 2 x 2 block, or the interior cell itself.
pub fn site_of(k: &CellKey) -> SiteDef {
    if k.is_interior() {
        return SiteDef { world: 0, cells: Some(vec![k.x as u32]), bounds: [0.0; 4], margin: 800.0 };
    }
    let (gx0, gy0) = (k.x - k.x.rem_euclid(2), k.y - k.y.rem_euclid(2));
    let c = 4096.0;
    SiteDef { world: k.world, cells: None, bounds: [gx0 as f64 * c, gy0 as f64 * c, (gx0 + 2) as f64 * c, (gy0 + 2) as f64 * c], margin: 800.0 }
}

fn placements(scene: &Scene) -> (Vec<Placement>, BTreeMap<u32, (bool, u32)>, BTreeMap<u32, i32>) {
    let on = enabled_mask(&scene.refs);
    let unknown = crate::esm::Base { kind: "?".into(), ..Default::default() };
    let mut out = Vec::with_capacity(scene.refs.len());
    let (mut locks, mut door_refs) = (BTreeMap::new(), BTreeMap::new());
    for (i, r) in scene.refs.iter().enumerate() {
        let b = scene.bases.get(&r.base).unwrap_or(&unknown);
        out.push(Placement {
            form: r.form,
            model: b.model.clone(),
            pos: r.pos,
            rot: r.rot,
            scale: r.scale,
            base_type: b.kind.clone(),
            kind: r.kind.clone(),
            edid: b.edid.clone(),
            primitive: r.primitive.map(|(bounds, ty)| (ty as i64, bounds)),
            on: if on[i] { 7 } else { 0 },
            persistent: r.persistent,
        });
        if b.kind == "DOOR" {
            locks.insert(r.form, (r.lock.is_some(), r.lock.map_or(0, |l| l.1)));
            if r.kind == "REFR" && !r.teleport {
                door_refs.insert(r.form, i as i32);
            }
        }
    }
    (out, locks, door_refs)
}

/// Bake every cell of the site containing `key` (the cell itself is among them when the game has it). `models` is shared across calls.
pub fn bake_site(inst: &Install, def: &SiteDef, models: &mut BTreeMap<String, Option<Vec<crate::nif::Part>>>) -> BTreeMap<CellKey, CellData> {
    let scene = inst.esm.scene(def);
    let (refs, locks, door_refs) = placements(&scene);
    if let Ok(path) = std::env::var("SK_DUMP_REFS") {
        let text: String = scene.refs.iter().map(|r| format!("{:08X} {} {}\n", r.form, r.kind, r.base)).collect();
        let _ = std::fs::write(path, text);
    }
    let tris = land_tris(&scene.land);
    let mut col = CellCollision::default();
    col.layer = vec![13; tris.len()];
    col.refidx = vec![-1; tris.len()];
    col.material = vec![0; tris.len()];
    col.tris = tris;
    col.door_refs = door_refs;
    let interior = def.cells.as_ref().map(|c| c[0]);
    let world = def.world;
    let (gx0, gy0) = ((def.bounds[0] / 4096.0).round() as i32, (def.bounds[1] / 4096.0).round() as i32);
    let pred: Box<dyn Fn(&CellKey) -> bool> = match interior {
        Some(c) => Box::new(move |k: &CellKey| *k == CellKey::interior(c)),
        None => Box::new(move |k: &CellKey| k.world == world && (gx0..gx0 + 2).contains(&k.x) && (gy0..gy0 + 2).contains(&k.y)),
    };
    let dirs = crate::colimport::mesh_dirs();
    build_site(&SiteSource { refs: &refs, col: &col, cells: &*pred, world, interior, locks: &locks }, &dirs, models)
}

/// The cells a site covers, whether or not the game has collision for them.
pub fn site_cells(def: &SiteDef) -> Vec<CellKey> {
    match &def.cells {
        Some(c) => c.iter().map(|&c| CellKey::interior(c)).collect(),
        None => {
            let (gx0, gy0) = ((def.bounds[0] / 4096.0).round() as i32, (def.bounds[1] / 4096.0).round() as i32);
            (0..2).flat_map(|dx| (0..2).map(move |dy| CellKey::exterior(def.world, gx0 + dx, gy0 + dy))).collect()
        }
    }
}
