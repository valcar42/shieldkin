//! (r988) Can a triangle be reached from another at all? A walk from both ends at once over the steps the triangle A* may take (`cost.rs`
//! `Filter::edge_cost`): it is over when the two walks meet (yes) or either has nowhere left to go (no). Its cost is twice the smaller side, so a
//! goal on a piece of navmesh joined to nothing is known in a few steps, where the A* must run out of every triangle round its start first.
//! OURS, not a rule of the engine: it decides only whether a search that must fail is made (path.rs `find_path_own_first`).
//!
//! The walk back from the goal takes the links of a triangle as the way to those that lead into it. A few hundred of the game's 7.5 million
//! steps are not named back by the triangle they lead to: when the walk back has nowhere left to go, those that could lead into it are looked for
//! (`unnamed_into`: in the meshes it stands in and those with a link to them) before the answer is no.
//! tests/r988_exit_tick.rs holds it to a plain walk from the start, at every such step.
use super::astar::Place;
use super::cost::Filter;
use super::mesh::NavSet;
use std::collections::{BTreeSet, VecDeque};

type At = (usize, u16);

fn may_step(set: &NavSet, filter: &Filter, a: At, k: usize, b: At) -> bool {
    filter.edge_cost(set, a.0, a.1, k, b.0, b.1, set.meshes[a.0].centroid(a.1), set.meshes[b.0].centroid(b.1), 0.0).is_some()
}

/// The triangles that lead into `t` by a step the search may take.
fn into(set: &NavSet, filter: &Filter, t: At) -> Vec<At> {
    let round = (0..3).filter_map(|k| set.neighbour(t.0, t.1, k));
    round.filter(|&u| (0..3).any(|j| set.neighbour(u.0, u.1, j) == Some(t) && may_step(set, filter, u, j, t))).collect()
}

fn out_of(set: &NavSet, filter: &Filter, t: At) -> Vec<At> {
    (0..3).filter_map(|k| set.neighbour(t.0, t.1, k).filter(|&n| may_step(set, filter, t, k, n))).collect()
}

/// Steps into the triangles `seen` from outside them, whether or not the triangle entered names the one it is entered from.
fn unnamed_into(set: &NavSet, filter: &Filter, seen: &BTreeSet<At>) -> Vec<At> {
    let inside: BTreeSet<usize> = seen.iter().map(|t| t.0).collect();
    let forms: BTreeSet<u32> = inside.iter().map(|&i| set.meshes[i].form).collect();
    let mut found = Vec::new();
    for (i, m) in set.meshes.iter().enumerate() {
        let own = inside.contains(&i);
        if !own && !m.links.iter().any(|l| forms.contains(&l.mesh)) {
            continue;
        }
        crate::worklog::work(m.tris.len() as u64);
        for t in 0..m.tris.len() as u16 {
            let a = (i, t);
            if (own || m.tris[t as usize].flags & 7 != 0) && !seen.contains(&a) && out_of(set, filter, a).iter().any(|n| seen.contains(n)) {
                found.push(a);
            }
        }
    }
    found
}

/// Is there any way from `s` to `g`?
pub fn reachable(set: &NavSet, filter: &Filter, s: Place, g: Place) -> bool {
    let _w = crate::worklog::span("path reach", || format!("{:08X}", crate::worklog::actor())); // (a measure)
    let (s, g) = ((s.mesh, s.tri), (g.mesh, g.tri));
    if s == g {
        return true;
    }
    let (mut on, mut back) = (VecDeque::from([s]), VecDeque::from([g]));
    let (mut seen_on, mut seen_back) = (BTreeSet::from([s]), BTreeSet::from([g]));
    loop {
        if back.is_empty() {
            for n in unnamed_into(set, filter, &seen_back) {
                if seen_on.contains(&n) {
                    return true;
                }
                seen_back.insert(n);
                back.push_back(n);
            }
        }
        let (Some(a), Some(b)) = (on.pop_front(), back.pop_front()) else { return false };
        crate::worklog::work(2);
        for n in out_of(set, filter, a) {
            if seen_back.contains(&n) {
                return true;
            }
            if seen_on.insert(n) {
                on.push_back(n);
            }
        }
        for n in into(set, filter, b) {
            if seen_on.contains(&n) {
                return true;
            }
            if seen_back.insert(n) {
                back.push_back(n);
            }
        }
    }
}
