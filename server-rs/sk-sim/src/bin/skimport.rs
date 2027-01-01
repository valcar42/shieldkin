//! skimport: the importer's cross-machine digests (tools/test/import_cross.sh runs it on the Mac and the game PC and
//! compares): the imported cells' identities and a replay over them, and ragdoll drops, tick by tick.
//!
//!   skimport digest [--trail out.txt]    one line per check (the game-data checks are skipped where it isn't)
//!   skimport bench                       per-tick cost of ragdolls and of the imported inn
use sk_sim::colimport::{import_cell, mesh_dirs, read_refs};
use sk_sim::npz::{find_cell, CellCollision, INN_SITE};
use sk_sim::phys::CellWorld;
use sk_sim::ragdoll::{drop_trail, RagdollDef};
use sk_sim::replay::{replay_with, trail_digest};
use sk_sim::{NoBrain, Vec3};
use std::io::Write;

fn skeleton(race: &str) -> Option<RagdollDef> {
    let rel = format!("actors/{race}/character assets/skeleton.nif");
    let b = mesh_dirs().into_iter().find_map(|d| std::fs::read(d.join(&rel)).ok())?;
    RagdollDef::from_nif(race, &b).ok()
}

fn chain(t: &[u64]) -> u64 {
    let mut b = Vec::with_capacity(t.len() * 8);
    for x in t {
        b.extend_from_slice(&x.to_le_bytes());
    }
    xxhash_rust::xxh3::xxh3_64(&b)
}

const DROPS: [(f32, f32, [f32; 3]); 3] = [(80.0, 0.4, [120.0, 0.0, 0.0]), (150.0, 3.0, [0.0, -200.0, 0.0]), (60.0, 5.0, [-300.0, 100.0, 80.0])];

fn main() {
    let args: Vec<String> = std::env::args().collect();
    let mut trail: Vec<String> = vec![];
    let mut out = vec![];
    match args.get(1).map(String::as_str) {
        Some("digest") => {
            let mut defs = vec![("synthetic".to_string(), RagdollDef::synthetic_human())];
            for race in ["character", "draugr", "troll", "giant", "wolf"] {
                if let Some(d) = skeleton(race) {
                    defs.push((race.to_string(), d));
                }
            }
            for (name, def) in &defs {
                let mut all = vec![];
                for (i, &(h, yaw, v)) in DROPS.iter().enumerate() {
                    let t = drop_trail(def, h, yaw, Vec3::new(v[0], v[1], v[2]), 54 * 8);
                    trail.extend(t.iter().enumerate().map(|(k, d)| format!("ragdoll {name} drop{i} {k} {d:016x}")));
                    all.extend(t);
                }
                out.push(format!("ragdoll {name} bodies={} joints={} def={:016x} trail={:016x} ticks={}", def.bodies.len(), def.joints.len(), def.digest(), chain(&all), all.len()));
            }
            let dirs = mesh_dirs();
            for site in [INN_SITE, "helgen", "x-0000003C--12_-2_-11_1"] {
                let Some(npz) = find_cell(site) else { continue };
                let Ok(text) = std::fs::read_to_string(npz.with_file_name(format!("{site}-refs.json"))) else { continue };
                if dirs.is_empty() {
                    continue;
                }
                let cell = CellCollision::load(&npz).unwrap();
                let imp = import_cell(&read_refs(&text).unwrap(), &dirs, Some(&cell));
                let (mut world, st) = CellWorld::from_import(&imp);
                let mut line = format!("import {site} identity={:016x} parts={} colliders={} meshes={} mesh_tris={}", sk_sim::World::identity(&world), imp.parts.len(), st.colliders, st.meshes, st.mesh_triangles);
                if site == INN_SITE {
                    let log = sk_sim::scenario::inn(0x1_99, 3240, &world);
                    let trl = replay_with(&log, &mut world, &mut NoBrain, |_, _| {});
                    trail.extend(trl.iter().enumerate().map(|(k, d)| format!("inn-imported {k} {d:016x}")));
                    line += &format!(" inn_trail={:016x} final={:016x}", trail_digest(&trl), trl.last().unwrap());
                }
                out.push(line);
            }
            for l in &out {
                println!("{l}");
            }
            if let Some(p) = args.iter().position(|a| a == "--trail").and_then(|i| args.get(i + 1)) {
                let mut f = std::fs::File::create(p).unwrap();
                for l in &trail {
                    writeln!(f, "{l}").unwrap();
                }
            }
        }
        Some("bench") => {
            use std::time::Instant;
            // the inn scenario (3 players, 2 NPCs, a door, 4 loose items; 60 s) over the soup and over the imported cell
            if let (Some(npz), false) = (find_cell(INN_SITE), mesh_dirs().is_empty()) {
                let cell = CellCollision::load(&npz).unwrap();
                let text = std::fs::read_to_string(npz.with_file_name(format!("{INN_SITE}-refs.json"))).unwrap();
                let t0 = Instant::now();
                let imp = import_cell(&read_refs(&text).unwrap(), &mesh_dirs(), Some(&cell));
                println!("inn NIFs read and placed: {:.1} ms ({} parts)", t0.elapsed().as_secs_f64() * 1000.0, imp.parts.len());
                let t0 = Instant::now();
                let (mut imported, st) = CellWorld::from_import(&imp);
                let build_imp = t0.elapsed().as_secs_f64() * 1000.0;
                let t0 = Instant::now();
                let mut soup = CellWorld::new(&cell);
                let build_soup = t0.elapsed().as_secs_f64() * 1000.0;
                let soup_n = soup.colliders;
                for (name, w, build) in [("triangle soup", &mut soup, build_soup), ("imported primitives", &mut imported, build_imp)] {
                    let log = sk_sim::scenario::inn(0x1_99, 3240, w);
                    let t0 = Instant::now();
                    let trl = replay_with(&log, w, &mut NoBrain, |_, _| {});
                    let ms = t0.elapsed().as_secs_f64() * 1000.0 / trl.len() as f64;
                    println!("inn {name:<20}: built in {build:>7.1} ms ({} colliders), {ms:.3} ms/tick over {} ticks", if name.starts_with("tri") { soup_n } else { st.colliders }, trl.len());
                }
            }
            let def = RagdollDef::synthetic_human();
            for n in [1usize, 5, 20, 50] {
                let mut w = sk_sim::ragdoll::flat_ground();
                let rs: Vec<_> = (0..n).map(|i| def.spawn(&mut w, Vec3::new((i % 10) as f32 * 120.0, (i / 10) as f32 * 120.0, 60.0), 0.2 * i as f32, Vec3::new(0.0, 0.0, 0.0))).collect();
                let mut worst = 0f64;
                let t0 = Instant::now();
                let ticks = 10 * 54;
                for _ in 0..ticks {
                    let t = Instant::now();
                    w.step();
                    worst = worst.max(t.elapsed().as_secs_f64() * 1000.0);
                }
                let tot = t0.elapsed().as_secs_f64() * 1000.0 / ticks as f64;
                let asleep = rs.iter().filter(|r| r.all_asleep(&w)).count();
                println!("{n:>3} ragdolls ({:>4} bodies): {tot:.3} ms/tick mean over 10 s, {worst:.3} ms worst tick, {asleep} asleep at the end (a persistent world)", n * def.bodies.len());
            }
            // the sim's own path: dead NPCs' ragdolls in the state, rebuilt and stepped each tick, resting ones skipped
            for n in [1usize, 5, 20, 50] {
                use sk_sim::state::{flag, Entity, Kind, RagdollState, State};
                let mut world = CellWorld::flat().with_skeletons(sk_sim::ragdoll::Skeletons::only(vec![(0, def.clone())]));
                let mut st = State::new(1);
                for i in 0..n {
                    let feet = Vec3::new((i % 10) as f32 * 120.0, (i / 10) as f32 * 120.0, 60.0);
                    let mut e = Entity::new(i as u32 + 1, Kind::Npc, 0, feet, 0.0);
                    e.set(flag::DEAD | flag::RAGDOLL, true);
                    st.insert(e);
                    st.ext.ragdolls.insert(i as u32 + 1, RagdollState::new(0, 0, false, def.rest_bones(feet, 0.2 * i as f32, Vec3::ZERO)));
                }
                let (mut worst, mut ev) = (0f64, vec![]);
                let t0 = Instant::now();
                let ticks = 10 * 54;
                for _ in 0..ticks {
                    let t = Instant::now();
                    sk_sim::sim::step(&mut st, &mut world, &mut NoBrain, &[], &mut ev);
                    worst = worst.max(t.elapsed().as_secs_f64() * 1000.0);
                }
                let tot = t0.elapsed().as_secs_f64() * 1000.0 / ticks as f64;
                let rested = st.ext.ragdolls.values().filter(|r| r.rest).count();
                println!("{n:>3} ragdolls ({:>4} bodies): {tot:.3} ms/tick mean over 10 s, {worst:.3} ms worst tick, {rested} at rest at the end (the sim's per-tick path)", n * def.bodies.len());
            }
        }
        _ => eprintln!("usage: skimport digest [--trail out.txt] | bench"),
    }
}
