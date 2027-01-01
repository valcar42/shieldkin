//! Shouts, the Thu'um (docs/re/COMBAT.md "Shouts"): how many words a held shout releases, the voice's recovery, and the
//! cone projectile every word fires (its flight and what it touches). The rules are the engine's:
//! - the charge, `Character +0x63D0A0` (se37851): the shout state machine, timed by fShoutTime1 / fShoutTime2;
//! - the words a caster can use, `TESShout +0x3393B0` (se22901) and `PlayerCharacter::GetCurrentShoutLevel +0x6D3D70`;
//! - the recovery, `VoiceSpellFireHandler +0x74B5E0` (se41737): ShoutRecoveryMult (AV 0x56) x the word's SNAM recovery,
//!   counted down by the frame time (`+0x629650`); while it is above 0.0001 a voice power can't be cast
//!   (`ActorMagicCaster +0x5465A0`, reason 8);
//! - the cone, `ConeProjectile` (`+0x75FF40` update, `+0x760E20` load, `+0x760670` impacts, `+0x760F70` visibility):
//!   a sphere phantom at the distance travelled, of radius `collision radius + travelled x tan(cone spread)`, killed past
//!   the projectile's range; what it touches is hit once each, when a ray from the cone's origin reaches it;
//! - the effect on an actor: the magic Stagger archetype (`StaggerEffect +0x5696D0` -> `+0x76DDD0` -> `+0x3CE390`:
//!   magnitude / (mass x fStaggerMassMult + fStaggerMassBase) less the mass offset, no block term since the magnitude is
//!   set; then PerformStagger `+0x602920` clamps to 1, skips 0 or less and an actor already staggering) and the
//!   spell's damage effects.
//!
//! The words' data are the game's (SHOU SNAM, SPEL effects, MGEF, PROJ: combat.json, with the effects' conditions read
//! from the plugins: the Dragonborn extra damage on Unrelenting Force 1 and 2 and Disintegrate on 3 run only on the player
//! with DLC2's global set, so they are not here).

use crate::dmath;
use crate::state::{EntityId, Tick, Vec3};

/// fShoutTime1 / fShoutTime2 (seconds; the exe's values, no plugin overrides them)
pub const SHOUT_TIME1: f32 = 0.2;
pub const SHOUT_TIME2: f32 = 0.9;
/// fConeProjectileForceBase, fConeProjectileForceMult, fConeProjectileForceMultLinear / Angular (the exe's)
pub const CONE_FORCE_BASE: f32 = 0.5;
pub const CONE_FORCE_MULT: f32 = 1.0;
pub const CONE_FORCE_LINEAR: f32 = 1.0;
pub const CONE_FORCE_ANGULAR: f32 = 0.5;
/// fGameplayImpulseScale (the exe's) and fGameplayImpulseMultBiped (Skyrim.esm: 0.04; the exe's default is 0.2)
pub const GAMEPLAY_IMPULSE_SCALE: f32 = 150.0;
pub const GAMEPLAY_IMPULSE_MULT_BIPED: f32 = 0.04;
/// Havok metres per game unit
const HK: f32 = 0.014_287_5;
/// The most shouts a fighter's known words list holds (the game's own and its DLCs' player shouts are under 30).
pub const MAX_KNOWN: usize = 32;
/// The voice's height above the feet. Ours: the sim casts spells from 100 units up too (combat.rs `cast_tick`); the
/// engine launches from the caster's voice node, not ported.
pub const VOICE_HEIGHT: f32 = 100.0;

/// The shouts a fighter knows and how many words of each it can use (learned and unlocked), and its ShoutRecoveryMult
/// (AV 0x56, 1 without perks or blessings): a server-set fact, from the player's progression or save (the `Fighter`
/// input; encoded only when not the default).
#[derive(Clone, Copy, PartialEq, Debug)]
pub struct Shouts {
    pub n: u8,
    pub known: [(u32, u8); MAX_KNOWN],
    pub recovery_mult: f32,
}

impl Shouts {
    pub const NONE: Shouts = Shouts { n: 0, known: [(0, 0); MAX_KNOWN], recovery_mult: 1.0 };

    pub fn is_default(&self) -> bool {
        self.n == 0 && self.recovery_mult == 1.0
    }
    /// The usable words of `shout` (0: not known).
    pub fn words(&self, shout: u32) -> u8 {
        self.known[..self.n as usize].iter().find(|k| k.0 == shout).map_or(0, |k| k.1)
    }
    /// Sets the usable words of `shout` (1..=3; 0 forgets it). False when the list is full.
    pub fn set(&mut self, shout: u32, words: u8) -> bool {
        let n = self.n as usize;
        if let Some(i) = self.known[..n].iter().position(|k| k.0 == shout) {
            if words == 0 {
                self.known.copy_within(i + 1..n, i);
                self.known[n - 1] = (0, 0);
                self.n -= 1;
            } else {
                self.known[i].1 = words;
            }
            return true;
        }
        if words == 0 {
            return true;
        }
        if n == MAX_KNOWN {
            return false;
        }
        self.known[n] = (shout, words);
        self.n += 1;
        true
    }
}

/// A cone projectile (PROJ type 16): speed (units/s), range, collision radius, cone spread (degrees), impact force.
#[derive(Clone, Copy, PartialEq, Debug)]
pub struct Cone {
    pub form: u32,
    pub speed: f32,
    pub range: f32,
    pub radius: f32,
    pub spread: f32,
    pub impact_force: f32,
}

/// One word (a SHOU SNAM entry): the spell it casts, its recovery (seconds), what that spell does to an actor it hits
/// (the Stagger archetype's magnitude and the health damage, 0 for none) and its cone. `aimed` is the spell the cone
/// carries (a script's `OnHit` sees it as `akSource`): the word's own spell, or for Clear Skies the aimed spell its self
/// spell casts (`magicCastAnotherSpellScript` on VoiceClearSkiesNSelf: `CastSpellName.Cast(caster, none)`).
#[derive(Clone, Copy, PartialEq, Debug)]
pub struct Word {
    pub spell: u32,
    pub aimed: u32,
    pub recovery: f32,
    pub stagger: f32,
    pub damage: f32,
    pub cone: Cone,
    /// The aimed spell's magic effects an actor it hits gets, in the spell's order (0: none): what its scripts hear as
    /// `OnMagicEffectApply(akCaster, akEffect)` (the Stagger effect, then UnspecifiedDamageFFAimed; the DLC2-conditioned ones
    /// are left out, as above). Clear Skies' aimed Stagger is conditioned on the target's IsInInterior == 0, which the
    /// server can't decide: none here.
    pub mgef: [u32; 2],
    /// The word's knock-down (docs/re/RAGDOLL.md 2, "Unrelenting Force, answered"): the PushForce of the push script on its
    /// effect, 0 for none. VoicePushEffectScript (Skyrim.esm, on VoiceUnrelentingForceEffect03 0007F82F only among the
    /// player's words) is `OnEffectStart(Target, Caster): Caster.PushActorAway(Target, PushForce)`, i.e. KnockExplosion(the
    /// target, from the caster's position, PushForce); its effect is conditioned on the target lacking
    /// ImmuneStrongUnrelentingForce (`HasKeyword 000172AC == 0`; those get Effect02, a stagger of the same 1.5). Words 1 and
    /// 2 carry no push script (VoiceUnrelentingForce1 / 2: confirmed in the game, batch-1120-1324, word 2 no KnockExplosion).
    pub push: f32,
}

/// VoicePushEffectScript's PushForce on VoiceUnrelentingForceEffect03 (the VMAD property in Skyrim.esm). The same script
/// and force are on DragonVoiceUnrelentingForceEffect (00016D46, a dragon's shout: no condition) and MQAlduinResurrectEffect
/// (000FF8D9); MQ101DragonVoiceUnrelentingForceEffect (0010757F, Helgen's Alduin) uses MQ101VoicePushEffectScript, the
/// same push skipping the player. NPC shouts are not this table's.
pub const PUSH_FORCE_UF3: f32 = 15.0;
/// ImmuneStrongUnrelentingForce (KYWD 000172AC): the keyword word 3's push effect is conditioned on.
pub const IMMUNE_STRONG_UF: u32 = 0x000172AC;
/// The NPC bases that carry ImmuneStrongUnrelentingForce in Skyrim.esm (KWDA; no race carries it): the Greybeards
/// (Arngeir, Borri, Einarth, Wulfgar), Tsun, and Sovngarde's heroes (Felldir, Gormlaith, Hakon: their MQ206 and summon
/// records too). The server marks an actor of these bases (`Races::traits` bit TRAIT_IMMUNE_STRONG_UF).
pub const IMMUNE_STRONG_UF_NPCS: [u32; 14] = [
    0x0002C6C7, 0x0002C6CA, 0x0002C6CC, 0x0002C6CE, 0x0004F828, 0x00044236, 0x00044237, 0x00044238, 0x000923F9, 0x000923FA, 0x000923FB, 0x000CD9F7,
    0x000CDA00, 0x000CDA01,
];

/// Whether an NPC base carries ImmuneStrongUnrelentingForce.
pub fn immune_strong_uf(base: u32) -> bool {
    IMMUNE_STRONG_UF_NPCS.contains(&base)
}

#[derive(Clone, Copy, PartialEq, Debug)]
pub struct ShoutDef {
    pub form: u32,
    pub words: [Word; 3],
}

// VoicePushProjectile01..03 and VoiceClearSkiesProjectile01 / 03 (PROJ)
const PUSH1: Cone = Cone { form: 0x00013DF4, speed: 1536.0, range: 1000.0, radius: 16.0, spread: 15.0, impact_force: 50.0 };
const PUSH2: Cone = Cone { form: 0x00013FFF, speed: 1536.0, range: 2000.0, radius: 16.0, spread: 15.0, impact_force: 65.0 };
const PUSH3: Cone = Cone { form: 0x00014000, speed: 1536.0, range: 10000.0, radius: 32.0, spread: 10.0, impact_force: 85.0 };
const SKIES1: Cone = Cone { form: 0x0003F50E, speed: 1538.0, range: 2000.0, radius: 32.0, spread: 10.0, impact_force: 10.0 };
const SKIES3: Cone = Cone { form: 0x000732C7, speed: 1600.0, range: 3740.0, radius: 32.0, spread: 15.0, impact_force: 10.0 };
// VoiceFireWaveProjectile01..03 (PROJ type 16, a cone): the projectile of VoiceFireBreath1..3's first effect
const FIRE1: Cone = Cone { form: 0x000647BF, speed: 1200.0, range: 1200.0, radius: 16.0, spread: 8.0, impact_force: 10.0 };
const FIRE2: Cone = Cone { form: 0x000647BB, speed: 1536.0, range: 2000.0, radius: 16.0, spread: 8.0, impact_force: 10.0 };
const FIRE3: Cone = Cone { form: 0x000647BE, speed: 1300.0, range: 2180.0, radius: 16.0, spread: 10.0, impact_force: 25.0 };

/// VoiceUnrelentingForce1..3: Stagger 0.75 / 1.25 / 1.5 (VoiceUnrelentingForceEffect01..03: 00013E08, 0007F82E, 0007F82F;
/// on 3, Effect03 unless the target has ImmuneStrongUnrelentingForce, else Effect02: both 1.5) and UnspecifiedDamageFFAimed
/// (000EA075) 2 / 5 / 10. The spell's projectile is its first effect's.
const fn force(recovery: [f32; 3]) -> [Word; 3] {
    [
        Word { spell: 0x00013E09, aimed: 0x00013E09, recovery: recovery[0], stagger: 0.75, damage: 2.0, cone: PUSH1, push: 0.0, mgef: [0x00013E08, 0x000EA075] },
        Word { spell: 0x00013F39, aimed: 0x00013F39, recovery: recovery[1], stagger: 1.25, damage: 5.0, cone: PUSH2, push: 0.0, mgef: [0x0007F82E, 0x000EA075] },
        Word { spell: 0x00013F3A, aimed: 0x00013F3A, recovery: recovery[2], stagger: 1.5, damage: 10.0, cone: PUSH3, push: PUSH_FORCE_UF3, mgef: [0x0007F82F, 0x000EA075] },
    ]
}

/// Clear Skies: VoiceClearSkiesSelf1..3 cast VoiceClearSkies1..3 (aimed). The aimed spells' only effect is a Stagger 10
/// conditioned on the target's IsInInterior == 0, and the self spells' ClearSkiesEffectScript sets the weather: the sim
/// has neither the interior flag nor weather, so on an actor the cone does nothing here (not ported).
const SKIES: [Word; 3] = [
    Word { spell: 0x00078BA2, aimed: 0x0003F50B, recovery: 5.0, stagger: 0.0, damage: 0.0, cone: SKIES1, push: 0.0, mgef: [0, 0] },
    Word { spell: 0x00078BA3, aimed: 0x0003F50C, recovery: 10.0, stagger: 0.0, damage: 0.0, cone: SKIES3, push: 0.0, mgef: [0, 0] },
    Word { spell: 0x00078BA4, aimed: 0x0003F50D, recovery: 15.0, stagger: 0.0, damage: 0.0, cone: SKIES3, push: 0.0, mgef: [0, 0] },
];

/// Fire Breath, Yol Toor Shul: VoiceFireBreath1..3 (0003F9EB..ED, aimed, fire and forget): VoiceFireBreathEffect1..3 (00020E16,
/// 000562EA, 000562EB: value modifier on Health, resisted by ResistFire, duration 1) 50 / 70 / 90, then StaggerPushFFAimed
/// (000A44C0, the Stagger archetype) 0.05 / 0.5 / 1.0. The damage here is the magnitude: the fire resistance and the effect's
/// taper (0.3 of it over 1 s more) are not ported. `recovery` is the SHOU's SNAM.
const fn fire(recovery: [f32; 3]) -> [Word; 3] {
    [
        Word { spell: 0x0003F9EB, aimed: 0x0003F9EB, recovery: recovery[0], stagger: 0.05, damage: 50.0, cone: FIRE1, push: 0.0, mgef: [0x00020E16, 0x000A44C0] },
        Word { spell: 0x0003F9EC, aimed: 0x0003F9EC, recovery: recovery[1], stagger: 0.5, damage: 70.0, cone: FIRE2, push: 0.0, mgef: [0x000562EA, 0x000A44C0] },
        Word { spell: 0x0003F9ED, aimed: 0x0003F9ED, recovery: recovery[2], stagger: 1.0, damage: 90.0, cone: FIRE3, push: 0.0, mgef: [0x000562EB, 0x000A44C0] },
    ]
}

// VoiceDragonRendProjectile (PROJ 0003003D, type 16, a cone): speed 4000, range 10000, collision radius 16, cone spread 9, impact force 32
const REND: Cone = Cone { form: 0x0003003D, speed: 4000.0, range: 10000.0, radius: 16.0, spread: 9.0, impact_force: 32.0 };

/// The magic effect every Dragonrend word's spell carries first: VoiceDragonrendEffect (MGEF 00044255, the Stagger archetype, "Dragonrend
/// Effect - Stagger"). MQ206AlduinScript.OnMagicEffectApply (state waitingforhit) hears it from the player as its Dragonrend3Effect: MQ206 180.
pub const DRAGONREND_EFFECT: u32 = 0x0004_4255;
/// VoiceDragonrendEffectScript (MGEF 0003EA30, "Dragonrend Effect - Prevent Flying"): a value modifier on actor value 153 (Dragonrend) with
/// DragonrendEffectScript (Alduin's invulnerability off for its time); the effect that grounds a flying dragon.
pub const DRAGONREND_PREVENT_FLYING: u32 = 0x0003_EA30;

/// Dragonrend, Joor Zah Frul: VoiceDragonrend1..3 (00044254, 00028315, 00028345: voice, fire and forget, aimed), each VoiceDragonrendEffect
/// x 2 (100 and 25 / 50 / 50, 15 / 18 / 22 s), VoiceDragonrendEffectScript x 2, and VoiceDragonrendBlankHostile (00017192); word 3 one more
/// VoiceDragonrendEffect 50 for 70 s (Skyrim.esm, the catalogue's combat.json). The stagger effects' conditions (their CTDA: which targets)
/// are not in the export, so the sim plays no stagger and no damage here (not ported, not guessed): a word that reaches an actor is a Hit of
/// nothing, whose effects the server's scripts hear (`mgef`). `recovery` is the SHOU's SNAM: 10 / 12 / 15.
const REND_WORDS: [Word; 3] = [
    Word { spell: 0x00044254, aimed: 0x00044254, recovery: 10.0, stagger: 0.0, damage: 0.0, cone: REND, push: 0.0, mgef: [DRAGONREND_EFFECT, DRAGONREND_PREVENT_FLYING] },
    Word { spell: 0x00028315, aimed: 0x00028315, recovery: 12.0, stagger: 0.0, damage: 0.0, cone: REND, push: 0.0, mgef: [DRAGONREND_EFFECT, DRAGONREND_PREVENT_FLYING] },
    Word { spell: 0x00028345, aimed: 0x00028345, recovery: 15.0, stagger: 0.0, damage: 0.0, cone: REND, push: 0.0, mgef: [DRAGONREND_EFFECT, DRAGONREND_PREVENT_FLYING] },
];

/// The shouts the sim ports (SHOU form, its words). Others are refused, never guessed.
pub const DEFS: [ShoutDef; 7] = [
    // UnrelentingForceShout (the player's): recovery 15 / 20 / 45
    ShoutDef { form: 0x00013E07, words: force([15.0, 20.0, 45.0]) },
    // UnrelentingForceShoutDraugr: 15 / 15 / 15, its third word casts VoiceUnrelentingForce2
    ShoutDef {
        form: 0x0009DE93,
        words: [
            Word { recovery: 15.0, ..force([0.0; 3])[0] },
            Word { recovery: 15.0, ..force([0.0; 3])[1] },
            Word { recovery: 15.0, ..force([0.0; 3])[1] },
        ],
    },
    // GreybeardUnrelentingForceShout: 5 / 5 / 5
    ShoutDef { form: 0x0010F732, words: force([5.0, 5.0, 5.0]) },
    // ClearSkiesShout
    ShoutDef { form: 0x0003CD34, words: SKIES },
    // FireBreathShout (the player's): 30 / 50 / 100; MQ204PaarthurnaxScript's OnMagicEffectApply hears its effects (MQ204 140)
    ShoutDef { form: 0x0003F9EA, words: fire([30.0, 50.0, 100.0]) },
    // GreybeardFireBreathShout: 5 / 5 / 5
    ShoutDef { form: 0x0010F72E, words: fire([5.0, 5.0, 5.0]) },
    // DragonrendShout (the player's, MQ206 70); MQ206AlduinScript's OnMagicEffectApply hears its first effect (MQ206 180). mq-run round 99
    ShoutDef { form: 0x00044250, words: REND_WORDS },
];

pub fn def(form: u32) -> Option<&'static ShoutDef> {
    DEFS.iter().find(|d| d.form == form)
}

/// (mq-run round 155) Whirlwind Sprint, Wuld Nah Kest: WhirlwindSprintShout (SHOU 0002F7BA, Skyrim.esm; the catalogue's combat.json).
pub const WHIRLWIND_SPRINT: u32 = 0x0002_F7BA;

/// A Whirlwind Sprint word: its spell (SHOU SNAM), the spell's one effect (SPEL EFID) and that effect's magnitude, the word's recovery
/// (SNAM), and the dash it moves its shouter by: the clip's time and the distance.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct SprintWord {
    pub spell: u32,
    pub mgef: u32,
    pub magnitude: f32,
    pub recovery: f32,
    pub secs: f32,
    pub distance: f32,
}

/// The dash's distances by word (game units). STAND-IN: the engine's dash is not in the records. Every word's effect is
/// VoiceSprintEffect1..3 (MGEF 0002F7B9, 0004372F, 00043730: archetype Script with no script, delivery self, keyword MagicShout
/// 00046B99) at magnitude 10, duration 0, the same for all three words; what carries the body is the shouter's behaviour graph,
/// IDLE VoiceWhirlwindSprintShort / Medium / Long (0007F831..33: events ShoutSprintMediumStart / LongStart / LongestStart) playing
/// whirlwindsprint_medium / _long / _longest.hkx, 0.566667 s each (anims.txt), and its root motion. That root motion is not extracted
/// (anim_root.txt has none of the four clips; the animations' BSA is on the game PC), so these are ours: about 14, 21 and 30 m,
/// a stated stand-in until the clips' root-motion offsets are read.
pub const SPRINT_DISTANCE_STANDIN: [f32; 3] = [1000.0, 1500.0, 2100.0];

/// VoiceWhirlwindSprint1..3 (SPEL 0002F7BE..C0: voice, fire and forget, delivery self) with VoiceSprintEffect1..3; recovery 20 / 25 / 35.
pub const SPRINT_WORDS: [SprintWord; 3] = [
    SprintWord { spell: 0x0002_F7BE, mgef: 0x0002_F7B9, magnitude: 10.0, recovery: 20.0, secs: 0.566_667, distance: SPRINT_DISTANCE_STANDIN[0] },
    SprintWord { spell: 0x0002_F7BF, mgef: 0x0004_372F, magnitude: 10.0, recovery: 25.0, secs: 0.566_667, distance: SPRINT_DISTANCE_STANDIN[1] },
    SprintWord { spell: 0x0002_F7C0, mgef: 0x0004_3730, magnitude: 10.0, recovery: 35.0, secs: 0.566_667, distance: SPRINT_DISTANCE_STANDIN[2] },
];

/// The Whirlwind Sprint word `level` (0-based) of `form`; None for any other shout.
pub fn sprint_word(form: u32, level: u8) -> Option<&'static SprintWord> {
    (form == WHIRLWIND_SPRINT).then(|| SPRINT_WORDS.get(level as usize)).flatten()
}

/// Where a dash that began at `from` along `yaw` (radians; the sim's heading: +y at 0, +x at pi/2) has carried its shouter
/// `elapsed` seconds in: along the heading at an even pace over the clip's time, flat (the height kept), then stopped.
pub fn dash_at(from: [f32; 3], yaw: f32, w: &SprintWord, elapsed: f32) -> [f32; 3] {
    let k = (elapsed / w.secs).clamp(0.0, 1.0) * w.distance;
    [from[0] + dmath::sin(yaw) * k, from[1] + dmath::cos(yaw) * k, from[2]]
}

/// The word level (0-based) a shout held `held` seconds releases, for a caster that can use `known` words (1..=3), by
/// the charge state machine (`+0x63D0A0`): released before fShoutTime1, or knowing only the first word, the first word
/// (it fires at fShoutTime1 when still held); released before fShoutTime2, the second; held to fShoutTime2 it fires
/// with every usable word, still held or not. An NPC never releases early: its state waits out each time and shouts
/// the level its combat AI chose, which the server sends as the matching hold.
pub fn level(held: f32, known: u8) -> Option<u8> {
    if known == 0 {
        return None;
    }
    let top = known.min(3) - 1;
    Some(if held < SHOUT_TIME1 || top == 0 {
        0
    } else if held < SHOUT_TIME2 {
        1
    } else {
        top
    })
}

/// When the word fires after the press (seconds): when the state machine leaves charging.
pub fn fire_after(held: f32, level: u8, known: u8) -> f32 {
    let top = known.clamp(1, 3) - 1;
    match level {
        0 if top == 0 => held.min(SHOUT_TIME1),
        0 => held,
        _ => held.min(SHOUT_TIME2),
    }
}

/// The aim: Skyrim's heading `yaw` (clockwise from +Y) and `pitch` (the angle about X, positive looking down).
pub fn aim(yaw: f32, pitch: f32) -> Vec3 {
    let (sy, cy) = dmath::sin_cos(yaw);
    let (sp, cp) = dmath::sin_cos(pitch);
    Vec3::new(sy * cp, cy * cp, -sp)
}

/// The cone's phantom radius after travelling `d` (`+0x75FF40`: `(d x tan(spread) + radius)` in game units).
pub fn cone_radius(c: &Cone, d: f32) -> f32 {
    let t = if c.spread > 0.0 { dmath::tan(c.spread * 0.017_453_292) } else { 0.0 };
    d * t + c.radius
}

/// The impulse (Havok units, kg m/s) a ragdoll's rigid body the cone touches gets along the cone's direction
/// (`+0x760670`). The engine's angle term converts the acos to "degrees" by multiplying by pi/180, so it is always under
/// 90 and clamped up to 90: `(90 - 90) x fConeProjectileForceMult + fConeProjectileForceBase`, times the projectile's
/// impact force, then ScaleGameplayImpulseForce (`+0x3B49C0`: fGameplayImpulseScale x the body's layer mult, biped here),
/// x fConeProjectileForceMultLinear. Plus a random angular impulse of up to +-fConeProjectileForceMultAngular of it per
/// axis (the game's unseeded rand: not ported).
pub fn body_impulse(c: &Cone) -> f32 {
    let angle = 90.0f32;
    let force = ((90.0 - angle) * CONE_FORCE_MULT + CONE_FORCE_BASE) * c.impact_force;
    GAMEPLAY_IMPULSE_SCALE * GAMEPLAY_IMPULSE_MULT_BIPED * force * CONE_FORCE_LINEAR * HK
}

/// A word's cone in flight.
#[derive(Clone, PartialEq, Debug)]
pub struct Flight {
    pub caster: EntityId,
    pub shout: u32,
    pub level: u8,
    pub origin: Vec3,
    pub dir: Vec3,
    pub travelled: f32,
    pub start: Tick,
    /// what it has hit (each once), ascending
    pub hits: Vec<EntityId>,
    /// the ragdoll bodies it has pushed (each once: a corpse's bones are rigid bodies, touched one by one), ascending
    pub bodies: Vec<(EntityId, u8)>,
}

impl Flight {
    pub fn word(&self) -> Option<&'static Word> {
        def(self.shout).and_then(|d| d.words.get(self.level as usize))
    }
    pub fn centre(&self) -> Vec3 {
        self.origin.add(self.dir.scale(self.travelled))
    }
}

/// The point of the segment a-b nearest p.
pub fn nearest_on_segment(a: Vec3, b: Vec3, p: Vec3) -> Vec3 {
    let ab = b.sub(a);
    let l2 = ab.dot(ab);
    if l2 <= 0.0 {
        return a;
    }
    let t = (p.sub(a).dot(ab) / l2).clamp(0.0, 1.0);
    a.add(ab.scale(t))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn charge_rule() {
        assert_eq!(level(0.1, 3), Some(0));
        assert_eq!(level(0.5, 3), Some(1));
        assert_eq!(level(0.95, 3), Some(2));
        assert_eq!(level(5.0, 2), Some(1));
        assert_eq!(level(5.0, 1), Some(0));
        assert_eq!(level(0.5, 1), Some(0));
        assert_eq!(level(1.0, 0), None);
        assert_eq!(fire_after(3.0, 2, 3), SHOUT_TIME2);
        assert_eq!(fire_after(3.0, 0, 1), SHOUT_TIME1);
        assert_eq!(fire_after(0.1, 0, 3), 0.1);
    }

    #[test]
    fn known_words() {
        let mut s = Shouts::NONE;
        assert!(s.set(0x13E07, 2) && s.set(0x3CD34, 3));
        assert_eq!((s.words(0x13E07), s.words(0x3CD34), s.words(1)), (2, 3, 0));
        assert!(s.set(0x13E07, 0));
        assert_eq!((s.n, s.words(0x13E07), s.words(0x3CD34)), (1, 0, 3));
    }

    #[test]
    fn cone_grows() {
        // VoicePushProjectile03: 32 + d tan 10 deg
        assert!((cone_radius(&PUSH3, 1000.0) - (32.0 + 176.327)).abs() < 0.05);
        // UF3 on a ragdoll's body: 0.5 x 85 x 150 x 0.04 x 0.0142875
        assert!((body_impulse(&PUSH3) - 3.643).abs() < 0.01);
    }
}
