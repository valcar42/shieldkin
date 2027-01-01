//! (bosgame tick-cost, 12-23) A MEASURE, never a rule: what one pass of the server's work was made of. A test turns it on for its own
//! thread (`start`, with the clock it is to read: the sim itself has none, tests/lint.rs); from then each `span(kind, what)` on that
//! thread adds its time by that clock, its calls and the work it counted (`work`: nodes expanded, candidates asked, worlds made) to the
//! entry of that name, and `take` hands the pass's entries back and empties them. Off (the default, and always on a thread no test
//! turned on) a span is one thread-local read and nothing is timed.
//! Nothing of it is readable by a rule: the entries only leave through `take`, which the tests and the replay's cost table call.
//!
//! The server's tests give it the calling thread's CPU time (passcost.rs `thread_cpu_ns`): the pass's own work, whatever else the
//! machine runs. `self_ns` is a span's time without the spans inside it, so a pass's entries add up to its measured part.

use std::cell::RefCell;

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Entry {
    pub kind: &'static str,
    pub what: String,
    pub calls: u64,
    /// its time by the log's clock, the spans inside it included (ns)
    pub total_ns: u64,
    /// its time, the spans inside it left out (ns)
    pub self_ns: u64,
    /// the work counted in it (`work`)
    pub work: u64,
}

struct Log {
    /// the time, in ns, by the clock the test gave
    clock: fn() -> u64,
    entries: Vec<Entry>,
    /// the open spans: (the entry, its start, the CPU of the spans closed inside it)
    stack: Vec<(usize, u64, u64)>,
    actor: u32,
}

thread_local! {
    static LOG: RefCell<Option<Log>> = const { RefCell::new(None) };
}

/// This thread's spans are counted from now, timed by `clock` (ns).
pub fn start(clock: fn() -> u64) {
    LOG.with(|l| *l.borrow_mut() = Some(Log { clock, entries: Vec::new(), stack: Vec::new(), actor: 0 }));
}

/// This thread's spans are no longer counted.
pub fn stop() {
    LOG.with(|l| *l.borrow_mut() = None);
}

pub fn on() -> bool {
    LOG.with(|l| l.borrow().is_some())
}

/// The entries since the last `take` (spans still open keep counting into the next), in the order first seen.
pub fn take() -> Vec<Entry> {
    LOG.with(|l| {
        let mut l = l.borrow_mut();
        let Some(log) = l.as_mut() else { return Vec::new() };
        if log.stack.is_empty() {
            return std::mem::take(&mut log.entries);
        }
        // (an open span's entry stays where the stack points at it; the rest are handed over, zeroed)
        let out = log.entries.clone();
        for e in log.entries.iter_mut() {
            (e.calls, e.total_ns, e.self_ns, e.work) = (0, 0, 0, 0);
        }
        out.into_iter().filter(|e| e.calls > 0 || e.work > 0).collect()
    })
}

/// The actor the work from here on is for (0: none): a span's name may ask for it (`actor`).
pub fn set_actor(form: u32) -> u32 {
    LOG.with(|l| l.borrow_mut().as_mut().map_or(0, |log| std::mem::replace(&mut log.actor, form)))
}

pub fn actor() -> u32 {
    LOG.with(|l| l.borrow().as_ref().map_or(0, |log| log.actor))
}

/// Counted work for the innermost open span (nodes expanded, candidates asked, worlds made).
pub fn work(n: u64) {
    LOG.with(|l| {
        if let Some(log) = l.borrow_mut().as_mut() {
            if let Some(&(i, _, _)) = log.stack.last() {
                log.entries[i].work += n;
            }
        }
    });
}

/// A span of work, counted until it drops. `what` is asked only when the log is on.
pub struct Span(bool);

pub fn span(kind: &'static str, what: impl FnOnce() -> String) -> Span {
    if !on() {
        return Span(false);
    }
    let what = what(); // (asked outside the borrow: a name may read the log's actor)
    LOG.with(|l| {
        let mut l = l.borrow_mut();
        let Some(log) = l.as_mut() else { return Span(false) };
        let i = match log.entries.iter().position(|e| e.kind == kind && e.what == what) {
            Some(i) => i,
            None => {
                log.entries.push(Entry { kind, what, ..Entry::default() });
                log.entries.len() - 1
            }
        };
        log.stack.push((i, (log.clock)(), 0));
        Span(true)
    })
}

impl Drop for Span {
    fn drop(&mut self) {
        if !self.0 {
            return;
        }
        LOG.with(|l| {
            let mut l = l.borrow_mut();
            let Some(log) = l.as_mut() else { return };
            let Some((i, t0, inside)) = log.stack.pop() else { return };
            let total = (log.clock)().saturating_sub(t0);
            let e = &mut log.entries[i];
            e.calls += 1;
            e.total_ns += total;
            e.self_ns += total.saturating_sub(inside);
            if let Some(up) = log.stack.last_mut() {
                up.2 += total;
            }
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    thread_local! {
        static NOW: std::cell::Cell<u64> = const { std::cell::Cell::new(0) };
    }
    fn now() -> u64 {
        NOW.get()
    }
    fn pass(ns: u64) {
        NOW.set(NOW.get() + ns);
    }

    #[test]
    fn off_nothing_is_kept_and_on_a_span_inside_another_is_not_counted_twice() {
        {
            let _s = span("a", || unreachable!("the name is not asked for with the log off"));
        }
        assert!(take().is_empty() && !on());
        start(now);
        {
            let _a = span("outer", || "x".into());
            pass(4);
            {
                let _b = span("inner", || format!("{:08X}", actor()));
                work(7);
                pass(6);
            }
            work(1);
            pass(2);
        }
        let got = take();
        stop();
        assert_eq!(got.len(), 2, "{got:?}");
        assert_eq!(got[0], Entry { kind: "outer", what: "x".into(), calls: 1, total_ns: 12, self_ns: 6, work: 1 });
        assert_eq!(got[1], Entry { kind: "inner", what: "00000000".into(), calls: 1, total_ns: 6, self_ns: 6, work: 7 });
        assert!(take().is_empty());
    }
}
