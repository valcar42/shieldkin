//! story.log: every event of the server's scripts, one line each (main.rs `story_outcome`).
use std::io::Write;

/// (r1136, 12-29) `SK_STORY_LOG_ONE_WRITE` (default on; 0: off, as before): an outcome's lines are handed to the system in one write. Off, a `writeln!`
/// on the bare file is four of them a line (the time, the space, the event, the line's end), and the first join of a new game has 1,475 lines in one
/// pass: 5,900 system calls inside `new_game_outcome` (14 ms on the game PC, 134-172 ms on the test bench). The file is the same to the byte.
pub fn one_write_on() -> bool {
    std::env::var("SK_STORY_LOG_ONE_WRITE").map_or(true, |v| v.trim() != "0") // (r1136, 12-29) default on; 0: off
}

/// One line for each event, stamped `t` (the story clock).
pub fn write<'a>(f: &mut impl Write, t: f64, events: impl Iterator<Item = &'a String>, one: bool) -> std::io::Result<()> {
    if one {
        let text: String = events.map(|e| format!("{t:.3} {e}\n")).collect();
        if !text.is_empty() {
            f.write_all(text.as_bytes())?;
        }
    } else {
        for e in events {
            writeln!(f, "{t:.3} {e}")?;
        }
    }
    f.flush()
}

#[cfg(test)]
mod tests {
    use super::*;

    struct Counted(Vec<u8>, usize);
    impl Write for Counted {
        fn write(&mut self, b: &[u8]) -> std::io::Result<usize> {
            self.1 += 1;
            self.0.extend_from_slice(b);
            Ok(b.len())
        }
        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }

    #[test]
    fn a_new_games_events_are_one_write_and_the_same_bytes() {
        let events: Vec<String> = (0..1475).map(|i| format!("stage Quest{i} 10 by a.script")).collect();
        let run = |one: bool| {
            let mut f = Counted(Vec::new(), 0);
            write(&mut f, 0.5, events.iter(), one).unwrap();
            f
        };
        let (each, once) = (run(false), run(true));
        assert_eq!(each.0, once.0, "the same file");
        assert!(each.1 >= 4 * 1475, "{} writes a line at a time", each.1);
        assert_eq!(once.1, 1, "one write for the pass");
        let mut none = Counted(Vec::new(), 0);
        write(&mut none, 0.5, [].iter(), true).unwrap();
        assert_eq!(none.1, 0, "nothing said, nothing written");
    }
}
