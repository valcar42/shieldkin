//! (r1125, 12-29, `SK_NPC_SWING_LENGTH`) How long a creature's attack holds it before the next: its own clips' length, by race.
//!
//! combat.rs `timing` frees every attacker at the human graph's AttackWinStart (0.83 s / the weapon's speed, measured on the player). Bodies
//! with their own skeleton have no such window: their attack state ends at `attackStop`, sent when the clip ends, and their clips' speed is
//! bound to nothing (the human ones' is, to the weapon's). npc_swings.txt is read from the game's graphs and clips by tools/re/npc_swings.py,
//! which has the format. A race with no line there (every human one, and those not read) keeps the window it had: `hold` is 0 for it.
use crate::combat::{Class, Kind, Weapon};
use std::collections::{BTreeMap, BTreeSet};
use std::sync::OnceLock;

const TABLE: &str = include_str!("../npc_swings.txt");

#[derive(Default)]
struct Swings {
    /// (race, weapon class of the table) -> seconds a blow: (normal, power)
    rows: BTreeMap<(u32, &'static str), (f32, f32)>,
    greatswords: BTreeSet<u32>,
}

fn table() -> &'static Swings {
    static T: OnceLock<Swings> = OnceLock::new();
    T.get_or_init(|| {
        let mut t = Swings::default();
        let hex = |s: &str| u32::from_str_radix(s, 16).ok();
        for line in TABLE.lines() {
            let w: Vec<&'static str> = line.split_whitespace().collect();
            match w.as_slice() {
                ["S", race, _, class, light, power, ..] => {
                    let (l, p) = (light.parse::<f32>().ok(), power.parse::<f32>().ok());
                    // (a race with only one sort of attack makes the sim's other sort with it too)
                    if let (Some(r), Some(l), Some(p)) = (hex(race), l.or(p), p.or(l)) {
                        t.rows.insert((r, *class), (l, p));
                    }
                }
                ["G", forms @ ..] => t.greatswords.extend(forms.iter().filter_map(|f| hex(f))),
                _ => {}
            }
        }
        t
    })
}

/// Seconds from the start of an attack of `kind` before a body of `race` may start another; 0: the table has no word on it.
pub fn hold(race: u32, weapon: &Weapon, kind: Kind) -> f32 {
    let t = table();
    let class = match weapon.class {
        Class::Unarmed => "h2h",
        Class::OneHand | Class::Dagger => "1hm",
        Class::TwoHand if t.greatswords.contains(&weapon.form) => "gs",
        Class::TwoHand => "2hm",
        Class::Bow | Class::Staff => return 0.0,
    };
    let Some(&(light, power)) = t.rows.get(&(race, class)).or_else(|| t.rows.get(&(race, "any"))) else { return 0.0 };
    match kind {
        Kind::Light => light,
        Kind::Power => power,
        Kind::Bash | Kind::PowerBash => 0.0,
    }
}

pub fn on() -> bool {
    static ENV: OnceLock<bool> = OnceLock::new();
    // (r1125, 12-29) SK_NPC_SWING_LENGTH: default on; 0: creatures swing on the player's window. Origin: whole leg 05c (batch-1229-1411),
    // Restless Draugr 00039770 landed a blow about every 0.83 s and wiped the party twice with one other; its clips take 1.5 to 2.7 s
    SET.get().unwrap_or_else(|| *ENV.get_or_init(|| std::env::var("SK_NPC_SWING_LENGTH").map_or(true, |v| v != "0")))
}
thread_local! {
    static SET: std::cell::Cell<Option<bool>> = const { std::cell::Cell::new(None) };
}
/// Tests: `SK_NPC_SWING_LENGTH` for this thread alone (None: the environment's).
pub fn set(v: Option<bool>) {
    SET.set(v);
}
