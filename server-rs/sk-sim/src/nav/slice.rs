//! (r1122, 12-29, `SK_PATH_SLICE`) A path search too long for one tick is paused and goes on in the next ones, to the same path.
//! Default 8000 triangles; 0: every search is made whole in the tick that asks, as before.
//! Origin: leg 00 whole on g5 (batch-1229-0852): `tick: stalled 1748 ms` as the party came out of Helgen's cave. MQ101's end gave General Tullius
//! 000198BA back, his package sends him to Solitude, and that one search looks at 647,658 triangles (it finds the way: 2,817 points).
//! The engine paths on a worker thread and the actor waits with his path `Computing` (docs/re/AI.md 7.1); so does he here. By count, not by time:
//! a replay pauses where the live server did. A request may look at a slice of triangles when it is made, so every ordinary path is there in the
//! tick that asked, as before; of those not done, one goes on each brain update, the one that asked first.
//!
//! How it goes on: the route is asked again with the same ends over the same navmesh; the searches it had finished are remembered
//! (`Work::done`), the one it stood in goes on from its open list (`Work::at`).
use super::astar::{Found, Place, Saved};
use std::cell::{Cell, RefCell};

pub const DEFAULT: u32 = 8_000;

pub fn slice() -> u32 {
    static ENV: std::sync::OnceLock<u32> = std::sync::OnceLock::new();
    SET.get().unwrap_or_else(|| *ENV.get_or_init(|| std::env::var("SK_PATH_SLICE").ok().and_then(|v| v.trim().parse().ok()).unwrap_or(DEFAULT)))
}
thread_local! {
    static SET: Cell<Option<u32>> = const { Cell::new(None) };
    /// the brain update under way: whose turn it is to go on, and who is left waiting
    static UPDATE: RefCell<Option<(Option<u32>, Vec<u32>)>> = const { RefCell::new(None) };
    static NOW: RefCell<Option<Now>> = const { RefCell::new(None) };
}
/// Tests: `SK_PATH_SLICE` for this thread alone (None: the environment's).
pub fn set_slice(v: Option<u32>) {
    SET.set(v);
}

/// Which search it is: its ends, its limit and how many crossings are penalised.
pub(super) type Key = (Place, Place, Option<([f32; 3], f32)>, usize);

/// What a route's searches have done so far.
#[derive(Clone, Default)]
pub struct Work {
    pub(super) done: Vec<(Key, Found)>,
    pub(super) at: Option<(Key, Saved)>,
    reach: Vec<(Key, bool)>,
}

pub(super) struct Now {
    pub(super) work: Work,
    pub(super) k: usize,
    pub(super) left: u32,
    pub(super) out: bool,
    fresh: u32,
}

/// A brain update begins: `turn` may go on with its search. Requests made outside one are not sliced (a fight's).
pub fn begin(turn: Option<u32>) {
    UPDATE.with(|u| *u.borrow_mut() = (slice() > 0).then_some((turn, Vec::new())));
}
/// It is over: who still waits.
pub fn end() -> Vec<u32> {
    UPDATE.with(|u| u.borrow_mut().take()).map_or(Vec::new(), |u| u.1)
}
pub fn may_pause() -> bool {
    UPDATE.with(|u| u.borrow().is_some())
}
pub fn my_turn(id: u32) -> bool {
    UPDATE.with(|u| u.borrow().as_ref().is_some_and(|u| u.0 == Some(id)))
}
pub fn waits(id: u32) {
    UPDATE.with(|u| if let Some(u) = u.borrow_mut().as_mut() { u.1.push(id) });
}

/// `f`, whose searches may look at one slice of triangles in all; None: it is not done, and `work` holds how far it is.
pub fn run<T>(work: &mut Work, f: impl FnOnce() -> T) -> Option<T> {
    NOW.with(|n| *n.borrow_mut() = Some(Now { work: std::mem::take(work), k: 0, left: slice(), out: false, fresh: 0 }));
    let r = f();
    let now = NOW.with(|n| n.borrow_mut().take()).expect("set above");
    *work = now.work;
    (!now.out).then_some(r)
}

/// The slice is used up: what is being asked now is thrown away and asked again.
pub fn out() -> bool {
    NOW.with(|n| n.borrow().as_ref().is_some_and(|n| n.out))
}

/// For the work log: the triangles looked at in this tick (`whole`, when nothing is sliced).
pub(super) fn fresh(whole: u32) -> u32 {
    NOW.with(|n| n.borrow_mut().as_mut().map_or(whole, |n| std::mem::take(&mut n.fresh)))
}

/// The triangle search of a sliced route: what it found before, or `go` on from where it stood for as many triangles as are left.
/// `go` gives the result, or what to go on from, and how many triangles it looked at.
pub(super) fn search(key: Key, go: impl FnOnce(Option<Saved>, u32) -> (Result<Found, Saved>, u32)) -> Option<Found> {
    let (from, left) = NOW.with(|n| {
        let mut n = n.borrow_mut();
        let n = n.as_mut()?;
        if n.out {
            return Some((Err(true), 0));
        }
        let k = n.k;
        n.k += 1;
        match n.work.done.get(k) {
            Some((was, _)) if *was == key => return Some((Err(false), k as u32)),
            Some(_) => n.work.done.truncate(k), // (a door was locked meanwhile: another way from here)
            None => {}
        }
        Some((Ok(n.work.at.take().filter(|a| a.0 == key).map(|a| a.1)), n.left))
    })?;
    let from = match from {
        Ok(from) => from,
        Err(true) => return Some(Found { complete: false, steps: vec![super::astar::Step { mesh: key.0.mesh, tri: key.0.tri, pos: key.0.pos }], edges: Vec::new(), expanded: 0 }),
        Err(false) => return NOW.with(|n| n.borrow().as_ref().map(|n| n.work.done[left as usize].1.clone())),
    };
    let (r, used) = go(from, left);
    NOW.with(|n| {
        let mut n = n.borrow_mut();
        let n = n.as_mut().expect("as above");
        n.left -= used.min(n.left);
        n.fresh += used;
        match r {
            Ok(f) => {
                n.work.done.push((key, f.clone()));
                Some(f)
            }
            Err(saved) => {
                n.out = true;
                n.work.at = Some((key, saved));
                Some(Found { complete: false, steps: vec![super::astar::Step { mesh: key.0.mesh, tri: key.0.tri, pos: key.0.pos }], edges: Vec::new(), expanded: 0 })
            }
        }
    })
}
pub(super) fn sliced() -> bool {
    NOW.with(|n| n.borrow().is_some())
}

/// reach.rs's answer, once for each place asked about.
pub(super) fn reach(key: Key, ask: impl FnOnce() -> bool) -> bool {
    if let Some(r) = NOW.with(|n| n.borrow().as_ref().and_then(|n| n.work.reach.iter().find(|x| x.0 == key).map(|x| x.1))) {
        return r;
    }
    let r = ask();
    NOW.with(|n| if let Some(n) = n.borrow_mut().as_mut() { n.work.reach.push((key, r)) });
    r
}
