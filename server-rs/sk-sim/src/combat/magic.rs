//! (r971) The damage spells the loadout export leaves out (`dmg=-`: concentration and area spells), by the engine's rules
//! (docs/re/MAGIC.md 2, 3 and 10):
//! - a stream (concentration) fires a projectile every PROJ `relaunch_interval` (+0xF4), and each one that touches brings
//!   magnitude x that interval (the factor `+0x63C240` reads for the ward; measured 16.05 a second for Frostbite's 8 at Novice
//!   x2), so a stream held on a target does its magnitude a second;
//! - an actor touched again while the effect lingers: `ActiveEffect +0x540EA0` -> `+0x3D0EB0`: with `left` seconds of the
//!   effect left and less than the taper duration D, magnitude x weight x (left / D)^curve a second. Fire has weight 0.3 and
//!   curve 2: the burn is magnitude x 0.3 x D / 3 in all;
//! - the caster's perk entry 0x1D (Augmented Flames / Frost / Shock) multiplies the magnitude (`+0x540820`), resistance after.
//!
//! The numbers are the records' (SPEL, MGEF, PROJ: combat.json), as shouts.rs has its words'. A spell in neither the
//! loadout nor RULES does no damage by a game's word: it is refused by name (REFUSED, or "unknown").

use super::Element;

/// One spell's damage effect. `relaunch` 0: fire and forget (`magnitude` is the whole hit), else a stream's interval (s).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Rule {
    pub form: u32,
    pub name: &'static str,
    pub magnitude: f32,
    pub element: Element,
    pub relaunch: f32,
    /// the PROJ's range (units)
    pub range: f32,
    /// the MGEF taper's duration (s); only fire's has a weight that does anything
    pub taper: f32,
}

const fn stream(form: u32, name: &'static str, magnitude: f32, element: Element, relaunch: f32, range: f32) -> Rule {
    Rule { form, name, magnitude, element, relaunch, range, taper: if matches!(element, Element::Fire) { 0.1 } else { 0.0 } }
}
const fn area(form: u32, name: &'static str, magnitude: f32, element: Element, range: f32) -> Rule {
    Rule { form, name, magnitude, element, relaunch: 0.0, range, taper: if matches!(element, Element::Fire) { 2.0 } else { 0.0 } }
}

pub const RULES: [Rule; 22] = [
    stream(0x0001_2FCD, "Flames", 8.0, Element::Fire, 0.175, 768.0),
    stream(0x0007_D996, "FlamesLeftHand", 8.0, Element::Fire, 0.175, 768.0),
    stream(0x000C_969A, "FlamesRightHand", 8.0, Element::Fire, 0.175, 768.0),
    stream(0x0007_E881, "crAtronachFlameFlames", 8.0, Element::Fire, 0.175, 768.0),
    stream(0x0401_FF2D, "DLC2crSprigganBurntFlames", 20.0, Element::Fire, 0.175, 768.0),
    stream(0x0002_B96B, "Frostbite", 8.0, Element::Frost, 0.15, 768.0),
    stream(0x0003_4C58, "FrostbiteLeftHand", 8.0, Element::Frost, 0.15, 768.0),
    stream(0x000C_969D, "FrostbiteRightHand", 8.0, Element::Frost, 0.15, 768.0),
    stream(0x0002_DD2A, "Sparks", 8.0, Element::Shock, 0.15, 1024.0),
    stream(0x0004_0001, "SparksLeftHand", 8.0, Element::Shock, 0.15, 1024.0),
    stream(0x000C_96A1, "SparksRightHand", 8.0, Element::Shock, 0.15, 1024.0),
    area(0x0001_C789, "Fireball", 40.0, Element::Fire, 10000.0),
    area(0x0007_D997, "FireballLeftHand", 40.0, Element::Fire, 10000.0),
    area(0x000B_B969, "FireballRightHand", 40.0, Element::Fire, 10000.0),
    area(0x0004_5F9C, "IceStorm", 40.0, Element::Frost, 2048.0),
    area(0x000A_1992, "IceStormLeftHand", 40.0, Element::Frost, 2048.0),
    area(0x000B_B96A, "IceStormRightHand", 40.0, Element::Frost, 2048.0),
    area(0x0004_5F9D, "ChainLightning", 40.0, Element::Shock, 3000.0),
    area(0x0007_D99C, "ChainLightningLeftHand", 40.0, Element::Shock, 3000.0),
    area(0x000B_B96B, "ChainLightningRightHand", 40.0, Element::Shock, 3000.0),
    area(0x0009_0353, "crAtronachStormChainLightning", 60.0, Element::Shock, 3000.0),
    area(0x0010_EE3A, "crAtronachStormPCChainLightning", 30.0, Element::Shock, 3000.0),
];

/// Damage spells the server does not port, by name, with why: a strike with one is refused.
pub const REFUSED: [(u32, &str, &str); 6] = [
    (0x0007_E8E5, "LightningStorm", "a master spell's held cast is not ported"),
    (0x0007_A82B, "FireStorm", "a self-centred blast with a distance fall-off that is not ported"),
    (0x0002_B38A, "FrostCloakDmg", "a cloak's area pulse is not ported"),
    (0x000A_041F, "crSprigganConcentration", "poison: the sim's resistances have no PoisonResist"),
    (0x0010_90FB, "crSprigganMatronConcentration", "poison: the sim's resistances have no PoisonResist"),
    (0x0201_3B7E, "crSprigganEarthMotherConcentration", "poison: the sim's resistances have no PoisonResist"),
];

pub fn rule(form: u32) -> Option<&'static Rule> {
    RULES.iter().find(|r| r.form == form)
}

/// Why the server refuses a strike with `form`: its name and the missing rule.
pub fn refused(form: u32) -> (&'static str, &'static str) {
    REFUSED.iter().find(|r| r.0 == form).map_or(("unknown", "no damage rule for it in the server's data"), |r| (r.1, r.2))
}

/// Perk entry 0x1D on a Destruction spell: Augmented Flames / Frost / Shock (x1.25; the second rank x1.5, the first's
/// condition is that the second is not there).
pub fn augment(perks: &[u32], element: Element) -> f32 {
    let (one, two) = match element {
        Element::Fire => (0x0005_81E7, 0x0010_FCF8),
        Element::Frost => (0x0005_81EA, 0x0010_FCF9),
        Element::Shock => (0x0005_8200, 0x0010_FCFA),
        Element::None => return 1.0,
    };
    if perks.contains(&two) {
        1.5
    } else if perks.contains(&one) {
        1.25
    } else {
        1.0
    }
}

pub const FIRE_TAPER_WEIGHT: f32 = 0.3;

/// What a fire effect of `magnitude` burns between `from` and `to` seconds after it ended: the integral of `+0x3D0EB0` with
/// fire's weight 0.3 and curve 2 over a taper of `d` seconds.
pub fn burn(magnitude: f32, d: f32, from: f32, to: f32) -> f32 {
    if d <= 0.0 {
        return 0.0;
    }
    let left = |t: f32| (1.0 - t / d).clamp(0.0, 1.0);
    let (a, b) = (left(from), left(to));
    magnitude * FIRE_TAPER_WEIGHT * d / 3.0 * (a * a * a - b * b * b)
}

/// A stream's time on one target: each strike a game reports brings one projectile's interval, and never more than the clock
/// allows (two intervals kept for jitter), however many strikes are sent.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Stream {
    at: f64,
    bank: f32,
    began: bool,
}

impl Stream {
    pub fn strike(&mut self, now: f64, relaunch: f32) -> f32 {
        let cap = 2.0 * relaunch;
        self.bank = if self.began { (self.bank + (now - self.at).max(0.0) as f32).min(cap) } else { relaunch };
        (self.at, self.began) = (now, true);
        let t = self.bank.min(relaunch);
        self.bank -= t;
        t
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_stream_does_its_magnitude_a_second_whatever_is_sent() {
        let r = rule(0x0001_2FCD).unwrap();
        // Flames 8 a second, a projectile each 0.175 s: 8 x 0.175 = 1.4 a strike
        let mut s = Stream::default();
        assert!((s.strike(10.0, r.relaunch) * r.magnitude - 1.4).abs() < 1e-5);
        // ten seconds at the engine's measured cadence (0.184 s): 54 more strikes x 1.4
        let n = (1..=54).map(|k| s.strike(10.0 + k as f64 * 0.184, r.relaunch) * r.magnitude).sum::<f32>();
        assert!((n - 54.0 * 1.4).abs() < 1e-2, "{n}");
        // a client sending a strike each millisecond for a second: the clock's 8 and at most two intervals (2.8), not 1400
        let mut s = Stream::default();
        let n = (0..1000).map(|k| s.strike(50.0 + k as f64 * 0.001, r.relaunch) * r.magnitude).sum::<f32>();
        assert!(n <= 8.0 + 2.8 + 1e-3, "{n}");
    }

    #[test]
    fn a_fires_burn_is_the_tapers_integral() {
        // Firebolt 25, taper 1 s: 25 x 0.3 x 1 / 3 = 2.5; the first half second 1 - 0.5^3 = 0.875 of it: 2.1875
        assert!((burn(25.0, 1.0, 0.0, 1.0) - 2.5).abs() < 1e-5);
        assert!((burn(25.0, 1.0, 0.0, 0.5) - 2.1875).abs() < 1e-5);
        // Fireball 40, taper 2 s: 40 x 0.3 x 2 / 3 = 8
        assert!((burn(40.0, 2.0, 0.0, 9.0) - 8.0).abs() < 1e-5);
        assert_eq!(burn(8.0, 0.0, 0.0, 1.0), 0.0);
    }

    #[test]
    fn augmented_perks_and_refusals_by_name() {
        assert_eq!(augment(&[0x0005_81E7], Element::Fire), 1.25);
        assert_eq!(augment(&[0x0005_81E7, 0x0010_FCF8], Element::Fire), 1.5);
        assert_eq!(augment(&[0x0005_81E7], Element::Frost), 1.0);
        assert_eq!(refused(0x0007_A82B).0, "FireStorm");
        assert_eq!(refused(0x1234_5678).0, "unknown");
        assert!(RULES.iter().all(|r| REFUSED.iter().all(|x| x.0 != r.form)));
    }
}
