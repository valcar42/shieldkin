//! sksim: generate, replay, compare and dump sim logs; check the golden trails.
//!
//!   sksim gen [--seed S] [--players P] [--npcs N] [--ticks T] [--cell inn] [--scenario ragdoll] --out log.bin
//!   (--scenario ragdoll with --cell inn: the golden inn-ragdoll scene: a kill, two knock-downs, tossed items)
//!   (replay, compare and dump take --cell inn|<site>-col.npz too: the world the log was recorded in)
//!   sksim replay log.bin [--trail out.txt]           per-tick hashes; prints the digest, final hash and ticks/s
//!   sksim compare a.txt b.txt [--log log.bin]        first differing tick; with the log, the entity and field
//!   sksim dump log.bin --tick T                      the state at the start of tick T, field by field
//!   sksim golden [--write]                           the canonical trails against tests/golden/core.txt
//!   sksim hash                                       SIM_HASH
//!   sksim ragbench [--npcs N] [--ticks T] [--cell inn] [--friction 0|1] [--active 0|1]   the sim step's cost per tick with N knocked ragdolls
use sk_sim::replay::{first_mismatch, parse_trail, replay, state_at, trail_digest, trail_text};
use sk_sim::scenario::{busy, Busy};
use sk_sim::{Log, NoBrain, Open};
use std::time::Instant;

fn arg<T: std::str::FromStr>(args: &[String], name: &str, default: T) -> T {
    opt(args, name).and_then(|v| v.parse().ok()).unwrap_or(default)
}
fn opt(args: &[String], name: &str) -> Option<String> {
    args.iter().position(|a| a == name).and_then(|i| args.get(i + 1)).cloned()
}

/// `--cell inn` (the Sleeping Giant Inn's cache) or `--cell path/to/<site>-col.npz`; none = the Open world.
fn world(args: &[String]) -> Box<dyn sk_sim::World> {
    match opt(args, "--cell") {
        None => Box::new(Open),
        Some(c) => {
            let path = if c == "inn" { sk_sim::npz::find_cell(sk_sim::npz::INN_SITE).expect("no inn collision cache") } else { c.into() };
            let cell = sk_sim::npz::CellCollision::load(&path).unwrap_or_else(|e| panic!("{e:?}"));
            Box::new(sk_sim::phys::CellWorld::new(&cell))
        }
    }
}

fn load(path: &str) -> Log {
    Log::decode(&std::fs::read(path).unwrap_or_else(|e| panic!("{path}: {e}"))).unwrap_or_else(|e| panic!("{path}: {e:?}"))
}

fn main() {
    let args: Vec<String> = std::env::args().collect();
    let cmd = args.get(1).map(String::as_str).unwrap_or("help");
    match cmd {
        "gen" => {
            let d = Busy::CORE;
            let p = Busy { seed: opt(&args, "--seed").and_then(|v| u64::from_str_radix(v.trim_start_matches("0x"), 16).ok()).unwrap_or(d.seed), players: arg(&args, "--players", d.players), npcs: arg(&args, "--npcs", d.npcs), doors: arg(&args, "--doors", d.doors), ticks: arg(&args, "--ticks", d.ticks) };
            let log = if opt(&args, "--cell").as_deref() == Some("inn") {
                let path = sk_sim::npz::find_cell(sk_sim::npz::INN_SITE).expect("no inn collision cache");
                let w = sk_sim::phys::CellWorld::new(&sk_sim::npz::CellCollision::load(&path).unwrap());
                if opt(&args, "--scenario").as_deref() == Some("ragdoll") {
                    sk_sim::scenario::ragdolls(0x7a9d, p.ticks, sk_sim::World::identity(&w), sk_sim::Vec3::new(-950.0, 0.0, 0.0), |x, y| w.ground_z(x, y, 150.0).unwrap_or(0.0))
                } else {
                    sk_sim::scenario::inn(p.seed, p.ticks, &w)
                }
            } else {
                busy(p, 0)
            };
            let out = opt(&args, "--out").expect("--out");
            std::fs::write(&out, log.encode()).unwrap();
            println!("wrote {out}: {} inputs, {} ticks", log.inputs.len(), log.ticks);
        }
        "replay" => {
            let log = load(&args[2]);
            let mut w = world(&args);
            let t0 = Instant::now();
            let trail = replay(&log, w.as_mut(), &mut NoBrain);
            let secs = t0.elapsed().as_secs_f64();
            if let Some(out) = opt(&args, "--trail") {
                std::fs::write(out, trail_text(&trail, log.initial.tick)).unwrap();
            }
            println!("ticks {} digest {:016x} final {:016x} ticks/s {:.0} ms/tick {:.4} arch {}", trail.len(), trail_digest(&trail), trail.last().copied().unwrap_or(0), trail.len() as f64 / secs, secs * 1000.0 / trail.len() as f64, std::env::consts::ARCH);
        }
        "compare" => {
            let a = parse_trail(&std::fs::read_to_string(&args[2]).unwrap());
            let b = parse_trail(&std::fs::read_to_string(&args[3]).unwrap());
            match first_mismatch(&a, &b) {
                None => println!("identical: {} ticks, digest {:016x}", a.len(), trail_digest(&a)),
                Some(i) => {
                    println!("MISMATCH at trail index {i} ({} vs {} ticks)", a.len(), b.len());
                    if let Some(lp) = opt(&args, "--log") {
                        let log = load(&lp);
                        let s = state_at(&log, world(&args).as_mut(), &mut NoBrain, log.initial.tick + i as u64 + 1);
                        println!("dump this tick on both machines with `sksim dump {lp} --tick {}` and diff them", s.tick);
                    }
                    std::process::exit(1);
                }
            }
        }
        "dump" => {
            let log = load(&args[2]);
            let tick: u64 = arg(&args, "--tick", 0);
            let s = state_at(&log, world(&args).as_mut(), &mut NoBrain, tick);
            println!("tick {} seed {:#x} hash {:016x}", s.tick, s.seed, s.hash());
            for e in s.entities.values() {
                for (name, v) in e.fields() {
                    println!("{} {name} {v:#x}", e.id);
                }
            }
            for ((e, st), n) in &s.rng_n {
                println!("rng {e} {st} {n}");
            }
            for (id, r) in &s.ext.ragdolls {
                println!("ragdoll {id} skel {} since {} still {} mark_at {} rest {} knocked {}", r.skel, r.since, r.still, r.mark_at, r.rest, r.knocked);
                for (k, b) in r.bones.iter().enumerate() {
                    let bits: Vec<String> = b.pos.iter().chain(&b.rot).chain(&b.vel).chain(&b.angvel).map(|x| format!("{:#x}", x.to_bits())).collect();
                    println!("ragdoll {id} bone {k} {}", bits.join(" "));
                }
            }
        }
        "golden" => {
            let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/golden/core.txt");
            let lines = sk_sim::golden::lines();
            if args.iter().any(|a| a == "--write") {
                std::fs::write(&path, lines.join("\n") + "\n").unwrap();
                println!("wrote {}", path.display());
                return;
            }
            let want = std::fs::read_to_string(&path).unwrap_or_default();
            let want: Vec<&str> = want.lines().filter(|l| !l.starts_with('#')).collect();
            let mut ok = true;
            for l in &lines {
                let name = l.split_whitespace().next().unwrap();
                let w = want.iter().find(|w| w.split_whitespace().next() == Some(name));
                let v = w.map(|w| sk_sim::golden::verdict(l, w)).unwrap_or(sk_sim::golden::Verdict::Differ);
                let same = !matches!(v, sk_sim::golden::Verdict::Differ);
                match &v {
                    sk_sim::golden::Verdict::Skip(why) => println!("skip {l}\n     {why}"),
                    _ => println!("{} {l}{}", if same { "ok  " } else { "DIFF" }, w.filter(|_| !same).map(|w| format!("   (golden: {w})")).unwrap_or_default()),
                }
                ok &= same;
            }
            println!("arch {} sim_hash {}", std::env::consts::ARCH, sk_sim::sim_hash_hex());
            if !ok {
                std::process::exit(1);
            }
        }
        "ragbench" => {
            // the step's cost with N ragdolls moving (ragdoll.md round 20): N NPCs on the inn's open west end (or the flat floor
            // with this machine's skeletons), all knocked at tick 5 and again every 6 s; per tick the predictor's work (a state
            // clone for its history, then the step), timed apart for ticks with a ragdoll moving and ticks without
            use sk_sim::features::ragdoll;
            use sk_sim::input::{Input, SERVER};
            use sk_sim::state::{flag, Entity, Kind, State};
            let n: u32 = arg(&args, "--npcs", 1);
            let ticks: u64 = arg(&args, "--ticks", 1620);
            let reps: u32 = arg(&args, "--reps", 3);
            if let Some(a) = opt(&args, "--active") {
                sk_sim::active::set_active(a != "0");
            }
            if let Some(f) = opt(&args, "--friction") {
                sk_sim::ragdoll::set_joint_friction(f != "0");
            }
            let inn = opt(&args, "--cell").is_some();
            let mut times: Vec<(bool, f64)> = Vec::new();
            let mut clone_s = 0.0;
            for _ in 0..reps {
                let mut w: Box<dyn sk_sim::World> = if inn { world(&args) } else { Box::new(sk_sim::phys::CellWorld::flat()) };
                let at = if inn { sk_sim::Vec3::new(-950.0, 0.0, 0.0) } else { sk_sim::Vec3::ZERO };
                let mut st = State::new(7);
                for k in 0..n {
                    let x = at.x + 120.0 * k as f32;
                    let mut e = Entity::new(sk_sim::scenario::NPC_BASE + k, Kind::Npc, 0x13485 + k, sk_sim::Vec3::new(x, at.y, at.z), 0.3 * k as f32);
                    e.set(flag::GROUNDED, true);
                    st.insert(e);
                }
                let mut ev = Vec::new();
                for t in 0..ticks {
                    let mut these: Vec<Input> = Vec::new();
                    if t % 324 == 5 {
                        for k in 0..n {
                            let id = sk_sim::scenario::NPC_BASE + k;
                            if st.entities.get(&id).is_some_and(|e| !e.has(flag::RAGDOLL)) {
                                let p = st.entities[&id].pos;
                                these.push(Input { tick: t, seq: k as u64 + 1, client: SERVER, kind: ragdoll::op::Knock { entity: id, from: sk_sim::Vec3::new(p.x - 40.0, p.y - 100.0, p.z), magnitude: 6.0 }.into() });
                            }
                        }
                    }
                    let c0 = Instant::now();
                    let snap = st.clone();
                    clone_s += c0.elapsed().as_secs_f64();
                    std::hint::black_box(&snap);
                    let moving = st.ext.ragdolls.values().any(|r| !r.rest);
                    let t0 = Instant::now();
                    sk_sim::step(&mut st, w.as_mut(), &mut NoBrain, &these, &mut ev);
                    times.push((moving, t0.elapsed().as_secs_f64()));
                    ev.clear();
                }
            }
            let stat = |sel: bool| {
                let mut v: Vec<f64> = times.iter().filter(|t| t.0 == sel).map(|t| t.1 * 1e3).collect();
                v.sort_by(|a, b| a.total_cmp(b));
                if v.is_empty() {
                    return "-".to_string();
                }
                let mean = v.iter().sum::<f64>() / v.len() as f64;
                format!("{} ticks mean {:.3} p50 {:.3} p95 {:.3} max {:.3} ms", v.len(), mean, v[v.len() / 2], v[(v.len() - 1) * 95 / 100], v[v.len() - 1])
            };
            println!(
                "ragbench {} npcs={n} active={} friction={} arch={}: moving {} | still {} | state clone mean {:.3} ms",
                if inn { "inn" } else { "flat" },
                sk_sim::active::active() as u8,
                sk_sim::ragdoll::joint_friction() as u8,
                std::env::consts::ARCH,
                stat(true),
                stat(false),
                clone_s * 1e3 / times.len() as f64
            );
        }
        "hash" => println!("{}", sk_sim::sim_hash_hex()),
        _ => {
            eprintln!("usage: sksim gen|replay|compare|dump|golden|hash (see src/bin/sksim.rs)");
            std::process::exit(2);
        }
    }
}
