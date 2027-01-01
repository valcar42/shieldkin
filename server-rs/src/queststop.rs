//! (r960, 12-22, roadmap category 1) A quest the server's story holds stopped runs in no player's game.
//!
//! The class: a game carries a quest running that the server's own run has stopped (a save made behind the stop, a start of its own the
//! client's default-deny missed, a stage that started its stopped copy again). The join leaves such a quest's stage and objectives out
//! (main.rs `join_skips_stopped`, mq-run round 108), so nothing ever told that game to stop it: its aliases held their actors, its scenes
//! and packages ran there, and the divergence stood for the whole session.
//!
//! The rule: each game's world report lists the quests that run in it. One the server holds stopped (story.rs `holds_stopped`: it ran here
//! and stopped; never merely "not started yet") in `REPORTS` reports in a row is ordered stopped in that game alone, by the engine's own
//! `Quest.Stop` (what every game is sent when the server stops a quest in play; its stage fragments do not run in a game). Two reports, not
//! one: the stop of a quest the server ended this second is still on its way. Said again `EVERY_S` later while it still runs, `MOST` times
//! until that game's next load or join, then left as a standing divergence, said once. A load puts the save's copy back: it starts anew.
//!
//! Found while tracing build 458's standing lines for MQ101 and MQ101DragonAttack from `m8ck-cave`. Those were NOT this class: the saves
//! have both stopped, and the client's report called a stopped quest running (net/include/sk/net/StageRule.h `Running`).
//!
//! `SK_STOP_HELD_QUESTS=0`: off (the divergence is logged and stands, as before).

use std::collections::BTreeMap;

pub fn on() -> bool {
    // (r960, 12-22) default on; `0`: a game's report of a held-stopped quest running is logged and stands, as before.
    on_from(std::env::var("SK_STOP_HELD_QUESTS").ok().as_deref())
}

pub fn on_from(v: Option<&str>) -> bool {
    !matches!(v.map(str::trim), Some("0" | "off" | "false" | "no"))
}

/// The reports in a row that must have the quest running before the stop is ordered.
pub const REPORTS: u32 = 2;
/// Seconds between two orders for the same quest in the same game.
pub const EVERY_S: f64 = 10.0;
/// The orders one game gets for one quest between two loads.
pub const MOST: u32 = 5;

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Step {
    /// Order the stop in this game (the n-th time).
    Stop { quest: u32, n: u32 },
    /// The game's report has it stopped now, after `n` orders.
    Stopped { quest: u32, n: u32 },
    /// Still running there after `MOST` orders: said once, the divergence stands.
    GaveUp { quest: u32 },
}

#[derive(Clone, Copy, Debug, Default)]
struct Track {
    seen: u32,
    sent: u32,
    at: f64,
    told: bool, // the last order's outcome is not known yet
    gave_up: bool,
}

/// Each game's quests the server holds stopped and its reports have running.
#[derive(Default, Debug)]
pub struct StopOrders {
    tracks: BTreeMap<(u16, u32), Track>,
    pub ordered: u64,
}

impl StopOrders {
    /// Game `game`'s report at `now`: `held` are the quests it has running that the server holds stopped.
    pub fn observe(&mut self, game: u16, now: f64, held: &[u32]) -> Vec<Step> {
        let mut out = Vec::new();
        for (&(_, quest), t) in self.tracks.range_mut((game, 0)..=(game, u32::MAX)) {
            if !held.contains(&quest) {
                t.seen = 0; // (the orders already sent still count: a copy its own engine keeps starting is not stopped for ever)
                if std::mem::take(&mut t.told) {
                    out.push(Step::Stopped { quest, n: t.sent });
                }
            }
        }
        for &quest in held {
            let t = self.tracks.entry((game, quest)).or_default();
            t.seen += 1;
            if t.seen < REPORTS || (t.sent > 0 && now - t.at < EVERY_S) {
                continue;
            }
            if t.sent >= MOST {
                if !std::mem::replace(&mut t.gave_up, true) {
                    out.push(Step::GaveUp { quest });
                }
                continue;
            }
            t.sent += 1;
            t.at = now;
            t.told = true;
            self.ordered += 1;
            out.push(Step::Stop { quest, n: t.sent });
        }
        out
    }

    /// The game left, or loaded a save (which may put its running copy back): from the start.
    pub fn forget(&mut self, game: u16) {
        self.tracks.retain(|&(g, _), _| g != game);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    const Q: u32 = 0x0003_372B;

    #[test]
    fn switch_defaults_on() {
        assert!(on_from(None) && on_from(Some("1")));
        assert!(!on_from(Some("0")) && !on_from(Some("off")));
    }

    #[test]
    fn one_report_is_a_stop_still_on_its_way_two_order_it() {
        let mut o = StopOrders::default();
        assert_eq!(o.observe(1, 0.0, &[Q]), vec![]);
        assert_eq!(o.observe(1, 1.5, &[]), vec![]);
        assert_eq!(o.observe(1, 3.0, &[Q]), vec![], "not in a row");
        assert_eq!(o.observe(1, 4.5, &[Q]), vec![Step::Stop { quest: Q, n: 1 }]);
        assert_eq!(o.observe(2, 4.5, &[Q]), vec![], "each game by its own reports");
        assert_eq!(o.observe(1, 6.0, &[]), vec![Step::Stopped { quest: Q, n: 1 }]);
        assert_eq!(o.observe(1, 7.5, &[]), vec![], "said once");
    }

    #[test]
    fn a_game_that_does_not_stop_it_is_told_again_then_left_and_a_load_starts_anew() {
        let mut o = StopOrders::default();
        let mut run = |o: &mut StopOrders, from: f64| {
            let steps: Vec<Step> = (0..100).flat_map(|k| o.observe(3, from + 1.5 * k as f64, &[Q])).collect();
            let stops = steps.iter().filter(|s| matches!(s, Step::Stop { .. })).count() as u32;
            (stops, steps.iter().filter(|s| matches!(s, Step::GaveUp { .. })).count())
        };
        assert_eq!(run(&mut o, 0.0), (MOST, 1));
        assert_eq!(run(&mut o, 200.0), (0, 0));
        o.forget(3);
        assert_eq!(run(&mut o, 400.0), (MOST, 1));
    }
}
