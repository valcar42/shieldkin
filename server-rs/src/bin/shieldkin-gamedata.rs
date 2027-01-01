//! shieldkin-gamedata: extracts the server's game data from the operator's own game files
//! (PLAN 6.36). Same outputs as the Python reference tools in tools/re:
//!   shieldkin-gamedata catalog <Data dir> [--plugins a.esm,b.esm | --load-order plugins.txt] [--server quests.txt] [--bindings bindings.txt]
//!   shieldkin-gamedata world   <Data dir> [--plugins ...] --out world.txt
//!   shieldkin-gamedata scripts <Data dir> --out <dir>      (every .pex from the game's archives)
//!   shieldkin-gamedata navmesh <Data dir> --out navmesh.bin [--spread world,cell,x,y,z,count]

use shieldkin_server::gamedata::{self, catalog::Catalog, world::World};
use std::path::PathBuf;

fn usage() -> ! {
    eprintln!("usage: shieldkin-gamedata (catalog|world|scripts) <Data dir> [--plugins a.esm,...] [--server f] [--bindings f] [--out f|dir]");
    std::process::exit(2);
}

fn write(path: &str, text: &str) {
    if let Err(e) = std::fs::write(path, text) {
        eprintln!("{path}: {e}");
        std::process::exit(1);
    }
}

fn main() {
    let args: Vec<String> = std::env::args().collect();
    if args.len() < 3 {
        usage();
    }
    let (cmd, data) = (args[1].as_str(), PathBuf::from(&args[2]));
    let opt = |name: &str| args.iter().position(|a| a == name).and_then(|i| args.get(i + 1)).cloned();
    // --plugins a.esm,b.esp: exactly these (that exist); --load-order plugins.txt: the game's own list;
    // neither: the implicit masters.
    let order: Vec<String> = match (opt("--plugins"), opt("--load-order")) {
        (Some(p), _) => p.split(',').map(String::from).filter(|n| data.join(n).exists()).collect(),
        (None, txt) => {
            let (order, warnings) = gamedata::load_order(&data, txt.as_deref().map(std::path::Path::new)).unwrap_or_else(|e| {
                eprintln!("{e}");
                std::process::exit(1)
            });
            for w in warnings {
                eprintln!("load order: {w}");
            }
            order
        }
    };
    let fail = |e: String| -> ! {
        eprintln!("{e}");
        std::process::exit(1)
    };
    match cmd {
        "catalog" => {
            let c = Catalog::extract(&data, &order).unwrap_or_else(|e| fail(e));
            println!("{}", c.summary());
            if let Some(p) = opt("--server") {
                write(&p, &c.server_text());
            }
            if let Some(p) = opt("--bindings") {
                write(&p, &c.bindings_text());
            }
        }
        "world" => {
            let out = opt("--out").unwrap_or_else(|| usage());
            let w = World::extract(&data, &order).unwrap_or_else(|e| fail(e));
            write(&out, &w.text());
            println!("{} -> {out}", w.summary());
        }
        "scripts" => {
            let out = PathBuf::from(opt("--out").unwrap_or_else(|| usage()));
            let n = gamedata::extract_scripts(&data, &out).unwrap_or_else(|e| fail(e));
            println!("extracted {n} scripts to {}", out.join("scripts").display());
        }
        "record" => {
            // shieldkin-gamedata record <Data dir> <form id hex>: every plugin's version of that record, subrecord by
            // subrecord (type, size, a short hex/text view) - for reading what a scene, package or quest does.
            let want = u32::from_str_radix(args.get(3).map_or("", |s| s.as_str()), 16).unwrap_or_else(|_| usage());
            for name in &order {
                let path = data.join(name);
                let Ok(pl) = gamedata::esm::Plugin::open(&path, &order) else { continue };
                let _ = pl.walk(&mut |r| {
                    if pl.runtime_id(r.fid) != want {
                        return;
                    }
                    println!("== {name}: {} {:08X} (cell {:08X})", String::from_utf8_lossy(&r.typ), want, r.cell);
                    for (t, d) in gamedata::esm::subrecords(&r.data) {
                        if &t == b"CTDA" && d.len() >= 32 {
                            // op (high 3 bits: == != > >= < <=; low bits: flags), value, function, params, run-on, ref
                            let u = |o: usize| u32::from_le_bytes(d[o..o + 4].try_into().unwrap());
                            let ops = ["==", "!=", ">", ">=", "<", "<="];
                            let value = if d[0] & 0x04 != 0 { format!("global {:08X}", u(4)) } else { format!("{}", f32::from_le_bytes(d[4..8].try_into().unwrap())) };
                            println!(
                                "  CTDA  func {} ({:08X}, {:08X}) {} {value}{} run-on {} ref {:08X}",
                                u16::from_le_bytes([d[8], d[9]]), pl.runtime_param(u(12)), pl.runtime_param(u(16)), ops.get((d[0] >> 5) as usize).unwrap_or(&"?"),
                                if d[0] & 0x01 != 0 { " OR" } else { "" }, u(20), u(24)
                            );
                            continue;
                        }
                        let text: String = d.iter().map(|&b| if (0x20..0x7f).contains(&b) { b as char } else { '.' }).collect();
                        let hex: String = d.iter().take(24).map(|b| format!("{b:02X}")).collect::<Vec<_>>().join(" ");
                        println!("  {} {:4}  {hex:<72} {}", String::from_utf8_lossy(&t), d.len(), &text[..text.len().min(120)]);
                    }
                });
            }
        }
        "extract" => {
            // shieldkin-gamedata extract <Data dir> <suffix> --out <dir>: any files from the archives (e.g. .swf)
            let (suffix, out) = (args.get(3).cloned().unwrap_or_else(|| usage()), PathBuf::from(opt("--out").unwrap_or_else(|| usage())));
            let n = gamedata::extract_files(&data, &suffix, &out).unwrap_or_else(|e| fail(e));
            println!("extracted {n} {suffix} files to {}", out.display());
        }
        "navmesh" => {
            let t = std::time::Instant::now();
            let meshes = gamedata::navmesh::extract(&data, &order).unwrap_or_else(|e| fail(e));
            let (tris, links): (usize, usize) = meshes.values().fold((0, 0), |a, m| (a.0 + m.tris.len(), a.1 + m.links.len()));
            println!("{} navmeshes, {tris} triangles, {links} cross-cell links in {:.1} s", meshes.len(), t.elapsed().as_secs_f64());
            let bad = meshes.values().flat_map(|m| &m.links).filter(|(f, t)| meshes.get(f).is_none_or(|o| *t < 0 || *t as usize >= o.tris.len())).count();
            println!("links to a missing navmesh or triangle: {bad}");
            if let Some(p) = opt("--out") {
                let b = gamedata::navmesh::write(&meshes);
                println!("{} MB -> {p}", b.len() / 1_000_000);
                std::fs::write(&p, b).unwrap_or_else(|e| fail(e.to_string()));
            }
            if let Some(sp) = opt("--spread") {
                let v: Vec<&str> = sp.split(',').collect();
                let hex = |s: &str| u32::from_str_radix(s, 16).unwrap_or(0);
                let f = |s: &str| s.parse::<f32>().unwrap_or(0.0);
                let mut nm = gamedata::navmesh::Navmeshes::default();
                for m in meshes.into_values() {
                    nm.add(m);
                }
                let t = std::time::Instant::now();
                match nm.spread(hex(v[0]), hex(v[1]), [f(v[2]), f(v[3]), f(v[4])], v[5].parse().unwrap_or(4), 80.0, 45.0, 20.0, 1.6) {
                    Some(spots) => {
                        println!("spread in {:.1} ms:", t.elapsed().as_secs_f64() * 1000.0);
                        for (k, p) in spots.iter().enumerate() {
                            println!("  player {}: {:.0} {:.0} {:.0}", k + 1, p[0], p[1], p[2]);
                        }
                    }
                    None => println!("no navmesh at that spot"),
                }
            }
        }
        _ => usage(),
    }
}
