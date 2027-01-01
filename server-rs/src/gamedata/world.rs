//! The world data the server's Papyrus runtime needs (port of tools/re/world_export.py -> world.txt;
//! byte-identical output). Line formats are documented in the Python reference.

use super::esm::{bind_value, f32_at, i16_at, i32_at, latin1, subrecords, u16_at, u32_at, vmad_scripts, zstring, OMap, Plugin, Script, VReader};
use super::pyfmt;
use std::fmt::Write;
use std::path::Path;

const KEYWORDED: [&[u8; 4]; 23] = [
    b"NPC_", b"ARMO", b"WEAP", b"LCTN", b"ACTI", b"MISC", b"BOOK", b"ALCH", b"INGR", b"KEYM", b"FURN", b"FLOR", b"CONT", b"DOOR", b"RACE",
    b"SPEL", b"MGEF", b"ENCH", b"AMMO", b"SCRL", b"SLGM", b"TREE", b"LIGH",
];

/// Where an item's gold value sits: (subrecord, byte offset).
fn value_at(typ: &[u8; 4]) -> Option<(&'static [u8; 4], usize)> {
    Some(match typ {
        b"WEAP" | b"ARMO" | b"MISC" | b"KEYM" | b"SLGM" | b"SCRL" => (b"DATA", 0),
        b"BOOK" => (b"DATA", 8),
        b"AMMO" => (b"DATA", 12),
        b"ALCH" | b"INGR" => (b"ENIT", 0),
        _ => return None,
    })
}

struct Npc {
    level: i16,
    race: u32,
    crime: u32,
    flags: u32,
    voice: u32,
    template: u32,
    template_flags: u16,
}

#[derive(Default)]
pub struct World {
    order: Vec<String>,
    types: OMap<u32, String>,
    refs: OMap<u32, (u32, u32, Vec<(u32, u32)>, [f32; 6])>,
    /// a reference's activate parents (XAPR): activating one activates it (a lever's gates); world.txt's XA lines
    act_parents: OMap<u32, Vec<u32>>,
    cells: OMap<u32, (u32, u32, u8, Option<(i32, i32)>)>,
    locs: OMap<u32, u32>,
    reftypes: OMap<u32, Vec<u32>>,
    factions: OMap<u32, Vec<(u32, i8)>>,
    keywords: OMap<u32, Vec<u32>>,
    npcs: OMap<u32, Npc>,
    races: OMap<u32, u32>,
    rels: OMap<u32, (u32, u32, i32, u32)>,
    assocs: OMap<u32, (u32, String)>,
    frels: OMap<u32, Vec<(u32, u32)>>,
    values: OMap<u32, i32>,
    spells: OMap<u32, Vec<u32>>,
    scenes: OMap<u32, u32>,
    owners: OMap<u32, u32>,
    lists: OMap<u32, Vec<u32>>,
    globs: OMap<u32, f32>,
    scripts: OMap<u32, Vec<Script>>,
}

impl World {
    pub fn extract(data_dir: &Path, order: &[String]) -> Result<World, String> {
        let mut w = World { order: order.to_vec(), ..Default::default() };
        for name in order {
            let path = data_dir.join(name);
            if !path.exists() {
                continue;
            }
            let pl = Plugin::open(&path, order).map_err(|e| format!("{name}: {e}"))?;
            pl.walk(&mut |r| w.record(&pl, &r.typ, r.fid, &r.data, r.cell, r.world))?;
        }
        Ok(w)
    }

    fn record(&mut self, pl: &Plugin, typ: &[u8; 4], fid: u32, data: &[u8], cell: u32, world: u32) {
        let rid = |d: &[u8], o: usize| pl.runtime_id(u32_at(d, o));
        let form = pl.runtime_id(fid);
        let subs = subrecords(data);
        self.types.insert(form, latin1(typ));
        if !matches!(typ, b"QUST" | b"INFO" | b"SCEN" | b"PACK" | b"PERK") {
            // those carry fragments (quest catalogue)
            if let Some((_, d)) = subs.iter().find(|(st, _)| st == b"VMAD") {
                let mut r = VReader::new(d);
                if let Ok(scripts) = (|| {
                    let (version, fmt) = (r.i16()?, r.i16()?);
                    vmad_scripts(&mut r, pl, version, fmt)
                })() {
                    self.scripts.insert(form, scripts);
                }
            }
        }
        match typ {
            b"REFR" | b"ACHR" => {
                let (mut base, mut links, mut pos, mut parents) = (0, Vec::new(), [0.0f32; 6], Vec::new());
                for (st, d) in &subs {
                    match st {
                        b"NAME" => base = rid(d, 0),
                        b"XAPR" if d.len() >= 4 => parents.push(rid(d, 0)),
                        b"LNKR" if d.len() >= 8 => links.push((rid(d, 0), rid(d, 4))),
                        b"DATA" if d.len() >= 24 => {
                            for (k, p) in pos.iter_mut().enumerate() {
                                *p = f32_at(d, k * 4);
                            }
                        }
                        b"XLRT" => self.reftypes.insert(form, (0..d.len().saturating_sub(3)).step_by(4).map(|k| rid(d, k)).collect()),
                        b"XOWN" => self.owners.insert(form, rid(d, 0)),
                        _ => {}
                    }
                }
                self.refs.insert(form, (base, cell, links, pos));
                self.act_parents.insert(form, parents); // (the last record wins, as with the reference itself)
            }
            b"CELL" => {
                let (mut loc, mut interior, mut grid) = (0, 0u8, None);
                for (st, d) in &subs {
                    match st {
                        b"XLCN" => loc = rid(d, 0),
                        b"DATA" if !d.is_empty() => interior = d[0] & 1,
                        b"XCLC" if d.len() >= 8 => grid = Some((i32_at(d, 0), i32_at(d, 4))),
                        b"XOWN" => self.owners.insert(form, rid(d, 0)),
                        _ => {}
                    }
                }
                self.cells.insert(form, (loc, world, interior, grid));
            }
            b"LCTN" => {
                for (st, d) in &subs {
                    if st == b"PNAM" {
                        self.locs.insert(form, rid(d, 0));
                    }
                }
            }
            b"FLST" => self.lists.insert(form, subs.iter().filter(|(st, _)| st == b"LNAM").map(|(_, d)| rid(d, 0)).collect()),
            b"GLOB" => {
                for (st, d) in &subs {
                    if st == b"FLTV" {
                        self.globs.insert(form, f32_at(d, 0));
                    }
                }
            }
            b"SCEN" => {
                for (st, d) in &subs {
                    if st == b"PNAM" {
                        self.scenes.insert(form, rid(d, 0));
                    }
                }
            }
            b"RELA" => {
                // DATA: npc, npc, rank (u16: 0 lover .. 8 archnemesis), unknown, flags, association
                for (st, d) in &subs {
                    if st == b"DATA" && d.len() >= 16 {
                        self.rels.insert(form, (rid(d, 0), rid(d, 4), 4 - u16_at(d, 8) as i32, rid(d, 12)));
                    }
                }
            }
            b"ASTP" => {
                let (mut edid, mut flags) = ("-".to_string(), 0);
                for (st, d) in &subs {
                    match st {
                        b"EDID" => {
                            let e = zstring(d);
                            edid = if e.is_empty() { "-".into() } else { e };
                        }
                        b"DATA" if d.len() >= 4 => flags = u32_at(d, 0),
                        _ => {}
                    }
                }
                self.assocs.insert(form, (flags, edid));
            }
            b"FACT" => {
                // XNAM: other faction, modifier, group combat reaction
                let xs: Vec<(u32, u32)> = subs.iter().filter(|(st, d)| st == b"XNAM" && d.len() >= 12).map(|(_, d)| (rid(d, 0), u32_at(d, 8))).collect();
                if !xs.is_empty() {
                    self.frels.insert(form, xs);
                }
            }
            _ => {}
        }
        if let Some((sub, at)) = value_at(typ) {
            if let Some((_, d)) = subs.iter().find(|(st, d)| st == sub && d.len() >= at + 4) {
                self.values.insert(form, i32_at(d, at));
            }
        }
        if KEYWORDED.contains(&typ) {
            let mut kws = Vec::new();
            let mut npc = Npc { level: 0, race: 0, crime: 0, flags: 0, voice: 0, template: 0, template_flags: 0 };
            let is_npc = typ == b"NPC_";
            for (st, d) in &subs {
                match st {
                    b"KWDA" => kws = (0..d.len().saturating_sub(3)).step_by(4).map(|k| rid(d, k)).collect(),
                    b"ACBS" if is_npc && d.len() >= 10 => {
                        npc.flags = u32_at(d, 0);
                        npc.level = i16_at(d, 8);
                        if d.len() >= 20 {
                            npc.template_flags = u16_at(d, 18);
                        }
                    }
                    b"RNAM" if is_npc => npc.race = rid(d, 0),
                    b"CRIF" if is_npc => npc.crime = rid(d, 0),
                    b"VTCK" if is_npc => npc.voice = rid(d, 0),
                    b"TPLT" if is_npc => npc.template = rid(d, 0),
                    // (appends across plugins, like the reference's setdefault(...).append)
                    b"SPLO" if is_npc => self.spells.entry_or(form, Vec::new).push(rid(d, 0)),
                    b"SNAM" if is_npc && d.len() >= 5 => self.factions.entry_or(form, Vec::new).push((rid(d, 0), d[4] as i8)),
                    b"DATA" if typ == b"RACE" && d.len() >= 36 => self.races.insert(form, u32_at(d, 32)), // skill boosts, heights, weights, then flags
                    _ => {}
                }
            }
            if !kws.is_empty() {
                self.keywords.insert(form, kws);
            }
            if is_npc {
                self.npcs.insert(form, npc);
            }
        }
    }

    pub fn summary(&self) -> String {
        format!(
            "{} forms, {} placed refs, {} cells, {} keyworded forms, {} NPCs, {} form lists, {} globals, {} scripted forms, {} relationships, {} factions with relations",
            self.types.len(),
            self.refs.len(),
            self.cells.len(),
            self.keywords.len(),
            self.npcs.len(),
            self.lists.len(),
            self.globs.len(),
            self.scripts.len(),
            self.rels.len(),
            self.frels.len()
        )
    }

    /// world.txt, in the reference's line order.
    pub fn text(&self) -> String {
        let h = |v: u32| format!("{v:08X}");
        let hs = |v: &[u32]| v.iter().map(|x| h(*x)).collect::<Vec<_>>().join(",");
        let mut s = String::new();
        for (i, name) in self.order.iter().enumerate() {
            let _ = writeln!(s, "O {i} {name}");
        }
        for (form, t) in self.types.iter() {
            let _ = writeln!(s, "T {} {t}", h(*form));
        }
        for (r, (base, cell, links, pos)) in self.refs.iter() {
            let nums: Vec<String> = pos.iter().enumerate().map(|(k, v)| pyfmt::fixed(*v as f64, if k < 3 { 1 } else { 4 })).collect();
            let linked: String = links.iter().map(|(k, t)| format!(" {}:{}", h(*k), h(*t))).collect();
            let _ = writeln!(s, "R {} {} {} {}{linked}", h(*r), h(*base), h(*cell), nums.join(" "));
        }
        for (c, (loc, world, interior, grid)) in self.cells.iter() {
            let (gx, gy) = grid.unwrap_or((0, 0));
            let _ = writeln!(s, "C {} {} {} {interior} {gx} {gy} {}", h(*c), h(*loc), h(*world), (*interior == 0 && grid.is_none()) as u8);
        }
        for (l, p) in self.locs.iter() {
            let _ = writeln!(s, "L {} {}", h(*l), h(*p));
        }
        let mut xa: Vec<&(u32, Vec<u32>)> = self.act_parents.iter().filter(|(_, ps)| !ps.is_empty()).collect();
        xa.sort_by_key(|(r, _)| *r);
        for (r, ps) in xa {
            for p in ps {
                let _ = writeln!(s, "XA {} {}", h(*r), h(*p));
            }
        }
        for (r, rts) in self.reftypes.iter() {
            let _ = writeln!(s, "RT {} {}", h(*r), hs(rts));
        }
        for (n, fs) in self.factions.iter() {
            let _ = writeln!(s, "NF {} {}", h(*n), fs.iter().map(|(f, r)| format!("{}:{r}", h(*f))).collect::<Vec<_>>().join(","));
        }
        for (f, kws) in self.keywords.iter() {
            let _ = writeln!(s, "K {} {}", h(*f), hs(kws));
        }
        for (n, x) in self.npcs.iter() {
            let _ = writeln!(s, "N {} {} {} {} {} {} {} {}", h(*n), x.level, h(x.race), h(x.crime), x.flags, h(x.voice), h(x.template), x.template_flags);
        }
        for (r, flags) in self.races.iter() {
            let _ = writeln!(s, "RC {} {flags}", h(*r));
        }
        for (a, b, rank, assoc) in self.rels.values() {
            let _ = writeln!(s, "RL {} {} {rank} {}", h(*a), h(*b), h(*assoc));
        }
        for (a, (flags, edid)) in self.assocs.iter() {
            let _ = writeln!(s, "AT {} {flags} {edid}", h(*a));
        }
        for (f, xs) in self.frels.iter() {
            let _ = writeln!(s, "FR {} {}", h(*f), xs.iter().map(|(o, r)| format!("{}:{r}", h(*o))).collect::<Vec<_>>().join(","));
        }
        for (f, v) in self.values.iter() {
            let _ = writeln!(s, "V {} {v}", h(*f));
        }
        for (n, sp) in self.spells.iter() {
            let _ = writeln!(s, "SP {} {}", h(*n), hs(sp));
        }
        for (sc, q) in self.scenes.iter() {
            let _ = writeln!(s, "SQ {} {}", h(*sc), h(*q));
        }
        for (f, o) in self.owners.iter() {
            let _ = writeln!(s, "OW {} {}", h(*f), h(*o));
        }
        for (l, forms) in self.lists.iter() {
            let _ = writeln!(s, "F {} {}", h(*l), hs(forms));
        }
        for (g, v) in self.globs.iter() {
            let _ = writeln!(s, "G {} {}", h(*g), pyfmt::repr(*v as f64));
        }
        for (f, scs) in self.scripts.iter() {
            for sc in scs {
                let _ = writeln!(s, "S {} {}", h(*f), sc.name);
                for (name, p) in &sc.props {
                    let _ = writeln!(s, "P {} {} {name} {}", h(*f), sc.name, bind_value(p));
                }
            }
        }
        s
    }
}
