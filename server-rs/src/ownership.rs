//! Who may own an NPC (docs/design/npc-authority.md). A game reports the actors its engine simulates and the server
//! keeps one owner per actor. m9k7yy: Bjorn's game claimed Brelas (an embassy NPC the story had touched) three
//! seconds after the host's first-claim window, ran its own copy of the embassy party, killed him there, and the
//! host never knew. So an owner must be able to simulate the actor (its player is in the actor's space and near it),
//! and the world host keeps the actors the story touched while it owns them and is in that space (an actor the host
//! does not report is nobody's if the others are barred too: qMQ202az, Drahff, simulated by every game on its own AI). Gated by `--npc-claim-space`.

/// Units: an actor 3D-loaded around a player is within the loaded grid (about 5 exterior cells).
pub const CLAIM_RADIUS: f32 = 16000.0;

// (r883) `Claim` and `may_own` (the claim space and the world host's hold on a story-touched NPC, row ownership::claim::host-owns-story)
// are gone with main.rs's game-run path: no game owns an NPC (norun.rs).

/// (mq-run round 135) Whether a game's report of an actor can be where the batch says: a game's NPC batch carries one space, its
/// player's (client Npcs.cpp `Sample`: `batch.space = SpaceOf(player)`), and every actor its engine has 3D for goes in it. An actor
/// more than CLAIM_RADIUS (the loaded grid) from that player in the same space is not in that space at all: it is in another one the
/// engine keeps loaded (High Hrothgar's interior around a player in its courtyard), and its position is that interior's. Leg 10 on
/// 0eea10c5 (batch-1130-0746): Freya's game, her player in Tamriel 0000003C, reported Arngeir in High Hrothgar 00087764 (his chair
/// 0002FCB7 at (-2213, -697, -896)) as Tamriel; the story took him there (Model::set_live_positions), 73k units from MQ204's marker
/// 000B3A10, and MQ204ClearSkiesScene 0003C1AD's phase 8 waited 684 s on the walk's clock. True with the player's place unknown.
pub fn in_batch_space(player_space: u32, batch_space: u32, player_pos: [f32; 3], npc_pos: [f32; 3]) -> bool {
    if player_space == 0 || player_space != batch_space {
        return true;
    }
    let (dx, dy, dz) = (player_pos[0] - npc_pos[0], player_pos[1] - npc_pos[1], player_pos[2] - npc_pos[2]);
    dx * dx + dy * dy + dz * dz <= CLAIM_RADIUS * CLAIM_RADIUS
}

/// An owner that has not reported its actor for this long (seconds of the server's running time, runclock.rs) has stopped simulating
/// it, and the next game to report it takes it. Running time, not the wall clock: a pass of the server that stalled for longer (a
/// slow tick under load) once made every owner look stale and handed NPCs to whichever game's report was read first after it.
pub const OWNER_STALE: f64 = 1.0;
/// An actor nobody has owned yet (just enabled, just loaded) is the world host's to claim first for this long (running time): another
/// game's report of it waits (m6h/m6i: the story enabled Alduin in every game at stage 100; Bjorn's game reported him first and owned
/// him for 1.3 s, the host's Alduin was driven as his replica meanwhile and, handed back, never flew to the tower).
pub const HOST_FIRST: f64 = 3.0;

/// The owner's last report is older than OWNER_STALE (never reported: stale).
pub fn stale(last_report: Option<f64>, now: f64) -> bool {
    last_report.is_none_or(|t| now - t > OWNER_STALE)
}

/// What the server knows of an actor and its reporter when one game's batch names it.
#[derive(Debug, Clone, Copy)]
pub struct Report {
    pub me: u16,
    pub me_lagging: bool,
    pub owner: u16,               // 0: nobody
    pub owner_lagging: bool,      // the owner's connection is bad (or it has gone)
    pub last_report: Option<f64>, // the owner's last report of it (running time)
    pub first_seen: f64,          // the first report of it by anyone (running time)
    pub host: u16,
    pub host_healthy: bool, // a world host other than the reporter, whose connection is good
    pub now: f64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Take {
    /// the reporter owns it: its entry is relayed
    Keep,
    /// the reporter takes it over from `from` (0: nobody owned it)
    Take { from: u16 },
    /// nobody owns it and the world host has the first claim for a while: dropped, the reporter noted
    WaitForHost,
    /// another game is its authority: dropped
    Drop,
}

/// One report's decision (main.rs NPC_BATCH). The owner keeps an actor unless it goes quiet (OWNER_STALE of running time) or lags
/// while this reporter is healthy; the world host takes it back whenever its own connection is good; a lagging reporter takes nothing.
pub fn decide(r: &Report) -> Take {
    if r.owner == 0 && r.host_healthy && r.now - r.first_seen < HOST_FIRST {
        return Take::WaitForHost;
    }
    if r.owner == r.me {
        return Take::Keep;
    }
    let takeover = !r.me_lagging && (r.owner == 0 || stale(r.last_report, r.now) || r.me == r.host || r.owner_lagging);
    if takeover {
        Take::Take { from: r.owner }
    } else {
        Take::Drop
    }
}

/// (strict.rs guard 4, the owner's decision 2026-12-07) A story NPC (a running quest's alias holds it) is never handed from one game's
/// engine to another's: when its owner goes quiet or lags, or the world host would take it back, the server holds it (every screen
/// keeps it still at its last server-known place) instead of letting a second game's engine run it. `strict` off
/// (SK_STRICT_STORY_HOLD=0): `decide`'s verdict stands. A first claim (nobody owned it) is not a hand-over.
pub fn hold_story_npc(t: Take, story_npc: bool, strict: bool) -> Take {
    match t {
        Take::Take { from } if from != 0 && story_npc && strict => Take::Drop,
        t => t,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_story_npc_is_held_not_handed_when_its_owner_goes_quiet() {
        let r = Report { me: 2, owner: 1, host: 1, last_report: Some(0.0), now: 5.0, first_seen: 0.0, host_healthy: true, me_lagging: false, owner_lagging: false };
        let t = decide(&r);
        assert_eq!(t, Take::Take { from: 1 }, "the quiet owner's NPC goes to #2 by the old rule");
        assert_eq!(hold_story_npc(t.clone(), true, true), Take::Drop, "a story NPC is held by the server");
        assert_eq!(hold_story_npc(t.clone(), false, true), t, "any other NPC: as before");
        assert_eq!(hold_story_npc(t.clone(), true, false), t, "off-switch");
        assert_eq!(hold_story_npc(Take::Take { from: 0 }, true, true), Take::Take { from: 0 }, "a first claim is no hand-over");
    }
    use crate::runclock::RunClock;

    /// (mq-run round 135) leg 10's numbers: Freya's player in High Hrothgar's courtyard, Arngeir's interior chair in her batch
    #[test]
    fn an_actor_in_another_loaded_space_is_not_in_the_batchs() {
        let freya = [56846.0, -37199.0, 23765.0];
        assert!(!in_batch_space(0x3C, 0x3C, freya, [-2212.7, -697.3, -896.0]), "the interior's chair, 73k off, is not Tamriel's");
        assert!(in_batch_space(0x3C, 0x3C, freya, [56376.2, -37359.2, 23714.7]), "Arngeir at the word's marker is");
        assert!(in_batch_space(0x3C, 0x3C, freya, [56846.0 + 15000.0, -37199.0, 23765.0]), "inside the loaded grid is");
        assert!(in_batch_space(0, 0x3C, freya, [-2212.7, -697.3, -896.0]), "the player's place unknown: taken as before");
        assert!(in_batch_space(0x87764, 0x3C, freya, [-2212.7, -697.3, -896.0]), "a batch from another space than the last pose: as before");
    }

    /// Two games report the same actor, the owner (#1, the world host) and #2, each every 50 ms, and the server's passes read them in
    /// turn; at `stall_at` one pass takes `stall` seconds (both games' reports queue meanwhile and are read in the next pass, #2's
    /// first). Returns every hand-over (real time, from, to), decided on the running clock (`run`) or on the wall clock (the old rule).
    fn handovers(stall_at: f64, stall: f64, run: bool) -> Vec<(f64, u16, u16)> {
        let mut clock = RunClock::default();
        let (mut owner, mut last, mut first) = (0u16, None::<f64>, None::<f64>);
        let mut out = Vec::new();
        let (mut real, mut stalled) = (0.0f64, false);
        while real < 6.0 {
            let mut step = 0.05;
            if !stalled && real >= stall_at {
                stalled = true;
                step = stall; // this pass took this long: nothing was read meanwhile
            }
            real += step;
            let now_run = clock.step(real);
            let now = if run { now_run } else { real };
            for me in [2u16, 1] {
                let f = *first.get_or_insert(now);
                let r = Report { me, me_lagging: false, owner, owner_lagging: false, last_report: last, first_seen: f, host: 1, host_healthy: me != 1, now };
                match decide(&r) {
                    Take::Keep => last = Some(now),
                    Take::Take { from } => {
                        if from != 0 {
                            out.push((real, from, me));
                        }
                        owner = me;
                        last = Some(now);
                    }
                    Take::WaitForHost | Take::Drop => {}
                }
            }
        }
        out
    }

    #[test]
    fn a_stalled_server_pass_hands_no_npc_over() {
        for stall in [0.5, 1.0, 1.25, 1.5, 2.0] {
            assert_eq!(handovers(2.0, stall, true), vec![], "a {stall} s pass, running time");
        }
        // the old rule, for the record: a pass over OWNER_STALE on the wall clock handed the NPC to the game read first, then back
        let old = handovers(2.0, 1.5, false);
        assert!(old.iter().any(|h| h.1 == 1 && h.2 == 2) && old.iter().any(|h| h.1 == 2 && h.2 == 1), "{old:?}");
    }

    #[test]
    fn an_owner_that_really_goes_quiet_loses_its_npc_after_a_second_of_running_time() {
        // #2 owns it (no host); its game stops reporting at t=1 while #3 keeps reporting: #3 has it once 1 s of running time passed
        let mut clock = RunClock::default();
        let (mut owner, mut last) = (0u16, None::<f64>);
        let mut taken_at = None;
        let mut real = 0.0;
        while real < 4.0 {
            real += 0.05;
            let now = clock.step(real);
            for me in [2u16, 3] {
                if me == 2 && real > 1.0 {
                    continue;
                }
                let r = Report { me, me_lagging: false, owner, owner_lagging: false, last_report: last, first_seen: 0.0, host: 0, host_healthy: false, now };
                match decide(&r) {
                    Take::Keep => last = Some(now),
                    Take::Take { from } => {
                        if from == 2 && taken_at.is_none() {
                            taken_at = Some(real);
                        }
                        owner = me;
                        last = Some(now);
                    }
                    _ => {}
                }
            }
        }
        let at = taken_at.expect("handed over");
        assert!((1.9..2.15).contains(&at), "handed over at {at}");
        assert_eq!(owner, 3);
    }

    #[test]
    fn the_hosts_first_claim_counts_running_time() {
        // a new actor #2 reports first; a 2 s stall must not end the host's first-claim window early
        let base = Report { me: 2, me_lagging: false, owner: 0, owner_lagging: false, last_report: None, first_seen: 0.0, host: 1, host_healthy: true, now: 0.0 };
        let mut clock = RunClock::default();
        clock.step(0.0);
        for k in 1..=20 {
            clock.step(k as f64 * 0.05); // 1 s of healthy passes
        }
        let now = clock.step(3.0); // then a 2 s pass
        assert!(now < HOST_FIRST, "{now}");
        assert_eq!(decide(&Report { now, ..base }), Take::WaitForHost);
        assert_eq!(decide(&Report { now: HOST_FIRST + 0.01, ..base }), Take::Take { from: 0 });
        assert_eq!(decide(&Report { me: 1, host_healthy: false, ..base }), Take::Take { from: 0 }, "the host itself");
    }

    #[test]
    fn the_host_and_lag_rules_are_as_before() {
        let r = Report { me: 2, me_lagging: false, owner: 3, owner_lagging: false, last_report: Some(9.9), first_seen: 0.0, host: 1, host_healthy: true, now: 10.0 };
        assert_eq!(decide(&r), Take::Drop, "a fresh owner keeps it");
        assert_eq!(decide(&Report { owner_lagging: true, ..r }), Take::Take { from: 3 }, "a lagging owner loses it to a healthy reporter");
        assert_eq!(decide(&Report { owner_lagging: true, me_lagging: true, ..r }), Take::Drop, "a lagging reporter takes nothing");
        assert_eq!(decide(&Report { me: 1, host_healthy: false, ..r }), Take::Take { from: 3 }, "the world host takes it back");
        assert_eq!(decide(&Report { me: 3, ..r }), Take::Keep);
        assert_eq!(decide(&Report { last_report: Some(8.9), ..r }), Take::Take { from: 3 }, "a quiet owner loses it");
    }
}
