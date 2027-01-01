//! The server's running time: the clock its own rules' timeouts are measured on (NPC ownership, the world host's first claim, a
//! revive's unbroken hold, the co-op bleedout, a game's silence). It advances with the real clock once per pass of the main loop, but
//! by at most `STEP_CAP` a pass: a pass the machine stalled (a slow sim tick, a busy CPU, a paused process) counts as one step. So a
//! stall of the server itself never makes a game look silent, an owner look stale, or a hold look broken: under load the server
//! decides what it decides when idle, only later. (2026-11-10: an NPC's owner lapsed on a 1 s wall-clock timeout when one pass took
//! longer than that, and the next game's report took the NPC mid-fight: a blow or a revive went to the wrong owner or was refused.)
//!
//! What stays on the real clock: network liveness only, and only where a stall of the server cannot trip it (a transport's round
//! trip, the reconnect grace of a player who is gone, the rendezvous heartbeat). See main.rs where each is used.

/// The most one pass of the main loop adds (seconds). The loop's own cadence is ~5 ms idle and its periodic work runs every 100 ms,
/// so a healthy pass is far below this; a pass that took longer is a stall and counts as this much.
pub const STEP_CAP: f64 = 0.1;

#[derive(Debug, Clone, Default)]
pub struct RunClock {
    t: f64,
    last_real: Option<f64>,
    /// stalls seen (passes longer than `STALL_LOG`), and the longest (seconds): logged in the stats
    pub stalls: u64,
    pub longest: f64,
}

/// A pass at least this long is counted as a stall in the stats.
pub const STALL_LOG: f64 = 0.25;

/// A pass at least this long is printed with its phases (`stall_line`).
pub const STALL_PRINT: f64 = 0.2;

/// (mq-run round 346) The line for a pass of the main loop that took `total` seconds, None under `STALL_PRINT`. `phases`: the
/// seconds in the network's service (its 5 ms wait included) and the messages it handled, the arbitration and state flushes, the
/// sims' tick (the inn's, the streamed regions', the interiors', the story's events from them), the fights and talk; the rest of the
/// pass (the story's tick, the periodic work, the stats) is what is left.
pub fn stall_line(total: f64, phases: &[f64; 4]) -> Option<String> {
    if total < STALL_PRINT {
        return None;
    }
    let names = ["the network and its messages", "the flushes", "the sims' tick", "the fights and talk", "the rest of the pass"];
    let rest = (total - phases.iter().sum::<f64>()).max(0.0);
    let all = [phases[0], phases[1], phases[2], phases[3], rest];
    let worst = (0..5).max_by(|&a, &b| all[a].total_cmp(&all[b])).unwrap();
    let ms = |x: f64| (x * 1000.0).round() as u64;
    Some(format!("tick: stalled {} ms (doing {}: {} ms; network {} flushes {} sims {} fights {} rest {})", ms(total), names[worst], ms(all[worst]), ms(all[0]), ms(all[1]), ms(all[2]), ms(all[3]), ms(all[4])))
}

/// (round 430) Every job of a pass of the main loop, timed on its own. `Job as usize` indexes `JOBS`: its name in the log and
/// the bucket of the `tick: stalled` line it belongs to (0 network, 1 flushes, 2 sims, 3 fights, 4 rest).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(usize)]
pub enum Job {
    NetWait, NetMsgs,
    FlushArb, FlushState, Leveled,
    SimPrep, SimInn, SimStream, SimInteriors, SimNpcs, SimSend, SimEvents, SimSave,
    Fights, FlushTalk,
    Lan, Health, Tiers, GymFixture,
    StoryPrep, StoryCellLoads, StoryRide, StoryActors, StoryAway, StoryDoors, StoryVm, SaveTimers, SaveRuntime, StoryOutcome,
    NpcTriggers, PartyGate, StageReports, Grudges, Clock, Travel, Coop, Claims, Arb, Vote, Talk, Greets, Pause, Stats,
}

pub const N_JOBS: usize = Job::Stats as usize + 1;

pub const JOBS: [(&str, usize); N_JOBS] = [
    ("net_wait", 0), ("net_msgs", 0),
    ("flush_arb", 1), ("flush_state", 1), ("leveled", 1),
    ("sim_prep", 2), ("sim_inn", 2), ("sim_stream", 2), ("sim_interiors", 2), ("sim_npcs", 2), ("sim_send", 2), ("sim_events", 2), ("sim_save", 2),
    ("fights", 3), ("flush_talk", 3),
    ("lan", 4), ("health", 4), ("tiers", 4), ("gym_fixture", 4),
    ("story_prep", 4), ("story_cell_loads", 4), ("story_ride", 4), ("story_actors", 4), ("story_away", 4), ("story_doors", 4), ("story_vm", 4), ("save_timers", 4), ("save_runtime", 4), ("story_outcome", 4),
    ("npc_triggers", 4), ("party_gate", 4), ("stage_reports", 4), ("grudges", 4), ("clock", 4), ("travel", 4), ("coop", 4), ("claims", 4), ("arb", 4), ("vote", 4), ("talk", 4), ("greets", 4), ("pause", 4), ("stats", 4),
];

/// The summary line's period (real seconds).
pub const SUMMARY_SECS: f64 = 60.0;

/// The upper bounds (ms) of the summary's pass-length classes; the last class is `STALL_PRINT` and over.
const CLASSES_MS: [u64; 4] = [10, 50, 100, 200];

/// (round 430) The pass's stopwatch: `lap(job)` gives the time since the last lap to that job. It only ever reads the monotonic clock
/// into its own counters and hands back log lines: nothing of it is readable by the server's rules, so it cannot change a result
/// (`SK_PASS_TIMING=0` turns the laps off; the stall line then has its four phases and no jobs).
#[derive(Debug, Clone)]
pub struct PassTimes {
    on: bool,
    all: bool, // (`SK_PASS_TIMING=all`: the summary lists every job that took time, not its six longest)
    last: std::time::Instant,
    pass: [u64; N_JOBS], // (ns, this pass)
    // the summary's window
    since: std::time::Instant,
    total: [u64; N_JOBS],
    max: [u64; N_JOBS],
    passes: u64,
    stalled: u64,
    stalled_ns: u64,
    longest_ns: u64,
    classes: [u64; 4],
    /// (r933) this thread's CPU time as the pass began (ns)
    cpu0: u64,
    /// (r948) `SK_PASS_HEAVY_MS`: a pass of this much CPU (ns) or more is printed with its parts, stalled or not (0: none)
    heavy: u64,
    /// (r1039, with `heavy` only) this thread's CPU time (ns) at the last lap, and each job's CPU this pass
    cpu_last: u64,
    cpu_pass: [u64; N_JOBS],
}

/// (r933) The CPU time this thread has used (ns; the log's only, as the laps). A stalled pass says it beside its length: its own work, or
/// a machine too busy to run it (the same pass was 1.6 s on the idle game PC and 6 s on a loaded Mac). 0 where the clock is not there.
#[cfg(unix)]
fn thread_cpu_ns() -> u64 {
    #[repr(C)]
    struct Timespec {
        sec: i64,
        nsec: i64,
    }
    extern "C" {
        fn clock_gettime(clock: i32, t: *mut Timespec) -> i32;
    }
    const THREAD_CPU: i32 = if cfg!(target_os = "macos") { 16 } else { 3 };
    let mut t = Timespec { sec: 0, nsec: 0 };
    // SAFETY: a plain read into our own struct (64-bit macOS and Linux: both fields are 8 bytes).
    if unsafe { clock_gettime(THREAD_CPU, &mut t) } != 0 {
        return 0;
    }
    t.sec as u64 * 1_000_000_000 + t.nsec as u64
}

/// (30 Dec) Windows has no `clock_gettime`, and the release's Windows server did not link (first built again on 30 Dec). The measure is
/// the log's only, so there it reads 0: "0 where the clock is not there". Unix builds are unchanged.
#[cfg(not(unix))]
fn thread_cpu_ns() -> u64 {
    0
}

impl PassTimes {
    pub fn new(on: bool) -> Self {
        let now = std::time::Instant::now();
        PassTimes { on, all: false, last: now, pass: [0; N_JOBS], since: now, total: [0; N_JOBS], max: [0; N_JOBS], passes: 0, stalled: 0, stalled_ns: 0, longest_ns: 0, classes: [0; 4], cpu0: thread_cpu_ns(), heavy: 0, cpu_last: 0, cpu_pass: [0; N_JOBS] }
    }

    /// `SK_PASS_TIMING=0` is the off-switch; on by default. `SK_PASS_TIMING=all`: the summary lists every job (a measurement).
    pub fn from_env() -> Self {
        let v = std::env::var("SK_PASS_TIMING").unwrap_or_default();
        let mut p = Self::new(v != "0");
        p.all = v == "all";
        p.heavy = std::env::var("SK_PASS_HEAVY_MS").ok().and_then(|v| v.parse::<u64>().ok()).unwrap_or(0) * 1_000_000; // (r948: a measurement; unset: off)
        PARTS_CPU.with(|c| c.set(p.heavy > 0)); // (r1039: the parts' CPU too, read only for this measurement)
        p
    }

    /// A pass begins: its laps count from here.
    pub fn begin(&mut self) {
        if self.on {
            self.pass = [0; N_JOBS];
            self.last = std::time::Instant::now();
            self.cpu0 = thread_cpu_ns();
            (self.cpu_last, self.cpu_pass) = (self.cpu0, [0; N_JOBS]);
            take_parts();
        }
    }

    /// The time since the last lap (or the pass's start) is `job`'s.
    #[inline]
    pub fn lap(&mut self, job: Job) {
        if self.on {
            let now = std::time::Instant::now();
            self.pass[job as usize] += now.duration_since(self.last).as_nanos() as u64;
            self.last = now;
            if self.heavy > 0 {
                let cpu = thread_cpu_ns();
                self.cpu_pass[job as usize] += cpu.saturating_sub(self.cpu_last);
                self.cpu_last = cpu;
            }
        }
    }

    /// As `lap` with a time given (tests).
    pub fn add(&mut self, job: Job, secs: f64) {
        self.pass[job as usize] += (secs * 1e9) as u64;
    }

    /// The pass is over and took `total` seconds: counted in the summary's window; a pass of `STALL_PRINT` or more returns its line,
    /// the old one (`stall_line`, its four phases and the rest as before, so its readers still parse it) with the three longest jobs
    /// after it: `tick: stalled N ms (doing ...; network a flushes b sims c fights d rest e); top: job x ms, job y ms, job z ms`.
    /// `phases`: the four phases as the loop measured them (used as they are when the laps are off).
    pub fn end(&mut self, total: f64, phases: &[f64; 4]) -> Option<String> {
        if !self.on {
            return stall_line(total, phases);
        }
        let ns = (total * 1e9) as u64;
        self.passes += 1;
        for j in 0..N_JOBS {
            self.total[j] += self.pass[j];
            self.max[j] = self.max[j].max(self.pass[j]);
        }
        let ms = ns / 1_000_000;
        match CLASSES_MS.iter().position(|&c| ms < c) {
            Some(k) => self.classes[k] += 1,
            None => {
                self.stalled += 1;
                self.stalled_ns += ns;
            }
        }
        self.longest_ns = self.longest_ns.max(ns);
        let used = thread_cpu_ns().saturating_sub(self.cpu0);
        let cpu = (used + 500_000) / 1_000_000;
        let parts = take_parts();
        // (r1039, SK_PASS_HEAVY_MS) what the bound judges, by job and by part: a line of its own after the parts' (wall) line
        let by_cpu = if self.heavy > 0 && used >= self.heavy { format!("\ntick: cpu within it: {} | {}", top(&self.cpu_pass, None, 6), parts_cpu(&parts)) } else { String::new() };
        let Some(line) = stall_line(total, phases) else {
            // (r948, SK_PASS_HEAVY_MS) heavy on its own work though under the stall line: the pass a slower or busier machine stalls on
            return (self.heavy > 0 && used >= self.heavy).then(|| format!("pass: heavy: cpu {cpu} ms ({ms} ms); top: {}{}", top(&self.pass, None, 3), parts_line(&parts).map_or(String::new(), |w| format!("\n{w}"))) + &by_cpu);
        };
        let within = parts_line(&parts);
        Some(format!("{line}; top: {}; cpu {cpu} ms{}", top(&self.pass, None, 3), within.map_or(String::new(), |w| format!("\n{w}"))) + &by_cpu)
    }

    /// The window's line when `SUMMARY_SECS` have passed (or `force`: the server's end), and a new window:
    /// `passes: T s: N passes, S of 200 ms or more (X ms, longest L ms); under 10 ms a, 10-50 b, 50-100 c, 100-200 d; busy B ms;
    /// top: job x ms (max m), ...` (six jobs by their total; `busy` is every job but the network's wait).
    pub fn summary(&mut self, force: bool) -> Option<String> {
        if !self.on || self.passes == 0 {
            return None;
        }
        let secs = self.since.elapsed().as_secs_f64();
        if !force && secs < SUMMARY_SECS {
            return None;
        }
        let busy: u64 = (0..N_JOBS).filter(|&j| j != Job::NetWait as usize).map(|j| self.total[j]).sum();
        let l = format!(
            "passes: {:.0} s: {} passes, {} of 200 ms or more ({} ms, longest {} ms); under 10 ms {}, 10-50 {}, 50-100 {}, 100-200 {}; busy {} ms; top: {}",
            secs, self.passes, self.stalled, self.stalled_ns / 1_000_000, self.longest_ns / 1_000_000, self.classes[0], self.classes[1], self.classes[2], self.classes[3], busy / 1_000_000,
            top(&self.total, Some(&self.max), if self.all { N_JOBS } else { 6 })
        );
        let (on, all, heavy) = (self.on, self.all, self.heavy);
        *self = Self::new(on);
        (self.all, self.heavy) = (all, heavy);
        Some(l)
    }

    /// The four phases of the stall line from the laps (seconds): what `stall_line` takes.
    pub fn phases(&self) -> [f64; 4] {
        let mut ph = [0.0; 4];
        for j in 0..N_JOBS {
            if JOBS[j].1 < 4 {
                ph[JOBS[j].1] += self.pass[j] as f64 / 1e9;
            }
        }
        ph
    }
}

/// The `n` longest jobs of `ns` (the network's wait is idleness, not a job: left out), `name x ms` or `name x ms (max m)`.
fn top(ns: &[u64; N_JOBS], max: Option<&[u64; N_JOBS]>, n: usize) -> String {
    let mut order: [usize; N_JOBS] = std::array::from_fn(|j| j);
    order.sort_by(|&a, &b| ns[b].cmp(&ns[a]).then(a.cmp(&b)));
    let mut s = String::new();
    for &j in order.iter().filter(|&&j| j != Job::NetWait as usize).take(n) {
        if !s.is_empty() {
            s.push_str(", ");
        }
        let ms = |x: u64| (x + 500_000) / 1_000_000;
        match max {
            Some(m) => s.push_str(&format!("{} {} ms (max {})", JOBS[j].0, ms(ns[j]), ms(m[j]))),
            None => s.push_str(&format!("{} {} ms", JOBS[j].0, ms(ns[j]))),
        }
    }
    s
}

// (r807, 12-17) The parts of a stalled pass's jobs. `span(name)` times a part of a job (a guard: its time is added when it drops) and
// `add_part` adds one measured otherwise; a pass of STALL_PRINT or more prints its longest parts on a line of its own after its stall line:
// `tick: within it: part x ms, ...` (the stall line itself is unchanged, so simrun's R_STALL reads it as before). As the laps, it only
// reads the monotonic clock into its own counters: nothing of it reaches a rule.
thread_local! {
    static PARTS: std::cell::RefCell<Vec<Part>> = const { std::cell::RefCell::new(Vec::new()) };
    /// (r1039) The parts read this thread's CPU clock too (`SK_PASS_HEAVY_MS` set: a measurement).
    static PARTS_CPU: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

/// A part's name, its length (ns) and its CPU time (ns; 0 when not measured).
type Part = (std::borrow::Cow<'static, str>, u64, u64);

/// The CPU clock as a part begins (0 when the parts' CPU is not measured).
fn part_cpu0() -> u64 {
    if PARTS_CPU.with(|c| c.get()) { thread_cpu_ns() } else { 0 }
}

/// The most parts kept a pass (a pass's own counters stay small).
const MAX_PARTS: usize = 64;

/// A part's time, added to its name's.
pub fn add_part(name: impl Into<std::borrow::Cow<'static, str>>, ns: u64) {
    add_part_cpu(name, ns, 0);
}

fn add_part_cpu(name: impl Into<std::borrow::Cow<'static, str>>, ns: u64, cpu: u64) {
    let name = name.into();
    PARTS.with(|p| {
        let mut p = p.borrow_mut();
        if let Some(e) = p.iter_mut().find(|e| e.0 == name) {
            e.1 += ns;
            e.2 += cpu;
        } else if p.len() < MAX_PARTS {
            p.push((name, ns, cpu));
        }
    });
}

fn take_parts() -> Vec<Part> {
    PARTS.with(|p| std::mem::take(&mut *p.borrow_mut()))
}

/// (r949, `SK_PASS_FLOOR_MS`, default 2, `0` off) The least time from one pass's start to the next's. The loop's wait for the network ends at the
/// first message (ENet), so 200 players' poses, 8,000 a second, each woke a whole pass and the loop's thread was busy 34.5 of 36 s on the game PC
/// whatever a pass cost (suite scale, 22 Dec: 122 %, 123 % after the relay was made cheaper, 113 and 114 % with this floor: still over). What came in the meantime is taken together by
/// the next pass: a message waits 2 ms at most, a ninth of a tick; a pass that takes longer than the floor waits for nothing.
pub fn pass_floor(value: Option<&str>) -> std::time::Duration {
    std::time::Duration::from_millis(value.and_then(|v| v.trim().parse().ok()).unwrap_or(2).min(5))
}

/// (r952, `SK_CROWD_PASS_MS`, default 6, `0` off) The floor grows with the crowd, from `pass_floor` with a party to this at 96 players or more. Every
/// pass ends by sending what it queued, one datagram a player, and on the quiet game PC half of the full loop at 200 players was those sends: about
/// 60,000 a second, five poses in each (out/reports/r952). Poses gathered over 6 ms go in a third as many datagrams; a message waits 6 ms at most, a third of
/// a tick, and only in a crowd: up to 32 players the floor is what it was.
pub fn crowd_ms(value: Option<&str>) -> u32 {
    value.and_then(|v| v.trim().parse().ok()).unwrap_or(6).min(9)
}

/// The floor of this pass with `players` connected.
pub fn crowd_floor(base: std::time::Duration, crowd_ms: u32, players: usize) -> std::time::Duration {
    const CROWD: u32 = 96;
    base.max(std::time::Duration::from_millis(crowd_ms as u64) * (players as u32).min(CROWD) / CROWD)
}

/// (r807's per-message stopwatch, moved here in batch 449 from main.rs's loop, which reads no raw clock: tests/one_clock.rs) Time `f` as a
/// part of the pass named by `name` (made only when it took `min_ns` or more), for the log's `tick: within it:` only.
pub fn timed<R>(min_ns: u64, name: impl FnOnce() -> String, f: impl FnOnce() -> R) -> R {
    let (t, c) = (std::time::Instant::now(), part_cpu0());
    let r = f();
    let ns = t.elapsed().as_nanos() as u64;
    if ns >= min_ns {
        add_part_cpu(name(), ns, if c > 0 { thread_cpu_ns() - c } else { 0 });
    }
    r
}

/// A part of a job, timed until it drops (`span`).
pub struct Span(&'static str, std::time::Instant, u64);

pub fn span(name: &'static str) -> Span {
    Span(name, std::time::Instant::now(), part_cpu0())
}

impl Drop for Span {
    fn drop(&mut self) {
        add_part_cpu(self.0, self.1.elapsed().as_nanos() as u64, if self.2 > 0 { thread_cpu_ns() - self.2 } else { 0 });
    }
}

/// The parts' line: the six longest of 1 ms or more, None without any.
fn parts_line(parts: &[Part]) -> Option<String> {
    let mut v: Vec<&Part> = parts.iter().filter(|p| p.1 >= 1_000_000).collect();
    v.sort_by(|a, b| b.1.cmp(&a.1).then(a.0.cmp(&b.0)));
    (!v.is_empty()).then(|| format!("tick: within it: {}", v.iter().take(6).map(|p| format!("{} {} ms", p.0, (p.1 + 500_000) / 1_000_000)).collect::<Vec<_>>().join(", ")))
}

/// (r1039) The parts by their CPU time, the twenty longest of 1 ms or more (a part holds the parts inside it).
fn parts_cpu(parts: &[Part]) -> String {
    let mut v: Vec<&Part> = parts.iter().filter(|p| p.2 >= 1_000_000).collect();
    v.sort_by(|a, b| b.2.cmp(&a.2).then(a.0.cmp(&b.0)));
    v.iter().take(20).map(|p| format!("{} {:.1} ms", p.0, p.2 as f64 / 1e6)).collect::<Vec<_>>().join(", ")
}

impl RunClock {
    /// `real`: the real clock in seconds (the server's elapsed time). Returns the running time after this pass.
    pub fn step(&mut self, real: f64) -> f64 {
        if let Some(last) = self.last_real {
            let dt = (real - last).max(0.0);
            if dt >= STALL_LOG {
                self.stalls += 1;
                self.longest = self.longest.max(dt);
            }
            self.t += dt.min(STEP_CAP);
        }
        self.last_real = Some(real);
        self.t
    }

    /// The running time now (seconds since the server started, less the stalls).
    pub fn now(&self) -> f64 {
        self.t
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// (r952) The crowd's floor: a party's passes are as they were, a full crowd's 6 ms apart, never past half a tick; 0 is off.
    #[test]
    fn a_crowd_makes_the_passes_wait_and_a_party_does_not() {
        let base = pass_floor(None);
        let ms = |n| crowd_floor(base, crowd_ms(None), n).as_micros();
        assert_eq!([ms(0), ms(3), ms(32), ms(48), ms(96), ms(200)], [2000, 2000, 2000, 3000, 6000, 6000]);
        assert_eq!(crowd_floor(base, crowd_ms(Some("0")), 200), base);
        assert_eq!(crowd_ms(Some("50")), 9);
    }

    #[test]
    fn r949_the_pass_floor_is_two_ms_and_off_at_0() {
        let ms = |v| pass_floor(v).as_millis();
        assert_eq!((ms(None), ms(Some("0")), ms(Some("3")), ms(Some("900")), ms(Some("x"))), (2, 0, 3, 5, 2));
    }

    #[test]
    fn a_stalled_pass_names_its_longest_phase() {
        assert_eq!(stall_line(0.19, &[0.005, 0.0, 0.18, 0.0]), None);
        let l = stall_line(0.78, &[0.005, 0.001, 0.7, 0.004]).unwrap();
        assert!(l.starts_with("tick: stalled 780 ms (doing the sims' tick: 700 ms;"), "{l}");
        assert!(stall_line(0.5, &[0.005, 0.0, 0.01, 0.0]).unwrap().contains("doing the rest of the pass: 485 ms"));
    }

    #[test]
    fn it_follows_the_real_clock_in_healthy_passes() {
        let mut c = RunClock::default();
        let mut real = 0.0;
        c.step(real);
        for _ in 0..200 {
            real += 0.005;
            c.step(real);
        }
        assert!((c.now() - 1.0).abs() < 1e-9, "{}", c.now());
        assert_eq!(c.stalls, 0);
    }

    #[test]
    fn a_stalled_pass_counts_as_one_step() {
        for stall in [0.5, 1.0, 1.5, 2.0] {
            let mut c = RunClock::default();
            c.step(0.0);
            c.step(0.005);
            let before = c.now();
            c.step(0.005 + stall);
            assert!((c.now() - before - STEP_CAP).abs() < 1e-9, "a {stall} s pass added {}", c.now() - before);
            assert_eq!(c.stalls, 1);
            assert!((c.longest - stall).abs() < 1e-9);
        }
    }

    #[test]
    fn a_real_clock_going_back_adds_nothing() {
        let mut c = RunClock::default();
        c.step(5.0);
        c.step(4.0);
        assert_eq!(c.now(), 0.0);
    }

    #[test]
    fn a_stalled_pass_names_its_three_longest_jobs_after_the_old_line() {
        let mut p = PassTimes::new(true);
        p.begin();
        p.add(Job::NetWait, 0.005);
        p.add(Job::StoryVm, 0.3);
        p.add(Job::SaveRuntime, 0.12);
        p.add(Job::SimNpcs, 0.05);
        p.add(Job::Coop, 0.004);
        let ph = p.phases();
        assert_eq!(ph, [0.005, 0.0, 0.05, 0.0]);
        let l = p.end(0.48, &ph).unwrap();
        // the old line whole (its readers' pattern: out/reports/diag_tick_stalls.py), then the jobs
        let (l, cpu) = l.rsplit_once("; cpu ").unwrap(); // (r933: then the pass's CPU time)
        assert!(cpu.ends_with(" ms"), "{cpu}");
        assert_eq!(l, "tick: stalled 480 ms (doing the rest of the pass: 425 ms; network 5 flushes 0 sims 50 fights 0 rest 425); top: story_vm 300 ms, save_runtime 120 ms, sim_npcs 50 ms");
        // a pass under the limit prints nothing and is counted
        p.begin();
        p.add(Job::StoryVm, 0.06);
        assert_eq!(p.end(0.07, &p.phases()), None);
        p.begin();
        p.add(Job::NetWait, 0.005);
        assert_eq!(p.end(0.005, &p.phases()), None);
        let s = p.summary(true).unwrap();
        assert!(s.starts_with("passes: 0 s: 3 passes, 1 of 200 ms or more (480 ms, longest 480 ms); under 10 ms 1, 10-50 0, 50-100 1, 100-200 0; busy 534 ms; top: story_vm 360 ms (max 300), save_runtime 120 ms (max 120), sim_npcs 50 ms (max 50), coop 4 ms (max 4), "), "{s}");
        assert_eq!(p.summary(true), None, "a new window");
    }

    #[test]
    fn the_laps_off_leave_the_old_line() {
        let mut p = PassTimes::new(false);
        p.begin();
        p.lap(Job::StoryVm);
        assert_eq!(p.end(0.78, &[0.005, 0.001, 0.7, 0.004]), stall_line(0.78, &[0.005, 0.001, 0.7, 0.004]));
        assert_eq!(p.summary(true), None);
    }

    #[test]
    fn every_job_has_a_name_and_a_bucket() {
        assert_eq!(JOBS[Job::Stats as usize].0, "stats");
        assert_eq!(JOBS[Job::StoryVm as usize], ("story_vm", 4));
        assert_eq!(JOBS[Job::SimNpcs as usize], ("sim_npcs", 2));
        assert_eq!(JOBS[Job::FlushTalk as usize], ("flush_talk", 3));
        let mut names: Vec<&str> = JOBS.iter().map(|j| j.0).collect();
        names.sort();
        names.dedup();
        assert_eq!(names.len(), N_JOBS);
    }

    /// (r807) A stalled pass's parts: a line of their own after the stall line (which is unchanged), their six longest of 1 ms or more;
    /// a pass under the limit prints none, and the next pass starts with none.
    #[test]
    fn r807_a_stalled_pass_names_its_longest_parts_on_a_line_of_its_own() {
        let mut p = PassTimes::new(true);
        p.begin();
        p.add(Job::Greets, 0.4);
        add_part("greets_pass", 350_000_000);
        add_part("greets_pass", 20_000_000);
        add_part("greets_seats", 30_000_000);
        add_part("tiny", 400_000);
        let l = p.end(0.41, &[0.0; 4]).unwrap();
        let mut lines = l.lines();
        assert!(lines.next().unwrap().starts_with("tick: stalled 410 ms"), "{l}");
        assert_eq!(lines.next(), Some("tick: within it: greets_pass 370 ms, greets_seats 30 ms"));
        assert_eq!(lines.next(), None);
        p.begin();
        add_part("greets_pass", 10_000_000);
        assert!(p.end(0.05, &[0.0; 4]).is_none());
        p.begin();
        p.add(Job::Greets, 0.3);
        let l = p.end(0.3, &[0.0; 4]).unwrap();
        assert!(!l.contains("within"), "{l}");
        {
            let _s = span("spanned");
        }
        assert_eq!(take_parts().len(), 1);
    }

    /// (r933) A stalled pass says its own work's CPU time: a pass that waited did none, a pass that worked did.
    #[test]
    fn r933_a_stalled_pass_says_its_cpu_time() {
        let cpu = |l: String| l.lines().next().unwrap().rsplit_once("; cpu ").and_then(|x| x.1.strip_suffix(" ms")).unwrap().parse::<u64>().unwrap();
        let mut p = PassTimes::new(true);
        p.begin();
        std::thread::sleep(std::time::Duration::from_millis(250));
        assert!(cpu(p.end(0.25, &[0.0; 4]).unwrap()) < 50);
        p.begin();
        let c0 = thread_cpu_ns();
        while thread_cpu_ns() - c0 < 100_000_000 {}
        assert!(cpu(p.end(0.25, &[0.0; 4]).unwrap()) >= 100);
    }
}
