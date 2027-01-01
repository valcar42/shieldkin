//! The golden digests: the cross-machine contract. tests/golden/core.txt holds the values the Mac (arm64) and the
//! game PC (x86_64) both produced; tests/determinism.rs and `sksim golden` check this machine against them.

use crate::dmath::*;
use crate::replay::{replay_with, trail_digest};
use crate::rng::roll;
use crate::scenario::{busy, Busy};
use crate::sim::NoBrain;
use crate::world::Open;

/// Every transcendental over a dense sweep, by bits.
pub fn dmath_digest() -> u64 {
    let mut h = xxhash_rust::xxh3::Xxh3::new();
    let mut i = 0u32;
    while i < 20_000 {
        let x = -31.0f32 + i as f32 * 0.003_1;
        for v in [sin(x), cos(x), tan(x * 0.4), atan(x), atan2(x, 1.5), atan2(-1.25, x), asin(x / 32.0), acos(x / 32.0), exp(x * 0.25), ln(x.abs() + 1e-3), pow(x.abs() + 0.5, 1.3), wrap_pi(x * 3.0), sqrt(x.abs())] {
            h.update(&v.to_bits().to_le_bytes());
        }
        i += 1;
    }
    h.digest()
}

pub fn rng_digest() -> u64 {
    let mut h = xxhash_rust::xxh3::Xxh3::new();
    for e in 0..64u32 {
        for t in 0..64u64 {
            h.update(&roll(0x5eed, e, 1, t, (e + t as u32) % 5).to_le_bytes());
        }
    }
    h.digest()
}

/// The golden lines: `name digest context...`.
pub fn lines() -> Vec<String> {
    let log = busy(Busy::CORE, 0);
    let mut events = 0usize;
    let trail = replay_with(&log, &mut Open, &mut NoBrain, |_, ev| events += ev.len());
    vec![
        format!("core {:016x} ticks={} final={:016x} events={events}", trail_digest(&trail), trail.len(), trail.last().unwrap()),
        format!("dmath {:016x}", dmath_digest()),
        format!("rng {:016x}", rng_digest()),
    ]
    .into_iter()
    .chain([ragdoll_line()])
    .chain(inn_line())
    .chain(nav_line())
    .chain(inn_ragdoll_line())
    .chain(stream_line())
    .collect()
}

/// A ragdoll run's line: the trail, the events, and what its ragdolls did (the dead NPC's corpse, the knocked ones up).
fn ragdoll_summary(name: &str, log: &crate::Log, world: &mut dyn crate::World) -> String {
    let mut events = 0usize;
    let mut last = None;
    let (mut most, mut woke, mut prev_rest) = (0usize, 0usize, std::collections::BTreeMap::new());
    let trail = replay_with(log, world, &mut NoBrain, |s, ev| {
        events += ev.len();
        most = most.max(s.ext.ragdolls.len());
        for (id, r) in &s.ext.ragdolls {
            if prev_rest.get(id) == Some(&true) && !r.rest {
                woke += 1;
            }
            prev_rest.insert(*id, r.rest);
        }
        last = Some(s.clone());
    });
    let s = last.unwrap();
    let corpse = s.ext.ragdolls.values().filter(|r| !r.knocked && r.rest).count();
    let standing = s.entities.values().filter(|e| e.kind == crate::state::Kind::Npc && !e.has(crate::state::flag::RAGDOLL)).count();
    format!("{name} {:016x} ticks={} final={:016x} events={events} most={most} corpses_at_rest={corpse} standing={standing} woke={woke}", trail_digest(&trail), trail.len(), trail.last().unwrap())
}

/// The ragdoll line: the synthetic human on the flat floor, 20 s (no game data: every machine has it).
pub fn ragdoll_line() -> String {
    use crate::ragdoll::{RagdollDef, Skeletons, SYNTHETIC};
    let mut world = crate::phys::CellWorld::flat().with_skeletons(Skeletons::only(vec![(SYNTHETIC, RagdollDef::synthetic_human())])).with_races(std::sync::Arc::new(crate::races::Races::default()));
    let log = crate::scenario::ragdolls(0x7a9d, 1080, crate::World::identity(&world), crate::Vec3::ZERO, |_, _| 0.0);
    ragdoll_summary("ragdoll", &log, &mut world)
}

/// The same scene on the inn's floor (its open west end) with this machine's skeletons (the game's human): None without the cell cache.
pub fn inn_ragdoll_line() -> Option<String> {
    let path = crate::npz::find_cell(crate::npz::INN_SITE)?;
    let cell = crate::npz::CellCollision::load(&path).ok()?;
    let mut world = crate::phys::CellWorld::new(&cell);
    let log = crate::scenario::ragdolls(0x7a9d, 1080, crate::World::identity(&world), crate::Vec3::new(-950.0, 0.0, 0.0), |x, y| world.ground_z(x, y, 150.0).unwrap_or(0.0));
    Some(ragdoll_summary("inn-ragdoll", &log, &mut world))
}

/// The inn line: 3 players, Orgnar and Delphine, the front door and four loose items over the Sleeping Giant Inn's
/// exported collision, 60 s. None where the cell's collision cache isn't on this machine (it's generated from the
/// game's own files, never shipped).
pub fn inn_line() -> Option<String> {
    let path = crate::npz::find_cell(crate::npz::INN_SITE)?;
    let cell = crate::npz::CellCollision::load(&path).ok()?;
    let mut world = crate::phys::CellWorld::new(&cell);
    let log = crate::scenario::inn(0x1_99, 3240, &world);
    let mut events = 0usize;
    let mut last = None;
    let trail = replay_with(&log, &mut world, &mut NoBrain, |s, ev| {
        events += ev.len();
        last = Some(s.clone());
    });
    let s = last?;
    let p = &s.entities[&crate::scenario::PLAYER_BASE];
    let item = &s.entities[&crate::scenario::ITEM_BASE];
    Some(format!(
        "inn {:016x} ticks={} final={:016x} events={events} world={:016x} p0=({:.1},{:.1},{:.1}) item0_z={:.1}",
        trail_digest(&trail), trail.len(), trail.last().unwrap(), log.world_id, p.pos.x, p.pos.y, p.pos.z, item.pos.z
    ))
}

/// The nav line: 64 searches over the Riverwood navmeshes (the inn's interior, the village outdoors, and the route out of
/// the inn through its front door), digested by outcome, method, expanded count and every node's bits. None where the
/// `.sknav` cache isn't on this machine (tools/re/navmesh_export.py makes it from the game's own files, never shipped).
pub fn nav_line() -> Option<String> {
    use crate::nav::{cost::Req, path::*, route, sknav};
    let d = sknav::load(&sknav::find("riverwood.sknav")?).ok()?;
    let mut h = xxhash_rust::xxh3::Xxh3::new();
    let mut feed = |p: &Path| {
        h.update(&[p.outcome as u8, p.method as u8]);
        h.update(&p.expanded.to_le_bytes());
        h.update(&(p.nodes.len() as u32).to_le_bytes());
        for n in &p.nodes {
            for c in n.pos {
                h.update(&c.to_bits().to_le_bytes());
            }
            h.update(&n.mesh.to_le_bytes());
            h.update(&n.tri.to_le_bytes());
        }
    };
    let req = Req::default();
    let mut found = 0u32;
    let mut sum_nodes = 0usize;
    // the meshes with enough triangles to be interesting, in form order
    let big: Vec<usize> = (0..d.set.meshes.len()).filter(|&i| d.set.meshes[i].tris.len() >= 40).collect();
    for k in 0..64u64 {
        let a = big[(roll(0x6e61, 1, 1, k, 0) % big.len() as u64) as usize];
        let ma = &d.set.meshes[a];
        // a second mesh: the same one for interiors, a neighbour cell for exteriors
        let b = if ma.world == 0 { a } else { big.iter().copied().filter(|&j| d.set.meshes[j].world == ma.world && (d.set.meshes[j].grid_xy.0 - ma.grid_xy.0).abs() <= 1 && (d.set.meshes[j].grid_xy.1 - ma.grid_xy.1).abs() <= 1).nth((roll(0x6e61, 2, 1, k, 0) % 4) as usize).unwrap_or(a) };
        let mb = &d.set.meshes[b];
        let ta = (roll(0x6e61, 3, 1, k, 0) % ma.tris.len() as u64) as u16;
        let tb = (roll(0x6e61, 4, 1, k, 0) % mb.tris.len() as u64) as u16;
        let p = find_path(&d.set, &req, &[a, b], ma.centroid(ta), mb.centroid(tb));
        found += (p.outcome == Outcome::Success) as u32;
        sum_nodes += p.nodes.len();
        feed(&p);
    }
    // out of the inn
    let inn = d.set.of_cell(0x133C6);
    let from = d.set.meshes[inn[0]].centroid(100);
    let out = d.doors.get(&0x13424)?;
    let r = route::route(&d, &req, (0x133C6, from), (route::TAMRIEL_PERSISTENT, [out.pos[0] + 2000.0, out.pos[1] - 1500.0, out.pos[2]]), &|_| false, None)?;
    for l in &r.legs {
        feed(&l.path);
    }
    Some(format!("nav {:016x} paths=64 found={found} nodes={sum_nodes} legs={} meshes={}", h.digest(), r.legs.len(), d.set.meshes.len()))
}

/// The streamed collision (cellbank, stream): Riverwood's 5 x 5 cells, Whiterun's and the Bannered Mare loaded through the `Streamer`, each world's identity
/// and a sweep of rays straight down over it, hashed. Needs the cell bank (`skcells build`); absent where it is.
pub fn stream_line() -> Option<String> {
    use crate::cellbank::{find_bank, Bank, CellKey};
    use crate::nav::probe::Probe;
    use crate::state::{Entity, State};
    use crate::stream::{Cfg, Space, Streamer};
    let bank = std::sync::Arc::new(Bank::open(&find_bank()?, 64).ok()?);
    let bank_digest = bank.digest().ok()?;
    let mut h = xxhash_rust::xxh3::Xxh3::new();
    let mut st = State::new(1);
    let mut n = 0;
    for (space, at) in [(Space::Exterior(0x3C), [23259.0f32, -44476.0, 0.0]), (Space::Exterior(0x1A26F), [24000.0, -6000.0, 0.0]), (Space::Interior(0x1605E), [0.0; 3])] {
        let key = match space {
            Space::Exterior(w) => CellKey::at(w, at),
            Space::Interior(c) => CellKey::interior(c),
        };
        if !bank.has(&key) {
            continue;
        }
        let mut s = Streamer::new(bank.clone(), Cfg::default());
        s.update(space, &[at], &mut st, &|_: &Entity| false);
        let id = s.identity(space)?;
        let w = s.world(space)?;
        h.update(&id.0.to_le_bytes());
        let (cx, cy) = match space {
            Space::Exterior(_) => (at[0], at[1]),
            Space::Interior(_) => (-1000.0, 0.0),
        };
        for i in 0..40 {
            for j in 0..40 {
                let (x, y) = (cx - 4000.0 + i as f32 * 200.0, cy - 4000.0 + j as f32 * 200.0);
                let f = w.ray([x, y, 6000.0], [x, y, -6000.0]).unwrap_or(-1.0);
                h.update(&f.to_bits().to_le_bytes());
            }
        }
        n += 1;
    }
    (n > 0).then(|| format!("stream {:016x} spaces={n} bank={bank_digest:016x}", h.digest()))
}

/// How a computed golden line stands against the recorded one.
#[derive(Debug, PartialEq)]
pub enum Verdict {
    Same,
    Differ,
    /// not comparable here, with why: the `stream` line depends on the cell bank, so it is compared only when this machine's bank digest is the recorded one
    Skip(String),
}

/// Compare a computed line with the recorded one (same name, second field is the digest).
pub fn verdict(got: &str, want: &str) -> Verdict {
    let field = |l: &str, k: &str| l.split_whitespace().find_map(|f| f.strip_prefix(k)).map(str::to_string);
    if got.starts_with("stream ") {
        let (g, w) = (field(got, "bank="), field(want, "bank="));
        if g != w {
            return Verdict::Skip(format!("stream line skipped: this machine's cell bank digest is {} but the golden was taken on bank {} (rebuild with tools/re/build_cell_bank.sh, or regenerate the golden on a machine with the canonical bank)", g.unwrap_or("-".into()), w.unwrap_or("-".into())));
        }
    }
    if got.split_whitespace().nth(1) == want.split_whitespace().nth(1) {
        Verdict::Same
    } else {
        Verdict::Differ
    }
}
