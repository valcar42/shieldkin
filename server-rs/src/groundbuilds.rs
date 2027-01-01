//! (r990) The collision worlds the tick's own steps stand on (a fight's arena, a foe's line of sight, the detection outdoors), built off
//! the tick thread. Each of them read its cells from the bank and built their collision the first time it was asked, inside the tick:
//! 412 ms of one tick when the party stood in Helgen's cave 0005DE24 (out/reports/r988/pc/lines.txt), every character frozen on every
//! screen. The build is the same one (`CellWorld::from_cells`: a function of the cells alone); only the pass it is put in on differs, and
//! that is a reading of the journal like every background build's (journal.rs `ready`), so a recorded run replays the same.
//!
//! Until a world is in, its asker waits: a foe sees nobody through walls that are not known yet, a fight's fighters stand where they were
//! taken, a pair outdoors keeps its last level. A `Grounds` with no bank handed to it (the leg replays, the tests, the switch off) is
//! not live: its owner builds in place, as before.
use sk_sim::cellbank::{Bank, CellData, CellKey};
use sk_sim::phys::{CellWorld, WorldError};
use std::collections::BTreeMap;
use std::sync::Arc;
use std::thread::JoinHandle;

/// (r990, 12-24) `SK_GROUND_OFF_TICK` (default on; `0`: off): the live server's fights, foe sight and outdoor detection never build a
/// collision world on the tick thread.
pub fn ground_off_tick_on() -> bool {
    std::env::var("SK_GROUND_OFF_TICK").map_or(true, |v| v.trim() != "0") // (r990, 12-24) default on; 0: off
}

/// Builds under way at once, for one asker (a build is one core for up to half a second).
const AT_ONCE: usize = 4;
/// Asks after which a build nobody came back for makes room (counted, so a replayed run drops the same one).
const FORGOTTEN: u64 = 2000;

/// A built world and the cells it was built from (the bank's, decoded on the build's thread).
pub struct Ground {
    pub cells: Vec<Arc<CellData>>,
    pub world: Result<CellWorld, WorldError>,
}

fn build(bank: &Bank, keys: &[CellKey]) -> Ground {
    let cells: Vec<_> = keys.iter().filter_map(|k| bank.get(k)).collect();
    let world = CellWorld::from_cells(&cells);
    Ground { cells, world }
}

#[derive(Default)]
pub struct Grounds {
    bank: Option<Arc<Bank>>,
    jobs: BTreeMap<Vec<CellKey>, (JoinHandle<Ground>, u64)>,
    asks: u64,
    /// builds begun (a test's count)
    pub begun: u64,
}

impl Grounds {
    /// From now on the worlds are built on threads, from `bank`.
    pub fn go_live(&mut self, bank: Option<Arc<Bank>>) {
        self.bank = bank;
    }

    pub fn live(&self) -> bool {
        self.bank.is_some()
    }

    /// The world of `keys`, once its thread is done; None: still being built (begun by this ask, if it was not). Handed over once: the
    /// asker keeps it. `what` names the asker in the journal.
    pub fn ask(&mut self, what: &str, keys: &[CellKey]) -> Option<Ground> {
        let bank = self.bank.as_ref()?;
        self.asks += 1;
        if let Some(j) = self.jobs.get_mut(keys) {
            j.1 = self.asks;
            let k = keys.first()?;
            if !crate::journal::ready(&format!("ground-{what}-{:08X}-{}-{}-{}", k.world, k.x, k.y, keys.len()), || j.0.is_finished()) {
                return None;
            }
            let (job, _) = self.jobs.remove(keys).unwrap();
            // (a build that panicked is built here, so its panic is the server's to see, as before)
            return Some(sk_sim::phys::join_build(job).unwrap_or_else(|_| build(bank, keys)));
        }
        if self.jobs.len() >= AT_ONCE {
            let old = self.jobs.iter().min_by_key(|(_, j)| j.1).filter(|(_, j)| self.asks - j.1 > FORGOTTEN).map(|(k, _)| k.clone())?;
            self.jobs.remove(&old);
        }
        let (bank, of) = (bank.clone(), keys.to_vec());
        self.jobs.insert(keys.to_vec(), (std::thread::spawn(move || build(&bank, &of)), self.asks));
        self.begun += 1;
        None
    }

    /// (tests) No build is under way: they wait for the threads, never for a time.
    pub fn all_built(&self) -> bool {
        self.jobs.values().all(|j| crate::journal::ready("ground-all", || j.0.is_finished()))
    }
}
