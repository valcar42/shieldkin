//! (r979) A player's conjured creature is the server's (docs/re/MAGIC.md 6): its game tells the cast (`shieldkin.player cast`), the server makes
//! the creature the spell's effect names (data/summons.txt, tools/re/summons_export.py), runs it on the party's side in the server's fights
//! (fights.rs `summon`) and removes it when its time is up, it dies, its caster casts another past the limit, or its caster is gone.
//! Before, only the caster's own game ran one and no other player saw it.
//!
//! The engine's: the limit (iMaxSummonedCreatures 1, Twin Souls one more; the oldest goes), the seconds (the effect's), the follow band
//! (fSummonedCreatureMinFollowDist 250 / Max 400), the fade (fSummonedCreatureFadeOutSeconds 1.5). Stand-ins, by name:
//!   - it appears beside its caster (APPEARS), not where the caster aims: the cast word has no place;
//!   - its caster leaving the space ends it (the engine's walks through the door after its caster);
//!   - the perks that lengthen a conjuration, and a dual cast, are not applied; Elemental Potency's stronger atronach is not made.

use std::collections::BTreeMap;

pub const LIMIT: usize = 1;
pub const TWIN_SOULS: u32 = 0x000D_5F1C;
pub const FOLLOW_MIN: f32 = 250.0;
pub const FOLLOW_MAX: f32 = 400.0;
pub const FADE: f64 = 1.5;
pub const APPEARS: [f32; 2] = [150.0, 90.0];
/// No quicker than a conjuration's own cast (its effects' cast time).
pub const CAST_GAP: f64 = 0.5;

/// One creature: whose, until when, and when it is taken away once dead.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Summon {
    pub by: u16,
    pub since: f64,
    pub until: f64,
    pub gone_at: Option<f64>,
    pub walking: bool,
}

/// The creature a spell conjures and for how long; None: not a conjuration the server makes.
pub fn of_spell(spell: u32) -> Option<(u32, f64)> {
    static DATA: std::sync::OnceLock<BTreeMap<u32, (u32, f64)>> = std::sync::OnceLock::new();
    DATA.get_or_init(|| parse(include_str!("../data/summons.txt"))).get(&spell).copied()
}

fn parse(text: &str) -> BTreeMap<u32, (u32, f64)> {
    let row = |l: &str| {
        let mut w = l.strip_prefix("S ")?.split_whitespace();
        let mut hex = || u32::from_str_radix(w.next()?, 16).ok();
        let (spell, base) = (hex()?, hex()?);
        Some((spell, (base, w.next()?.parse().ok()?)))
    };
    text.lines().filter_map(row).collect()
}

pub fn limit(perks: Option<&[u32]>) -> usize {
    LIMIT + perks.is_some_and(|p| p.contains(&TWIN_SOULS)) as usize
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn conjure_familiar_makes_the_familiar_for_a_minute() {
        assert_eq!(of_spell(0x640B6), Some((0x640B5, 60.0)));
        assert_eq!(of_spell(0x204C3), Some((0x204C0, 60.0)), "the plain atronach, not Elemental Potency's");
        assert_eq!(of_spell(0x12FCD), None, "Flames conjures nothing");
        assert_eq!((limit(None), limit(Some(&[TWIN_SOULS]))), (1, 2));
    }
}
