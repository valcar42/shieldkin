//! (r995) The long ways over the ground (storyactors.rs `over_ground`: a walker's way across the open world, a route for every grid cell on
//! it), planned off the tick thread. A walk from Helgen to Solitude's side is 53 such points; planned inside the pass that first asked, every
//! character on every screen stood still for it (2,076,889 triangles in one pass before `SK_ROUTE_ONE_SEARCH`, out/reports/r990/NOTES.md).
//!
//! The plan is a function of the navmesh and the two ends alone, so where it is made changes no way. Which pass it is put in on is a reading of
//! the journal (journal.rs `ready`), like every background build's: a recorded run replays the same. Until it is in, the walker stands where it
//! is, and the games are told that place as any other (storyactors.rs `walk_goal`). A walk's way is begun as the walk begins (simhost.rs
//! `nav_walk_length`). A walk cut short needs its way in that very pass (`cut_place`): it takes the one planned, waits for the one being
//! planned, or plans the one nobody has begun; the way is the same each time, so no reading of the journal is due.
//! Not live (the leg replays, the tests, the switch off) every way is planned where it is asked for, as before.
use crate::gamedata::navmesh::Navmeshes;
use crate::storyactors::ground_way;
use std::cell::RefCell;
use std::collections::BTreeMap;
use std::sync::mpsc::Sender;
use std::sync::{Arc, OnceLock};

/// (r995, 12-24) `SK_WALK_OFF_TICK` (default on; `0`: off): the live server plans no walker's long way over the ground on the tick thread.
pub fn walk_off_tick_on() -> bool {
    std::env::var("SK_WALK_OFF_TICK").map_or(true, |v| v.trim() != "0") // (r995, 12-24) default on; 0: off
}

/// The ways kept, planned or under way; past it the one longest not asked for goes (counted, so a replayed run lets the same one go).
const KEPT: usize = 128;

type Way = Vec<[f32; 3]>;
/// (the worldspace, the two ends' bits)
type Key = (u32, [u32; 3], [u32; 3]);

struct Job {
    world: u32,
    a: [f32; 3],
    b: [f32; 3],
    /// (None inside: its planning panicked; the asker plans it, so the panic is the server's to see)
    way: OnceLock<Option<Way>>,
}

impl Job {
    fn plan(&self, nav: &Navmeshes) -> Option<Way> {
        Some(ground_way(nav, self.world, self.a, self.b))
    }
}

struct Asked {
    job: Arc<Job>,
    /// it was put in: no more readings of the journal
    seen: bool,
    at: u64,
}

#[derive(Default)]
struct Ways {
    /// the planning thread's queue (None: not live)
    to: Option<Sender<Arc<Job>>>,
    jobs: BTreeMap<Key, Asked>,
    asks: u64,
    begun: u64,
}

impl Ways {
    /// The job of `key`, begun if it was not; whether this call began it.
    fn job(&mut self, world: u32, a: [f32; 3], b: [f32; 3]) -> (&mut Asked, bool) {
        let key = (world, a.map(f32::to_bits), b.map(f32::to_bits));
        self.asks += 1;
        let new = !self.jobs.contains_key(&key);
        if new {
            if self.jobs.len() >= KEPT {
                if let Some(old) = self.jobs.iter().min_by_key(|(_, j)| j.at).map(|(k, _)| *k) {
                    self.jobs.remove(&old);
                }
            }
            let job = Arc::new(Job { world, a, b, way: OnceLock::new() });
            if let Some(to) = &self.to {
                let _ = to.send(job.clone()); // (the thread gone: `now` plans it, and `ask` as below)
            }
            self.begun += 1;
            self.jobs.insert(key, Asked { job, seen: false, at: 0 });
        }
        let j = self.jobs.get_mut(&key).unwrap();
        j.at = self.asks;
        (j, new)
    }
}

/// The story's navmesh, and its walkers' long ways over it.
pub struct StoryNav {
    pub mesh: Arc<Navmeshes>,
    ways: RefCell<Ways>,
}

impl std::ops::Deref for StoryNav {
    type Target = Navmeshes;
    fn deref(&self) -> &Navmeshes {
        &self.mesh
    }
}

impl StoryNav {
    pub fn new(mesh: Navmeshes) -> StoryNav {
        StoryNav { mesh: Arc::new(mesh), ways: RefCell::default() }
    }

    /// From now on the ways are planned on a thread of their own, in the order asked for; it ends with the story.
    pub fn go_live(&self) {
        let (to, from) = std::sync::mpsc::channel::<Arc<Job>>();
        let nav = self.mesh.clone();
        std::thread::spawn(move || {
            for job in from {
                job.way.get_or_init(|| std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| job.plan(&nav))).unwrap_or(None));
            }
        });
        self.ways.borrow_mut().to = Some(to);
    }

    pub fn live(&self) -> bool {
        self.ways.borrow().to.is_some()
    }

    /// The way will be asked for: begun, when live.
    pub fn expect(&self, world: u32, a: [f32; 3], b: [f32; 3]) {
        if self.live() {
            self.ways.borrow_mut().job(world, a, b);
        }
    }

    /// The way over the ground from `a` to `b`; None: it is still being planned (begun by this ask, if it was not).
    pub fn ask(&self, world: u32, a: [f32; 3], b: [f32; 3]) -> Option<Way> {
        if !self.live() {
            return Some(ground_way(&self.mesh, world, a, b));
        }
        let mut w = self.ways.borrow_mut();
        let (j, new) = w.job(world, a, b);
        if new {
            return None;
        }
        if !j.seen {
            let done = || j.job.way.get().is_some();
            if !crate::journal::ready(&format!("way-{world:08X}-{:.0}-{:.0}-{:.0}-{:.0}", a[0], a[1], b[0], b[1]), done) {
                return None;
            }
            j.seen = true;
        }
        Some(j.job.way.get().cloned().flatten().unwrap_or_else(|| ground_way(&self.mesh, world, a, b)))
    }

    /// The way, in this pass.
    pub fn now(&self, world: u32, a: [f32; 3], b: [f32; 3]) -> Way {
        if !self.live() {
            return ground_way(&self.mesh, world, a, b);
        }
        let mut w = self.ways.borrow_mut();
        let (j, _) = w.job(world, a, b);
        j.seen = true;
        j.job.way.get_or_init(|| j.job.plan(&self.mesh)).clone().unwrap_or_else(|| ground_way(&self.mesh, world, a, b))
    }

    /// (tests) How many ways were begun, and whether none is under way: they wait for the thread, never for a time.
    pub fn begun(&self) -> (u64, bool) {
        let w = self.ways.borrow();
        (w.begun, w.jobs.values().all(|j| j.job.way.get().is_some()))
    }
}
