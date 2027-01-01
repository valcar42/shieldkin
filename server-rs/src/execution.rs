//! The headsman's block (ExecutionerChoppingBlock, base 0002E8EB): a furniture two actors use at once, the prisoner kneeling and
//! the headsman behind; the engine's paired idle on it decapitates the prisoner (the behaviour graph's `Decapitate` event) and kills
//! him. No script kills him: MQ101QuestScript.OnAnimationEvent(prisoner, "Decapitate") only swaps the crowd's walla markers, and
//! MQ101Scene4 000CD68E phase 41 "Wait for 1st prisoner to die" (GetDead on alias 38) waits for the engine's kill.
//!
//! mq-run round 52 (c32594f3 leg 0, batch-1126-1737): the server held both seats (forcegreet's package seats: the Stormcloak Soldier
//! 000654ED on MQ101PrisonerToChoppingBlock, the Imperial Captain 000654F7 on MQ101FortGuard1SitBlock, both 000AA7CC) before any
//! game's engine sat them; no game ever showed either in the block (server=000AA7CC, every game none), no engine played the kill,
//! and MQ101 stood at 85 for ten minutes. In the runs that passed (c25b3591, 97ff8f6e) the host's engine sat the prisoner first and
//! its kill came 10.6 s after the headsman sat, as a game's death report.
//!
//! The server's rule (a stated stand-in for the paired idle, as host.rs `seated` is for AnimObjectUnequip): once the ledger has two
//! actors seated on one block, the one seated first is the prisoner; `FALLBACK_S` after the second sat, if the prisoner is still on it and
//! alive, the server sends `Decapitate` from him to the scripts watching it and ledgers his death (every game's DeathRelay kills him
//! there, the story's GetDead reads it). A game's own kill first is the same death, once.
//!
//! mq-run round 53: the cause was the server's own scene running ahead of the owner's engine (a SitTarget done by the server's walk
//! clock, a MoveTo onto the block and a held seat before the host's engine sat the prisoner); a game-owned NPC's seat is now its
//! owner's (round 53; no game owns one since r883), so the engine's paired kill plays as before. This rule is only a fallback,
//! off by default (`--block-executions` turns it on), after `FALLBACK_S` with both on the block and no engine's kill reported.

use std::collections::{BTreeMap, BTreeSet};

/// ExecutionerChoppingBlock (Skyrim.esm FURN 0002E8EB): Helgen's MQ101ChoppingBlock 000AA7CC, Solitude's for Roggvir.
pub const EXECUTIONER_BLOCK: u32 = 0x0002_E8EB;
/// From the headsman's seat to the server's stand-in kill: the engine's own kill came 10.6 s after the headsman's seat in c25b3591's
/// leg 0; the fallback waits much longer, so the engine's paired kill is always the normal path.
pub const FALLBACK_S: f64 = 60.0;

#[derive(Default)]
pub struct Blocks {
    /// actors ever seated on a block by the ledger (candidates to read each pass)
    pub seen: BTreeSet<u32>,
    /// block -> the prisoner: the first actor the ledger had on it (kept until he dies, so a flicker of his own fact never makes
    /// the headsman the prisoner)
    first: BTreeMap<u32, u32>,
    /// block -> (headsman, when he sat with the prisoner on it)
    pairs: BTreeMap<u32, (u32, f64)>,
    /// prisoners already put to death (once)
    done: BTreeSet<u32>,
}

/// One kill the block owes: the prisoner, the headsman and the block.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Kill {
    pub prisoner: u32,
    pub headsman: u32,
    pub block: u32,
}

impl Blocks {
    /// One pass. `seats`: each candidate actor's ledgered seat (`furn` fact value) and that fact's sequence number (who sat first);
    /// `is_block`: whether a reference is an executioner's block; `dead`: the ledger's deaths. Returns the kills due now.
    pub fn pass(&mut self, seats: &[(u32, u32, u64)], is_block: impl Fn(u32) -> bool, dead: impl Fn(u32) -> bool, now: f64) -> Vec<Kill> {
        let mut on: BTreeMap<u32, Vec<(u64, u32)>> = BTreeMap::new();
        for &(npc, seat, seq) in seats {
            if seat != 0 && is_block(seat) {
                self.seen.insert(npc);
                on.entry(seat).or_default().push((seq, npc));
            }
        }
        let mut out = Vec::new();
        for (&block, list) in on.iter_mut() {
            list.sort();
            let prisoner = *self.first.entry(block).or_insert(list[0].1);
            if dead(prisoner) || self.done.contains(&prisoner) {
                continue;
            }
            // the headsman: another actor on the block while the prisoner is on it; the clock runs from when he sat
            let on_it = list.iter().any(|x| x.1 == prisoner);
            let Some(headsman) = list.iter().map(|x| x.1).find(|&n| n != prisoner).filter(|_| on_it) else {
                self.pairs.remove(&block);
                continue;
            };
            let e = self.pairs.entry(block).or_insert((headsman, now));
            if e.0 != headsman {
                *e = (headsman, now);
            }
            if now - e.1 >= FALLBACK_S && self.done.insert(prisoner) {
                out.push(Kill { prisoner, headsman, block });
            }
        }
        self.pairs.retain(|b, _| on.contains_key(b));
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const BLOCK: u32 = 0x000A_A7CC;
    const SOLDIER: u32 = 0x0006_54ED;
    const CAPTAIN: u32 = 0x0006_54F7;
    const BENCH: u32 = 0x000C_BB52;

    fn is_block(r: u32) -> bool {
        r == BLOCK
    }

    #[test]
    fn c32594f3_leg0_the_fallback_kills_the_prisoner_fallback_s_after_the_headsman_sits_on_the_block() {
        let mut b = Blocks::default();
        let none = |_: u32| false;
        // 415 s: the server holds the soldier's seat (seq 168); 421 s: the captain's (169); no game ever shows either
        assert!(b.pass(&[(SOLDIER, BLOCK, 168)], is_block, none, 415.0).is_empty(), "one actor on the block: no kill");
        assert!(b.pass(&[(SOLDIER, BLOCK, 168), (CAPTAIN, BLOCK, 169)], is_block, none, 421.0).is_empty());
        assert!(b.pass(&[(SOLDIER, BLOCK, 168), (CAPTAIN, BLOCK, 169)], is_block, none, 480.9).is_empty(), "the engine's kill may still come");
        let k = b.pass(&[(SOLDIER, BLOCK, 168), (CAPTAIN, BLOCK, 169)], is_block, none, 481.0);
        assert_eq!(k, vec![Kill { prisoner: SOLDIER, headsman: CAPTAIN, block: BLOCK }], "the first seated is the prisoner");
        assert!(b.pass(&[(SOLDIER, BLOCK, 168), (CAPTAIN, BLOCK, 169)], is_block, none, 490.0).is_empty(), "once");
        assert!(b.seen.contains(&SOLDIER) && b.seen.contains(&CAPTAIN));
    }

    #[test]
    fn a_games_kill_first_or_the_prisoner_off_the_block_owes_nothing() {
        let mut b = Blocks::default();
        b.pass(&[(SOLDIER, BLOCK, 1), (CAPTAIN, BLOCK, 2)], is_block, |_| false, 0.0);
        assert!(b.pass(&[(SOLDIER, BLOCK, 1), (CAPTAIN, BLOCK, 2)], is_block, |n| n == SOLDIER, 70.0).is_empty(), "already dead");
        let mut b = Blocks::default();
        b.pass(&[(SOLDIER, BLOCK, 1), (CAPTAIN, BLOCK, 2)], is_block, |_| false, 0.0);
        b.pass(&[(SOLDIER, 0, 3), (CAPTAIN, BLOCK, 2)], is_block, |_| false, 5.0);
        assert!(b.pass(&[(SOLDIER, BLOCK, 4), (CAPTAIN, BLOCK, 2)], is_block, |_| false, 61.0).is_empty(), "he got up: the clock starts again");
        let k = b.pass(&[(SOLDIER, BLOCK, 4), (CAPTAIN, BLOCK, 2)], is_block, |_| false, 121.0);
        assert_eq!(k, vec![Kill { prisoner: SOLDIER, headsman: CAPTAIN, block: BLOCK }], "still the first on it, never the headsman");
    }

    #[test]
    fn two_on_any_other_furniture_is_no_execution() {
        let mut b = Blocks::default();
        assert!(b.pass(&[(SOLDIER, BENCH, 1), (CAPTAIN, BENCH, 2)], is_block, |_| false, 0.0).is_empty());
        assert!(b.pass(&[(SOLDIER, BENCH, 1), (CAPTAIN, BENCH, 2)], is_block, |_| false, 100.0).is_empty());
        assert!(b.seen.is_empty());
    }
}
