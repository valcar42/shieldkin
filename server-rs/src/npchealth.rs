//! (r939, 2026-12-21, `SK_SERVER_DEATHS`, default on; 0: off) The server's health for an NPC no fight of the server's has: a
//! villager, a neutral, a calm animal, a kept one (norun.rs). Origin: docs/design/deference-rows.md rows 22 and 18: a player's blow on
//! such an NPC was judged (r887's damage, round 257's crime) and then dropped, so its death existed only in the attacker's game and came
//! back as that game's `kill`, which the server took for every screen.
//!
//! Now every judged blow comes off this record: the full health is the NPC's own record's (loadout.txt by its base at the party's level,
//! the same `loadout::load` a fight uses), and the death at 0 is the server's own fact (main.rs `npc_blow`). The engine's rule
//! (docs/design/ragdoll.md "Bleedout", Actor +0x630BF0: health <= 0 kills unless the actor is essential, +0x1FC bit 18): an essential or
//! protected NPC falls and never dies. The engine's recovery from that fall is NOT decompiled (nothing in docs/re): the share of health
//! it gets up with is the one the server's fights already use (fights.rs `KEPT_SHARE`), a stand-in, not a measured or invented rule.
//!
//! With the switch off nothing is counted and nobody dies here; a game's own word on a death stays refused either way.

use std::collections::BTreeMap;

/// (r939, 12-21) `SK_SERVER_DEATHS`: the server's own health decides the death of an NPC no fight of its has (default on, =0 off).
pub fn on() -> bool {
    std::env::var("SK_SERVER_DEATHS").map_or(true, |v| v != "0")
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Health {
    pub full: f32,
    pub left: f32,
}

/// What a judged blow did.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Struck {
    /// it lives, this much left of its full health
    Hurt { left: f32, full: f32 },
    /// at no health, and the story or its record keeps it: down, up again with this much
    Down { left: f32, full: f32 },
    Dead,
}

#[derive(Debug, Default)]
pub struct Healths {
    npcs: BTreeMap<u32, Health>,
    pub blows: u64,
    pub deaths: u64,
    pub falls: u64,
    /// blows on an NPC the server has no record of (no base, no loadout): counted, nothing taken off, said once each
    pub unknown: BTreeMap<u32, u64>,
    /// a game's word on a death the server has not decided: refused
    pub refused: u64,
}

impl Healths {
    pub fn get(&self, form: u32) -> Option<Health> {
        self.npcs.get(&form).copied()
    }

    /// A blow of `dmg` on `form`, whose record's full health is `full` (read at the first blow only). `keeps`: essential, protected or
    /// the story's (never dead). The record goes with the death: the ledger has it from then on.
    pub fn blow(&mut self, form: u32, dmg: f32, full: impl FnOnce() -> Option<f32>, keeps: bool) -> Option<Struck> {
        if !self.npcs.contains_key(&form) {
            let Some(full) = full().filter(|h| *h > 0.0) else {
                *self.unknown.entry(form).or_default() += 1;
                return None;
            };
            self.npcs.insert(form, Health { full, left: full });
        }
        let h = self.npcs.get_mut(&form)?;
        self.blows += 1;
        h.left -= dmg.max(0.0);
        if h.left > 0.0 {
            return Some(Struck::Hurt { left: h.left, full: h.full });
        }
        if keeps {
            h.left = (h.full * crate::fights::KEPT_SHARE).max(1.0);
            self.falls += 1;
            return Some(Struck::Down { left: h.left, full: h.full });
        }
        self.npcs.remove(&form);
        self.deaths += 1;
        Some(Struck::Dead)
    }

    /// Would a blow of `dmg` take its health to 0 (crime.rs `lethal`)? None: never struck, its record's health decides.
    pub fn lethal(&self, form: u32, dmg: f32) -> Option<bool> {
        self.get(form).map(|h| h.left - dmg.max(0.0) <= 0.0)
    }

    /// A server fight took it, or it died another way, or the story raised it: this record is over. -> its health as a share
    pub fn forget(&mut self, form: u32) -> Option<f32> {
        self.npcs.remove(&form).map(|h| (h.left / h.full).clamp(0.0, 1.0))
    }

    pub fn line(&self) -> String {
        format!(
            "deaths: outside the fights {} blows off the server's health, {} deaths, {} falls (kept), {} NPCs with no record ({} blows), {} games' words on a death refused (r939, SK_SERVER_DEATHS)",
            self.blows, self.deaths, self.falls, self.unknown.len(), self.unknown.values().sum::<u64>(), self.refused
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn r939_three_blows_kill_once_and_a_kept_one_falls() {
        let mut h = Healths::default();
        assert_eq!(h.blow(7, 20.0, || Some(50.0), false), Some(Struck::Hurt { left: 30.0, full: 50.0 }));
        assert_eq!(h.blow(7, 20.0, || panic!("read once"), false), Some(Struck::Hurt { left: 10.0, full: 50.0 }));
        assert_eq!((h.lethal(7, 9.0), h.lethal(7, 10.0), h.lethal(8, 10.0)), (Some(false), Some(true), None));
        assert_eq!(h.blow(7, 20.0, || None, false), Some(Struck::Dead));
        assert!(h.get(7).is_none() && h.deaths == 1);
        assert_eq!(h.blow(8, 999.0, || Some(50.0), true), Some(Struck::Down { left: 12.5, full: 50.0 }), "kept: down, never dead");
        assert_eq!(h.deaths, 1);
        assert_eq!(h.blow(9, 999.0, || None, false), None, "no record: nobody dies on a guess");
        assert_eq!(h.unknown[&9], 1);
    }

    /// The real loadout: a villager (Gerdur's record)
    /// dies when the sum of the server's own blows passes its record's health, and not a blow before.
    #[test]
    fn r939_real_loadout_a_blow_sequence_to_a_kill() {
        use sk_sim::combat::{blow, loadout, presets, Kind};
        let Some(cat) = crate::simhost::loadout_catalog() else {
            panic!("no loadout.txt on this machine: this test needs the real data (SK_CATALOG), it is not a pass without it");
        };
        const GERDUR: u32 = 0x0001_3489; // (Riverwood's miller: an ordinary villager's record)
        let base = 0x0001_347C;
        let t = loadout::load(cat, base, 10, GERDUR as u64).expect("her record's loadout");
        let a = presets::preset("player-iron-sword").expect("the preset");
        let (mut h, mut sum, mut n) = (Healths::default(), 0.0, 0);
        loop {
            let j = blow::judge(&blow::Blow { attacker: &a, attacker_player: true, target: &t, target_player: false, struck: blow::Struck::Melee(Kind::Light), unseen: false, target_blocking: false }, &mut |_| 999);
            assert!(j.damage > 0.0);
            sum += j.damage;
            n += 1;
            let got = h.blow(GERDUR, j.damage, || Some(t.health), false).unwrap();
            assert_eq!(got == Struck::Dead, sum >= t.health, "blow {n}: {sum} of {}", t.health);
            if got == Struck::Dead {
                break;
            }
            assert!(n < 500);
        }
        assert!(n > 1, "one light blow does not kill a villager");
    }
}
