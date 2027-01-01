//! (bench tick-cost, 12-23) A MEASURE, never a rule: the costliest passes of a replayed leg and what each was made of. The replay's
//! loop (legreplay.rs `run`) calls `begin` and `end` round each pass; with the table on for the thread (`start`: a test's, or
//! `start_from_env` under `SK_PASS_COST=1`) the pass's thread CPU and its work log's entries (sk-sim worklog.rs: which actor's path
//! search, which quest's alias fill, which script, which world) are kept for the `KEEP` costliest passes, every pass's entries of the
//! kinds in `EVERY` (each call of the round-walls search) are kept whole, and the leg's totals by kind. Off, `begin` and `end` are one
//! thread-local read each and no clock is read. Nothing of it reaches a rule: it only leaves through `take` and `report`.

use sk_sim::worklog::{self, Entry};
use std::cell::RefCell;
use std::collections::BTreeMap;

/// The costliest passes kept.
pub const KEEP: usize = 10;
/// The kinds whose every call is kept, with the pass's time.
pub const EVERY: [&str; 1] = ["round walls"];
/// (r990) The counted bar of a dear pass: more work of one kind for one actor (or place) in one pass than one whole failed walk's search
/// (`route`'s 4000 triangles). Counted, so it is the same on a loaded machine.
pub const DEAR_WORK: u64 = 4000;
/// The pass-length classes of the summary (ms of thread CPU): under 10, 10-20, 20-50, 50-100, 100 and over.
pub const CLASSES_MS: [u64; 4] = [10, 20, 50, 100];

#[derive(Clone, Debug, Default)]
pub struct Pass {
    /// the replay's time (s) and the pass's number
    pub t: f64,
    pub n: u64,
    pub cpu_ns: u64,
    pub entries: Vec<Entry>,
}

#[derive(Clone, Debug, Default)]
pub struct Table {
    pub passes: u64,
    pub cpu_ns: u64,
    pub classes: [u64; 5],
    /// the `KEEP` costliest, the costliest first
    pub top: Vec<Pass>,
    /// every entry of the kinds in `EVERY`: (the pass's time, the entry)
    pub every: Vec<(f64, Entry)>,
    /// kind -> (calls, self CPU ns, work, the most self CPU in one pass)
    pub kinds: BTreeMap<&'static str, (u64, u64, u64, u64)>,
    /// (r990) (kind, what) -> of the passes over `DEAR_WORK`: how many, the most work in one, its calls and time
    pub dear: BTreeMap<(&'static str, String), (u64, u64, u64, f64)>,
    cpu0: u64,
}

thread_local! {
    static TABLE: RefCell<Option<Table>> = const { RefCell::new(None) };
}

/// The calling thread's CPU time (ns; 0 where the clock is not there): the measure's clock, as runclock.rs's for the pass's stall line.
#[cfg(unix)]
pub fn thread_cpu_ns() -> u64 {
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
pub fn thread_cpu_ns() -> u64 {
    0
}

/// This thread's passes are counted from now (and its work logged).
pub fn start() {
    worklog::start(thread_cpu_ns);
    TABLE.with(|t| *t.borrow_mut() = Some(Table::default()));
}

/// (bench tick-cost, 12-23, `SK_PASS_COST`) default off; 1: `start` here, a measurement of a test's passes (the table a leg prints).
/// Nothing the server does changes with it.
pub fn start_from_env() -> bool {
    let on = std::env::var("SK_PASS_COST").is_ok_and(|v| v == "1");
    if on {
        start();
    }
    on
}

/// The table so far, and the measure off.
pub fn take() -> Option<Table> {
    worklog::stop();
    TABLE.with(|t| t.borrow_mut().take())
}

pub fn begin() {
    TABLE.with(|t| {
        if let Some(t) = t.borrow_mut().as_mut() {
            let _ = worklog::take(); // (what ran between two passes is the driver's, not a pass's)
            t.cpu0 = thread_cpu_ns();
        }
    });
}

pub fn end(now: f64) {
    TABLE.with(|t| {
        let mut t = t.borrow_mut();
        let Some(t) = t.as_mut() else { return };
        let cpu = thread_cpu_ns().saturating_sub(t.cpu0);
        let entries = worklog::take();
        t.passes += 1;
        t.cpu_ns += cpu;
        let ms = cpu / 1_000_000;
        t.classes[CLASSES_MS.iter().position(|&c| ms < c).unwrap_or(4)] += 1;
        let mut by: BTreeMap<&'static str, (u64, u64, u64)> = BTreeMap::new();
        for e in &entries {
            let k = by.entry(e.kind).or_default();
            (k.0, k.1, k.2) = (k.0 + e.calls, k.1 + e.self_ns, k.2 + e.work);
            if e.work > DEAR_WORK {
                let d = t.dear.entry((e.kind, e.what.clone())).or_default();
                d.0 += 1;
                if e.work > d.1 {
                    (d.1, d.2, d.3) = (e.work, e.calls, now);
                }
            }
            if EVERY.contains(&e.kind) {
                t.every.push((now, e.clone()));
            }
        }
        for (kind, (calls, ns, work)) in by {
            let k = t.kinds.entry(kind).or_default();
            (k.0, k.1, k.2, k.3) = (k.0 + calls, k.1 + ns, k.2 + work, k.3.max(ns));
        }
        if t.top.len() < KEEP || t.top.last().is_some_and(|p| cpu > p.cpu_ns) {
            let n = t.passes;
            let at = t.top.iter().position(|p| cpu > p.cpu_ns).unwrap_or(t.top.len());
            t.top.insert(at, Pass { t: now, n, cpu_ns: cpu, entries });
            t.top.truncate(KEEP);
        }
    });
}

/// A test's whole measure: `guard(name)` at its start turns the table on under `SK_PASS_COST=1` (else nothing), and its drop prints the
/// table's lines (`SK_PASS_COST_PARTS`: the parts named per pass, default 8).
pub struct Guard(String);

pub fn guard(name: &str) -> Option<Guard> {
    start_from_env().then(|| Guard(name.to_string()))
}

impl Drop for Guard {
    fn drop(&mut self) {
        let parts = std::env::var("SK_PASS_COST_PARTS").ok().and_then(|v| v.parse().ok()).unwrap_or(8);
        if let Some(t) = take() {
            for l in t.report(&self.0, parts) {
                println!("{l}");
            }
            let (asked, looked) = crate::gamedata::navmesh::route_work_here();
            println!("pass-cost {}: this thread asked {asked} grid routes, whose searches looked at {looked} triangles", self.0);
        }
    }
}

/// (r988) The live server's pass that ends now, under `SK_PASS_COST=1` (main.rs calls `begin` at its start): with `slow` (it was long
/// enough for the `tick: stalled` line) the line naming its `parts` largest parts. Off: None, and nothing is read.
pub fn end_live(now: f64, slow: bool, parts: usize) -> Option<String> {
    if !worklog::on() {
        return None;
    }
    end(now);
    TABLE.with(|t| {
        let t = t.borrow();
        let p = t.as_ref().filter(|_| slow)?.top.iter().find(|p| p.t == now)?;
        Some(format!("tick: made of: {}", p.parts(parts)))
    })
}

fn ms(ns: u64) -> String {
    format!("{:.1}", ns as f64 / 1e6)
}

impl Pass {
    /// Its CPU and its `parts` largest parts by their own CPU.
    fn parts(&self, parts: usize) -> String {
        let mut es: Vec<&Entry> = self.entries.iter().collect();
        es.sort_by(|a, b| b.self_ns.cmp(&a.self_ns).then(a.kind.cmp(b.kind)).then(a.what.cmp(&b.what)));
        let named: u64 = es.iter().map(|e| e.self_ns).sum();
        let what: Vec<String> = es.iter().take(parts).filter(|e| e.self_ns >= 100_000).map(|e| {
            format!("{}{}{} {} ms{}{}", e.kind, if e.what.is_empty() { "" } else { " " }, e.what, ms(e.self_ns), if e.calls > 1 { format!(" x{}", e.calls) } else { String::new() }, if e.work > 0 { format!(" work {}", e.work) } else { String::new() })
        }).collect();
        format!("cpu {} ms (named {} ms): {}", ms(self.cpu_ns), ms(named), what.join("; "))
    }
}

impl Table {
    /// The table's lines for `name` (a leg): the summary, the costliest passes each with its `parts` largest parts by their own CPU,
    /// every call of the kinds in `EVERY`, and the totals by kind.
    pub fn report(&self, name: &str, parts: usize) -> Vec<String> {
        let c = &self.classes;
        let mut out = vec![format!(
            "pass-cost {name}: {} passes, {} ms of thread CPU; under 10 ms {}, 10-20 {}, 20-50 {}, 50-100 {}, 100 and over {}",
            self.passes, ms(self.cpu_ns), c[0], c[1], c[2], c[3], c[4]
        )];
        for (i, p) in self.top.iter().enumerate() {
            out.push(format!("pass-cost {name}: #{} t {:.2} s pass {}: {}", i + 1, p.t, p.n, p.parts(parts)));
        }
        for (t, e) in &self.every {
            out.push(format!("pass-cost {name}: every {}: t {t:.2} s {} cpu {} ms work {} calls {}", e.kind, e.what, ms(e.total_ns), e.work, e.calls));
        }
        let mut dear: Vec<_> = self.dear.iter().collect();
        dear.sort_by(|a, b| b.1 .1.cmp(&a.1 .1).then(a.0.cmp(b.0)));
        for ((kind, what), (passes, work, calls, t)) in dear {
            out.push(format!("pass-cost {name}: dear {kind} {what}: work {work} in one pass ({calls} calls, t {t:.2} s), {passes} passes over {DEAR_WORK}"));
        }
        let mut kinds: Vec<_> = self.kinds.iter().collect();
        kinds.sort_by(|a, b| b.1 .1.cmp(&a.1 .1));
        for (kind, (calls, ns, work, most)) in kinds {
            out.push(format!("pass-cost {name}: kind {kind}: {} ms own CPU in {calls} calls, work {work}, most in one pass {} ms", ms(*ns), ms(*most)));
        }
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn burn(ms: u64) {
        let t0 = thread_cpu_ns();
        while thread_cpu_ns() - t0 < ms * 1_000_000 {}
    }

    #[test]
    fn the_costliest_passes_are_kept_in_order_with_their_parts_and_off_nothing_is() {
        begin();
        end(0.0);
        assert!(take().is_none(), "off: no table");
        start();
        for n in 0..14u64 {
            begin();
            let _g = worklog::span("round walls", || format!("{n:08X}"));
            worklog::work(n);
            burn(if n == 5 { 12 } else if n == 9 { 6 } else { 1 });
            drop(_g);
            end(n as f64);
        }
        let t = take().expect("on: a table");
        assert!(!worklog::on());
        assert_eq!((t.passes, t.top.len(), t.every.len()), (14, KEEP, 14));
        assert_eq!((t.top[0].n, t.top[1].n), (6, 10), "the costliest first");
        assert!(t.top.windows(2).all(|w| w[0].cpu_ns >= w[1].cpu_ns));
        assert_eq!(t.top[0].entries[0].work, 5);
        assert_eq!(t.kinds["round walls"].0, 14);
        assert_eq!(t.kinds["round walls"].2, (0..14).sum::<u64>());
        assert!(t.classes[1] >= 1 && t.classes.iter().sum::<u64>() == 14, "{:?}", t.classes);
        let lines = t.report("x", 3);
        assert!(lines[1].contains("#1 t 5.00 s pass 6") && lines[1].contains("round walls 00000005"), "{}", lines[1]);
    }
}
