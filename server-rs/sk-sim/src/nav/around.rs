//! (r977, 12-23, `SK_PATH_ROUND_WALLS`) A walker's way round a wall its navmesh does not know. The engine cuts its navmesh where such a
//! thing stands (the obstacles of docs/re/AI.md 7.2, "Not ported": a fence, a shut gate, what a script has put up), so its paths go
//! round; the sim's go through, and on the real ground the walker stood at it for good: Helgen's woven fence 0008C173 on Gunnar's way.
//! A STAND-IN for the cut: a walker that has stood on his path (brain.rs `STALL_UPDATES`) looks for the shortest way over the ground from
//! where he stands to his own path beyond the wall, by steps of `STRIDE` that the collision's rays leave free (the engine's own rule
//! for one step off the navmesh, nav/probe.rs), and goes on along the path from there. None within `NODES` steps: he stands, as before.
use super::probe::Probe;
use std::collections::{BTreeMap, BTreeSet};

const STRIDE: f32 = 32.0;
/// Places looked at in one search, and how much of the path ahead it may come back to.
const NODES: usize = 900;
const AHEAD: f32 = 1024.0;
/// The path counts as beyond the wall this far on (a body's width and the wall's thickness, several times over).
const BEYOND: f32 = 96.0;
/// The most a step goes up or down.
const RISE: f32 = 40.0;
/// Heights of the level rays over the feet: over what a body steps up, and its chest.
const LEVELS: [f32; 2] = [32.0, 90.0];

fn free(p: &dyn Probe, a: [f32; 3], b: [f32; 3], half: f32) -> Option<f32> {
    let (dx, dy) = (b[0] - a[0], b[1] - a[1]);
    let l = (dx * dx + dy * dy).sqrt();
    let (sx, sy) = (-dy / l * half, dx / l * half);
    let (ex, ey) = (dx / l * half, dy / l * half);
    for h in LEVELS {
        for s in [-1.0f32, 1.0] {
            let q = [a[0] + sx * s, a[1] + sy * s, a[2] + h];
            if p.ray(q, [b[0] + sx * s + ex, b[1] + sy * s + ey, a[2] + h]).is_some() {
                return None;
            }
        }
    }
    let top = a[2] + LEVELS[0];
    let f = p.ray([b[0], b[1], top], [b[0], b[1], top - LEVELS[0] - RISE])?;
    Some(top - f * (LEVELS[0] + RISE))
}

/// The way round from `from` to `path` (the points still ahead, the first the next one): the points to walk, and the index of the path's
/// next point after them. `half`: half the body's width.
pub fn around(p: &dyn Probe, from: [f32; 3], path: &[[f32; 3]], half: f32) -> Option<(Vec<[f32; 3]>, usize)> {
    let _w = crate::worklog::span("round walls", || format!("{:08X}", crate::worklog::actor())); // (bosgame tick-cost: a measure)
    // the path beyond the wall, a point each stride: (the point, the next path point's index)
    let mut goals: Vec<([f32; 3], usize)> = Vec::new();
    let (mut at, mut along) = (from, 0.0f32);
    for (i, n) in path.iter().enumerate() {
        let d = [n[0] - at[0], n[1] - at[1], n[2] - at[2]];
        let l = (d[0] * d[0] + d[1] * d[1]).sqrt();
        let k = (l / STRIDE).ceil().max(1.0);
        let mut j = 1.0;
        while j <= k && along + l * j / k <= AHEAD {
            if along + l * j / k >= BEYOND {
                goals.push(([at[0] + d[0] * j / k, at[1] + d[1] * j / k, at[2] + d[2] * j / k], if j < k { i } else { i + 1 }));
            }
            j += 1.0;
        }
        along += l;
        at = *n;
        if along > AHEAD {
            break;
        }
    }
    let mut seen: BTreeMap<(i32, i32), (f32, (i32, i32), f32)> = [((0, 0), (from[2], (0, 0), 0.0))].into(); // the height, whence, the cost
    let mut open: BTreeSet<(u32, (i32, i32))> = [(0f32.to_bits(), (0, 0))].into(); // (a cost never negative: its bits order as it does)
    let mut done: BTreeSet<(i32, i32)> = BTreeSet::new();
    let place = |c: (i32, i32), z: f32| [from[0] + c.0 as f32 * STRIDE, from[1] + c.1 as f32 * STRIDE, z];
    while let Some((_, c)) = open.pop_first() {
        if !done.insert(c) {
            continue;
        }
        crate::worklog::work(1);
        let (z, _, g) = seen[&c];
        let here = place(c, z);
        // back on the path, the furthest point in reach of one step
        let hit = goals.iter().rev().find(|(q, _)| {
            let (x, y, z) = (q[0] - here[0], q[1] - here[1], q[2] - here[2]);
            x * x + y * y < STRIDE * STRIDE && x * x + y * y > 1.0 && z.abs() < LEVELS[0] + RISE && free(p, here, *q, half).is_some()
        });
        if let Some(&(q, next)) = hit {
            let (mut way, mut k) = (vec![q], c);
            while k != (0, 0) {
                way.push(place(k, seen[&k].0));
                k = seen[&k].1;
            }
            way.reverse();
            // (the points along one line are one step)
            let mut out: Vec<[f32; 3]> = Vec::new();
            for (i, w) in way.iter().enumerate() {
                let a = if i == 0 { from } else { way[i - 1] };
                let straight = way.get(i + 1).is_some_and(|n| ((w[0] - a[0]) * (n[1] - w[1]) - (w[1] - a[1]) * (n[0] - w[0])).abs() < 1.0);
                if !straight {
                    out.push(*w);
                }
            }
            return Some((out, next));
        }
        if done.len() >= NODES {
            return None;
        }
        for (x, y) in [(1, 0), (0, 1), (-1, 0), (0, -1), (1, 1), (-1, 1), (-1, -1), (1, -1)] {
            let n = (c.0 + x, c.1 + y);
            let cost = g + if x != 0 && y != 0 { STRIDE * std::f32::consts::SQRT_2 } else { STRIDE };
            if done.contains(&n) || seen.get(&n).is_some_and(|s| s.2 <= cost) {
                continue;
            }
            if let Some(z) = free(p, here, place(n, here[2]), half) {
                seen.insert(n, (z, c, cost));
                open.insert((cost.to_bits(), n));
            }
        }
    }
    None
}
