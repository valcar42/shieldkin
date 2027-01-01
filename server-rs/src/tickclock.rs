//! (round 442) The story's cadence: which story steps the main loop runs, and at what time, for a given wall-clock reading.
//!
//! The owner's decision (2026-12-07): one replicated clock, same inputs give the same results, no wall-clock value feeds game state.
//! The wall clock may only decide WHEN the loop runs; WHAT a step computes must not depend on it. `WallCadence` is the rule main.rs
//! used before: a story step whenever 100 ms of wall time have passed, at the wall time of the pass that ran it, so a slow pass made
//! one late, long step and two runs of one scenario stepped the story at different times (tests/one_clock.rs showed it).
//! Since step 2 the story steps on `ServerClock`'s ticks; `WallCadence` only paces the gym fixture (a test harness).

/// main.rs's story cadence before the one clock: one step when more than `WALL_STEP` wall seconds passed since the last, timed by
/// the wall reading of the pass that runs it.
pub const WALL_STEP: f64 = 0.1;

#[derive(Debug, Clone, Default)]
pub struct WallCadence {
    last: f64,
}

impl WallCadence {
    /// The story steps this pass runs at the wall reading `wall` (seconds since start): their times.
    pub fn steps(&mut self, wall: f64) -> Vec<f64> {
        if wall - self.last > WALL_STEP {
            self.last = wall;
            vec![wall]
        } else {
            Vec::new()
        }
    }
}

/// The server's ticks a second: sk-sim's tick rate (simhost `TICK_HZ`), so the story's time and the sim's are one count.
pub const TICK_HZ: u64 = 54;
/// A story step every this many ticks (92.6 ms; main.rs ran one every 100 ms of wall time plus the pass that noticed it).
pub const STORY_EVERY: u64 = 5;
/// The most ticks one pass of the main loop runs (two seconds, as simhost `advance`): a server that fell further behind catches up
/// over the next passes, never dropping a tick.
pub const CATCH_UP: u64 = 108;
/// (r933, 21 Dec) `SK_CATCH_UP_SPREAD` (default on; 0: off, `CATCH_UP` a pass as before): a server that fell behind catches up at most
/// this many ticks a pass (half a second), so the players' messages are taken between: 108 ticks of Helgen's NPCs were 0.7-1.0 s of work in
/// one pass, 4.7 s on a Mac with a fifth of a core to give. Every owed tick still runs, in order, each as it would on an idle machine.
pub const CATCH_UP_SPREAD: u64 = 27;

/// The most ticks one pass runs now (`CATCH_UP_SPREAD` or `CATCH_UP`).
pub fn catch_up() -> u64 {
    static V: std::sync::OnceLock<u64> = std::sync::OnceLock::new();
    *V.get_or_init(|| if std::env::var("SK_CATCH_UP_SPREAD").map_or(true, |v| v != "0") { CATCH_UP_SPREAD } else { CATCH_UP }) // (r933, 21 Dec) SK_CATCH_UP_SPREAD: on by default, =0 off
}

/// The seconds of tick `tick` on the server's clock.
pub fn secs(tick: u64) -> f64 {
    tick as f64 / TICK_HZ as f64
}

/// Whether tick `tick` runs a story step.
pub fn story_step(tick: u64) -> bool {
    tick % STORY_EVERY == 0
}

/// (round 442) The one server clock: a tick counter that only the main loop advances, one tick at a time. Every rule reads its time
/// from here (`now`); the wall clock is read only to decide how many ticks the loop owes (`target`: pacing). A pass that ran late
/// runs the owed ticks one by one (at most `CATCH_UP` a pass), so each tick and each story step computes what it would on an idle
/// machine.
#[derive(Debug, Clone)]
pub struct ServerClock {
    tick: u64,
    epoch: f64,
    /// (r645) the time scale N: game seconds a real second (1 = real time; `--time-scale`, gym A/B runs only)
    scale: f64,
}

impl Default for ServerClock {
    fn default() -> ServerClock {
        ServerClock::with_epoch(0.0)
    }
}

/// (r645) The time scale's bounds: never slower than real time, at most 8 (the fidelity rule allows N <= the games' pacing rate / 30).
pub const SCALE_MAX: f64 = 8.0;

/// (r645) A time scale as the server takes it: a number in [1, SCALE_MAX], else None (the flag refused, the run stays at 1).
pub fn parse_scale(v: &str) -> Option<f64> {
    v.trim().parse::<f64>().ok().filter(|n| n.is_finite() && (1.0..=SCALE_MAX).contains(n))
}

impl ServerClock {
    /// (round 446) A clock that started at the Unix time `epoch` (main.rs `unix_stamp()`, read once at start: the persisted wall
    /// stamp). Only `unix()` uses it.
    pub fn with_epoch(epoch: f64) -> ServerClock {
        ServerClock { tick: 0, epoch, scale: 1.0 }
    }

    /// (r645) Runs the clock at `n` game seconds a real second (validated by `parse_scale`; 1 is real time).
    pub fn with_scale(mut self, n: f64) -> ServerClock {
        self.scale = n;
        self
    }

    pub fn scale(&self) -> f64 {
        self.scale
    }

    /// (round 446) The clock's time on the Unix scale: the start stamp plus the ticks run. Game time (clock.rs: time of day and the
    /// calendar), the VM's game clock, trips, quest items, grants, errands, the economy and the Realm's records all read this, so a
    /// campaign's game time is a pure function of its saved `clock <days>` line and the tick count, whatever the loop's pacing.
    pub fn unix(&self) -> f64 {
        self.epoch + self.now()
    }

    /// `unix()` in whole seconds.
    pub fn unix_secs(&self) -> u64 {
        self.unix() as u64
    }

    pub fn tick(&self) -> u64 {
        self.tick
    }

    /// The clock's time in seconds (the story's, the timers', every rule's).
    pub fn now(&self) -> f64 {
        secs(self.tick)
    }

    /// Pacing: the tick the loop may run to at the wall reading `wall` (seconds since start): every tick the wall clock owes, at
    /// most `catch_up` past the current one.
    pub fn target(&self, wall: f64) -> u64 {
        // (r645) at time scale N the wall owes N x the ticks, and a pass may catch up N x as many (x 1.0 and x 1: exactly today's)
        let cap = catch_up() * self.scale.ceil() as u64;
        ((wall.max(0.0) * self.scale * TICK_HZ as f64) as u64).clamp(self.tick, self.tick + cap)
    }

    /// One tick forward: the new tick.
    pub fn step(&mut self) -> u64 {
        self.tick += 1;
        self.tick
    }
}

/// (round 446, plan step 5) Where a network event goes in a pass's batch (`input_order`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum InputSlot {
    /// a connection (and anything not a player's input): first, so a new peer exists before its hello
    Arrive,
    /// a player's input, by its player number
    Input(u16),
    /// a disconnection: last, so a peer's final messages are applied before it leaves
    Leave,
}

/// (round 446, plan step 5) The order a pass's network events take effect in, at the tick boundary where the pass applies them
/// (main.rs stamps each with `ServerClock::now()` of that tick): arrivals, then the players' inputs by player number, each player's
/// in the order it sent them (the sort is stable and the transport keeps one peer's order: its sequence), then departures. So the
/// same inputs give the same ledger whatever order the network interleaved them in (tests/one_clock.rs).
pub fn input_order<E>(mut batch: Vec<E>, slot: impl Fn(&E) -> InputSlot) -> Vec<E> {
    batch.sort_by_key(|e| slot(e));
    batch
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_same_ticks_however_the_passes_group_them() {
        // passes of 5 ms, of 100 ms, and with a 3 s stall: the story steps land on the same ticks
        let steps = |dt: &dyn Fn(usize) -> f64| {
            let (mut c, mut wall, mut out, mut i) = (ServerClock::default(), 0.0, Vec::new(), 0);
            while c.tick() < 540 {
                let target = c.target(wall);
                while c.tick() < target {
                    let t = c.step();
                    if story_step(t) && t <= 540 {
                        out.push(t);
                    }
                }
                wall += dt(i);
                i += 1;
            }
            out
        };
        let a = steps(&|_| 0.005);
        assert_eq!(a, steps(&|_| 0.1));
        assert_eq!(a, steps(&|i| if i == 3 { 3.0 } else { 0.005 }));
        assert_eq!(a.len(), 108);
    }

    #[test]
    fn a_stall_is_caught_up_over_passes_never_dropped() {
        let mut c = ServerClock::default();
        assert_eq!(c.target(10.0), catch_up());
        let target = c.target(10.0);
        while c.tick() < target {
            c.step();
        }
        assert_eq!(c.target(10.0), 2 * catch_up());
        assert_eq!(c.target(0.0), c.tick()); // never backwards
    }

    #[test]
    fn a_time_scale_runs_n_ticks_a_real_tick_and_one_is_todays_clock() {
        // (r645) at N the wall owes N x 54 ticks a second: 1 s of real time is N s of the server's time (sim, story, timers)
        let run = |n: f64, wall_end: f64| {
            let mut c = ServerClock::default().with_scale(n);
            let mut wall = 0.0;
            let mut passes = Vec::new();
            while wall < wall_end {
                wall += 0.005;
                let t = c.target(wall);
                while c.tick() < t {
                    c.step();
                }
                passes.push(c.tick());
            }
            (c.now(), passes)
        };
        for n in [2.0, 3.0] {
            let (secs, _) = run(n, 2.0);
            assert!((secs - 2.0 * n).abs() <= 1.0 / TICK_HZ as f64 + 1e-9, "N={n}: 2 real s ran {secs} s of the clock");
        }
        // N=1 is byte-for-byte today's clock: the same tick on every pass as the default clock's
        let today = {
            let mut c = ServerClock::default();
            let mut wall = 0.0;
            let mut passes = Vec::new();
            while wall < 2.0 {
                wall += 0.005;
                let t = c.target(wall);
                while c.tick() < t {
                    c.step();
                }
                passes.push(c.tick());
            }
            passes
        };
        assert_eq!(run(1.0, 2.0).1, today);
        // a stalled pass at N=3 still catches up the owed ticks in at most a few passes, never dropping one
        let mut c = ServerClock::default().with_scale(3.0);
        let t = c.target(2.0);
        assert!(t - c.tick() >= 2 * catch_up(), "the catch-up cap grows with N: {t}");
        // the flag's bounds
        assert_eq!(parse_scale("2"), Some(2.0));
        assert_eq!(parse_scale("1"), Some(1.0));
        assert_eq!(parse_scale("0.5"), None);
        assert_eq!(parse_scale("9"), None);
        assert_eq!(parse_scale("fast"), None);
        assert_eq!(parse_scale("NaN"), None);
        let _ = c.step();
    }
}
