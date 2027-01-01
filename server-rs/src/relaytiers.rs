//! (r952) Who gets which player's poses how often: the crowd tiers (PLAN 6.33), as a table the relay reads in place.
//!
//! Every 500 ms each receiver's others are ranked by distance (nearest 24 at the full rate, the next 48 a third, the rest a ninth; and by
//! distance bands); every pose then asks, for every receiver, the pair's tier and its count of poses. Until r952 both were hash maps by
//! (receiver, sender): with 200 players 8,000 poses a second times 199 receivers, two lookups and one into the players' tree each, over 40,000
//! pairs. The rule and its answers are the same (`the_table_answers_as_the_maps_did`); `SK_RELAY_TABLE=0` keeps the maps.

use std::collections::HashMap;

const FULL: usize = 24;
const THIRD: usize = 72;
const NEAR: f32 = 1500.0; // units (~21 m)
const MID: f32 = 6000.0; // (~85 m)
const NONE: u16 = u16::MAX;

/// `SK_RELAY_TABLE` (default on; `0`: the hash maps by pair, as before r952).
pub fn table_on() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var("SK_RELAY_TABLE").map_or(true, |v| v.trim() != "0"))
}

/// A joined player as the ranking reads it: id, space, place, is an observer.
pub type Seen = (u16, u32, [f32; 3], bool);

#[derive(Default)]
pub struct RelayTiers {
    table: bool,
    // the maps (off)
    tiers: HashMap<(u16, u16), u8>, // (receiver, sender) -> 0 full, 1 third, 2 ninth
    counts: HashMap<(u16, u16), u32>,
    // the table (on): a player's row and column by its id (NONE: not ranked yet, every pose passes), a row per sender
    slot: Vec<u16>,
    ids: Vec<u16>,
    cells: Vec<(u8, u8)>, // [sender * n + receiver]: tier, poses counted (mod 9: both rates divide it)
}

/// One sender's row, for one pose.
pub enum Row<'a> {
    Maps(&'a mut HashMap<(u16, u16), u32>, &'a HashMap<(u16, u16), u8>, u16),
    Table(&'a [u16], &'a mut [(u8, u8)]),
}

impl Row<'_> {
    /// Does this pose go to `rx`? (Counts it for a pair at a lower rate.)
    #[inline]
    pub fn passes(&mut self, rx: u16) -> bool {
        match self {
            Row::Maps(counts, tiers, sender) => {
                let tier = tiers.get(&(rx, *sender)).copied().unwrap_or(0);
                if tier == 0 {
                    return true;
                }
                let n = counts.entry((rx, *sender)).or_insert(0);
                *n = n.wrapping_add(1);
                *n % if tier == 1 { 3 } else { 9 } == 0
            }
            Row::Table(slot, row) => {
                let s = slot.get(rx as usize).copied().unwrap_or(NONE);
                let Some((tier, n)) = row.get_mut(s as usize) else { return true };
                if *tier == 0 {
                    return true;
                }
                *n = if *n == 8 { 0 } else { *n + 1 };
                *n % if *tier == 1 { 3 } else { 9 } == 0
            }
        }
    }
}

impl RelayTiers {
    pub fn new(table: bool) -> Self {
        RelayTiers { table, ..Default::default() }
    }

    /// Every pair at the full rate (--no-tiers).
    pub fn clear(&mut self) {
        self.tiers.clear();
        self.slot.clear();
        self.ids.clear();
        self.cells.clear();
    }

    pub fn row(&mut self, sender: u16) -> Row<'_> {
        if !self.table {
            return Row::Maps(&mut self.counts, &self.tiers, sender);
        }
        let n = self.ids.len();
        let s = self.slot.get(sender as usize).copied().unwrap_or(NONE) as usize;
        Row::Table(&self.slot, if s < n { &mut self.cells[s * n..(s + 1) * n] } else { &mut [] })
    }

    /// Recomputes every receiver's tiers: by rank and by distance, the lower rate of the two. A pair keeps its count while it stays at a
    /// lower rate.
    pub fn update(&mut self, joined: &[Seen]) {
        let n = joined.len();
        let (mut slot, mut cells) = (Vec::new(), Vec::new());
        if self.table {
            slot = vec![NONE; joined.iter().map(|j| j.0 as usize + 1).max().unwrap_or(0)];
            for (i, j) in joined.iter().enumerate() {
                slot[j.0 as usize] = i as u16;
            }
            cells = vec![(0u8, 0u8); n * n];
        } else {
            self.tiers.clear();
        }
        for (r, &(rx, space, pos, observer)) in joined.iter().enumerate() {
            if observer || space == 0 {
                continue;
            }
            let mut others: Vec<(f32, u16, usize)> = joined
                .iter()
                .enumerate()
                .filter(|(_, (id, s, _, _))| *id != rx && *s == space)
                .map(|(i, (id, _, p, _))| {
                    let (dx, dy) = (p[0] - pos[0], p[1] - pos[1]);
                    ((dx * dx + dy * dy).sqrt(), *id, i)
                })
                .collect();
            others.sort_by(|a, b| a.0.total_cmp(&b.0));
            for (rank, (dist, sender, s)) in others.into_iter().enumerate() {
                let by_rank = if rank < FULL { 0 } else if rank < THIRD { 1 } else { 2 };
                let by_dist = if dist <= NEAR { 0 } else if dist <= MID { 1 } else { 2 };
                let tier: u8 = by_rank.max(by_dist);
                if tier == 0 {
                    continue;
                }
                if self.table {
                    let old = |id: u16| self.slot.get(id as usize).copied().filter(|&s| s != NONE).map(|s| s as usize);
                    let count = match (old(sender), old(rx)) {
                        (Some(a), Some(b)) => self.cells[a * self.ids.len() + b],
                        _ => (0, 0),
                    };
                    cells[s * n + r] = (tier, if count.0 > 0 { count.1 } else { 0 });
                } else {
                    self.tiers.insert((rx, sender), tier);
                }
            }
        }
        if self.table {
            self.slot = slot;
            self.cells = cells;
            self.ids = joined.iter().map(|j| j.0).collect();
        } else {
            let tiers = &self.tiers;
            // order-insensitive: a filter: each entry kept or not on its own
            self.counts.retain(|k, _| tiers.contains_key(k));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// (r952) A crowd that moves, joins and leaves (ids never seen by the last ranking among them): the table lets through exactly the
    /// poses the maps did, for every pair, in every round.
    #[test]
    fn the_table_answers_as_the_maps_did() {
        let (mut a, mut b) = (RelayTiers::new(false), RelayTiers::new(true));
        let mut x = 0x9E37_79B9_u32;
        let mut rnd = move |m: u32| {
            x ^= x << 13;
            x ^= x >> 17;
            x ^= x << 5;
            x % m
        };
        let mut crowd: Vec<Seen> = (1..=120).map(|i| (i, 0x3C, [0.0; 3], false)).collect();
        let (mut next, mut passed, mut held) = (121u16, 0u32, 0u32);
        for round in 0..40 {
            for j in crowd.iter_mut() {
                j.2 = [rnd(9000) as f32, rnd(9000) as f32, 0.0];
                j.1 = if rnd(12) == 0 { 0x1234 } else if rnd(30) == 0 { 0 } else { 0x3C };
                j.3 = rnd(40) == 0;
            }
            if round % 3 == 0 {
                let gone = rnd(crowd.len() as u32) as usize;
                crowd.remove(gone);
            }
            a.update(&crowd);
            b.update(&crowd);
            crowd.push((next, 0x3C, [0.0; 3], false)); // (joined since the ranking: at the full rate until the next)
            next += 1;
            for _ in 0..7 {
                for &(tx, ..) in &crowd {
                    let (mut ra, mut rb) = (a.row(tx), b.row(tx));
                    for &(rx, ..) in &crowd {
                        if rx == tx || rnd(5) == 0 {
                            continue; // (out of interest this time: not counted)
                        }
                        let (p, q) = (ra.passes(rx), rb.passes(rx));
                        assert_eq!(p, q, "round {round}: #{tx} to #{rx}");
                        if p { passed += 1 } else { held += 1 }
                    }
                }
            }
        }
        assert!(passed > 10_000 && held > 10_000, "both answers were tried: {passed} passed, {held} held");
    }
}
