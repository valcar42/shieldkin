//! (r899) Combat barks: when an NPC says a combat line, decompiled from SkyrimVR 1.4.15 (docs/re/AI.md 14.11; the reads are in
//! out/reports/r899/g_cdlg.txt and g_cdcallers.txt). The line itself is the Story Manager's (category, subtype) pick
//! (`dialogue::story_pick`, SE 31725), as for a Hello; this module is only the gate in front of it.
//!
//! - **SayCombatDialogue** (0x1407940F0, SE 43467; args: actor, target, category, subtype, force, the combat controller): nothing with
//!   bDisableCombatDialogue:Combat, no actor, or the actor not flagged +0x1FC bit 13; nothing while its voice plays unless `force`.
//!   A per-subtype timer (a `(last, wait)` pair, the time now minus `last` must exceed `wait`): Attack, PowerAttack, Bash and Block
//!   share the actor's combat state +0x2C; Bleedout +0x3C, Taunt +0x34, Flee +0x44; AvoidThreat and AllyKilled the combat group's
//!   (+0x48, +0x40); the detection category's (5, 55..65) the group's +0x58 + 8 (sub - 55). Hit (29) and Death (33) have none. Then the
//!   listener's distance (the audio listener within the dialogue voice's max distance x fCombatDialogue<sub>DistanceMult); then the
//!   Story Manager's pick (none: nothing, the timer untouched); then the timer restarts: `last` now, `wait` uniform in the
//!   subtype's [Min, Max]ElapsedTime (SE 14109).
//! - **Attack / PowerAttack / Bash** (0x1406B3200, SE 41354, the attack's swing): Bash when the actor's state +0xC0 is 0x6 << 28, else
//!   PowerAttack for a power attack, else Attack; the target is the attack's.
//! - **Hit** (0x14062F270, SE 37633, the victim's hit handling): said (forced) by the victim at its attacker when it is not in
//!   dialogue, its voice not playing, and the blow's damage over its health is above fCombatSpeakHitThreshold or a draw passes
//!   fCombatSpeakHitChance (SE 26009).
//! - **Death** (0x1406582A0, SE 38352 from Actor::Kill): (3, 33) once per actor (its process +0x46B), queued behind a playing line
//!   (SE 38354): no timer, no distance.
//!
//! Settings: Skyrim.esm sets fCombatDialogueAttackMin/MaxElapsedTime 5 / 10, fCombatSpeakHitThreshold 0.01, fCombatSpeakHitChance 0.01;
//! the rest are the exe's (fCombatDialogueBashDistanceMult 0.33 and so on, below).
use crate::ai::engine_rng::{mt_range, mt_unit};
use crate::rng::Rolls;

pub const CAT_COMBAT: u8 = 3;
pub const SUB_ATTACK: u16 = 26;
pub const SUB_POWER_ATTACK: u16 = 27;
pub const SUB_BASH: u16 = 28;
pub const SUB_HIT: u16 = 29;
pub const SUB_DEATH: u16 = 33;
pub const SUB_BLOCK: u16 = 35;

/// The combat barks the server says (r899): the subtypes `CombatBarks` gates.
pub const SERVER_SAID: &[u16] = &[SUB_ATTACK, SUB_POWER_ATTACK, SUB_BASH, SUB_HIT, SUB_DEATH];

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct BarkSettings {
    /// fCombatDialogueAttackMinElapsedTime / Max (Skyrim.esm 5 / 10): the Attack timer's redraw
    pub attack_min: f32,
    pub attack_max: f32,
    /// fCombatSpeakHitThreshold, fCombatSpeakHitChance (Skyrim.esm 0.01, 0.01)
    pub hit_threshold: f32,
    pub hit_chance: f32,
}

pub const BARKS: BarkSettings = BarkSettings { attack_min: 5.0, attack_max: 10.0, hit_threshold: 0.01, hit_chance: 0.01 };

/// fCombatDialogue<sub>DistanceMult (the exe's values; Skyrim.esm sets none): the listener's reach for the subtype, as a share of the
/// dialogue voice's max distance (SE 43467: the pointer table 0x141EB1550 indexed by subtype 26..37). 1.0 outside that range.
pub fn distance_mult(sub: u16) -> f32 {
    match sub {
        26 | 28 | 35 => 0.33,
        27 | 29 => 0.5,
        31 | 36 | 37 => 0.75,
        _ => 1.0,
    }
}

/// The subtype's timer slot in SE 43467 (None: the subtype has no timer).
fn slot(sub: u16) -> Option<usize> {
    match sub {
        26 | 27 | 28 | 35 => Some(0),
        _ => None,
    }
}

/// One NPC's combat-dialogue timers (its combat state's `(last, wait)` pairs; only the Attack slot is server-said yet) and its
/// once-only Death line (process +0x46B).
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct CombatBarks {
    pub last: [f32; 1],
    pub wait: [f32; 1],
    pub started: [bool; 1],
    pub death_said: bool,
}

impl CombatBarks {
    /// SE 43467's timer test at time `now` (s): false while the subtype's last line is younger than its wait (`now - last <= wait`).
    pub fn may(&self, sub: u16, now: f32) -> bool {
        if sub == SUB_DEATH {
            return !self.death_said;
        }
        match slot(sub) {
            Some(i) => !self.started[i] || now - self.last[i] > self.wait[i],
            None => true,
        }
    }

    /// A line of `sub` began at `now`: the subtype's timer restarts with a fresh wait (SE 14109 over the subtype's [Min, Max]).
    pub fn said(&mut self, s: &BarkSettings, sub: u16, now: f32, rolls: &mut Rolls) {
        if sub == SUB_DEATH {
            self.death_said = true;
        }
        if let Some(i) = slot(sub) {
            self.started[i] = true;
            self.last[i] = now;
            self.wait[i] = mt_range(rolls, s.attack_min, s.attack_max);
        }
    }
}

/// SE 37633's Hit test (the voice and dialogue gates are the caller's): damage over health above the threshold, else a draw under
/// fCombatSpeakHitChance.
pub fn hit_says(s: &BarkSettings, damage: f32, health: f32, rolls: &mut Rolls) -> bool {
    if health > 0.0 && damage / health > s.hit_threshold {
        return true;
    }
    mt_unit(rolls) < s.hit_chance
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::rng::stream;

    fn rolls(t: u64) -> Rolls {
        Rolls { seed: 1, entity: 0x1234, stream: stream::AI, tick: t, n: 0 }
    }

    #[test]
    fn r899_attack_waits_5_to_10_s_and_shares_its_timer_with_bash() {
        let mut c = CombatBarks::default();
        assert!(c.may(SUB_ATTACK, 0.0));
        c.said(&BARKS, SUB_ATTACK, 1.0, &mut rolls(1));
        let w = c.wait[0];
        assert!((5.0..=10.0).contains(&w), "{w}");
        assert!(!c.may(SUB_ATTACK, 1.0 + w));
        assert!(!c.may(SUB_BASH, 1.0 + w * 0.5), "Bash shares +0x2C");
        assert!(c.may(SUB_POWER_ATTACK, 1.0 + w + 0.01));
        assert!(c.may(SUB_HIT, 1.5), "Hit has no timer");
    }

    #[test]
    fn r899_death_is_said_once() {
        let mut c = CombatBarks::default();
        assert!(c.may(SUB_DEATH, 0.0));
        c.said(&BARKS, SUB_DEATH, 0.0, &mut rolls(1));
        assert!(!c.may(SUB_DEATH, 100.0));
    }

    #[test]
    fn r899_a_hit_over_a_hundredth_of_health_always_barks() {
        assert!(hit_says(&BARKS, 2.0, 100.0, &mut rolls(1)));
        let n = (0..2000).filter(|&t| hit_says(&BARKS, 0.5, 100.0, &mut rolls(t))).count();
        assert!(n < 60, "a light hit barks about 1 in 100: {n}");
    }

    #[test]
    fn r899_distance_mults() {
        assert_eq!(distance_mult(SUB_ATTACK), 0.33);
        assert_eq!(distance_mult(SUB_HIT), 0.5);
        assert_eq!(distance_mult(SUB_DEATH), 1.0);
    }
}
