//! Crimes and the guards' alarm: how a crime gets its bounty, who forgives it, when a thief is warned instead, how a witness
//! and a guard answer, when a guard attacks instead of arresting, and what paying the fine or going to jail does.
//! Decompiled from SkyrimVR.exe 1.4.15 (docs/re/AI.md section 20b has the pseudocode, the data and the "not decompiled"
//! list). Pure functions over plain structs: nothing here reads the sim's `State`, and nothing is wired into the sim step.
//! Addresses are VR; "SE n" is the Address Library id.
//!
//! - The crime: `CrimeType` (the crime object's +4: 0 steal, 1 pickpocket, 2 trespass, 3 assault, 4 murder, 5 escape,
//!   6 werewolf), `CrimeType::violent` (0x140737700), `steal_value` (0x140737C40), `FactionCrime` (the FACT CRVA and flags;
//!   defaults from the GMSTs in `TESFaction` init 0x1403646A0), `FactionCrime::bounty` (`Character::sub_1405F80A0`
//!   0x140600810), `FactionCrime::ignores` (`TESFaction::sub_1403555B0` 0x140364E70), `Bounty` (the player's per-faction
//!   gold, `PlayerCharacter::*CrimeGold*` 0x1406D4B50..0x1406D5770).
//! - Who reports it: `steal_alarm` (`Actor::StealAlarm` 0x1405E5DC0, SE 36427), `pickpocket_alarm` (0x1405E67B0, SE 36428),
//!   `murder_reported` (0x1405E7570, SE 36431), `werewolf_reported` (0x1405E8180), `escape_jail` (0x1406D6480),
//!   `favor_forgives` (0x1405E25F0 and 0x1406D4180) and `crime_ignored`
//!   (`Actor::sub_1405D3700`, VR 0x1405DBCC0, SE 36313).
//! - How the answer goes: `witness_turn` (0x140667410, SE 38600), `guard_takes_crime` and `guard_response` (0x1405F3450,
//!   SE 36553), `alarm_step` (the alarm package's update, 0x140674720, SE 38620).
//! - When a guard goes for the player: `attacks_player_on_sight` (`Character::sub_1405EC080` 0x1405F4790),
//!   `guard_arrests_on_sight` (`Character::sub_140676F50` 0x1406803D0), `resisting_arrest` (0x1403657F0),
//!   `faction_is_player_enemy` (0x140364D20).
//! - The end: `pay_fine`, `jail_days` (0x1406D6800), `jail_skill_penalty` (0x14070DD70, 0x14070E130).
use super::assault::Settings as AssaultSettings;

pub type FormId = u32;

// ---------------------------------------------------------------------------------------------------------------------
// Settings
// ---------------------------------------------------------------------------------------------------------------------

/// The game settings these rules read. `ENGINE` holds the exe's defaults (`tools/re/exe_settings.py get`); `SKYRIM` has the
/// values Skyrim.esm overrides (the ESM's `gmst` in ~/.cache/sk-allq/combat.json); every other value is the same in both.
#[derive(Clone, Debug, PartialEq)]
pub struct Settings {
    /// iCrimeGoldMurder 1000, iCrimeGoldAttack 40, iCrimeGoldTrespass 5, iCrimeGoldPickpocket 25, iCrimeGoldEscape 100,
    /// fCrimeGoldSteal 0.5: the defaults a faction with the "use defaults" flag takes (0x1403646A0).
    pub gold_murder: u16,
    pub gold_attack: u16,
    pub gold_trespass: u16,
    pub gold_pickpocket: u16,
    pub gold_escape: u16,
    pub gold_steal_mult: f32,
    /// iCrimeGoldStealHorse (exe 25, Skyrim.esm 100): the value of a stolen horse (0x140737C40).
    pub gold_steal_horse: i32,
    /// iCrimeGoldWerewolf (exe 100, Skyrim.esm 1000), iCrimeGoldMinValue (10): no data reference found (see AI.md 20b).
    pub gold_werewolf: i32,
    pub gold_min_value: i32,
    /// iCrimeValueAttackValue (100): the summed value of a non-guard's witnessed crimes that makes it attack the player.
    pub value_attack_value: i32,
    /// iAttackOnSightViolent (2999) and iAttackOnSightNonViolent (0): a guard attacks the player on sight above these
    /// bounties (a value under 1 turns the test off).
    pub attack_on_sight_violent: i32,
    pub attack_on_sight_non_violent: i32,
    /// iArrestOnSightViolent (999) and iArrestOnSightNonViolent (1000): a guard goes for the player above these.
    pub arrest_on_sight_violent: i32,
    pub arrest_on_sight_non_violent: i32,
    /// fResistArrestTimer (300): how long a faction counts the player as resisting arrest.
    pub resist_arrest_timer: f32,
    /// iCrimeEnemyCoolDownTimer (24): game hours the "player enemy" mark on a faction lasts.
    pub enemy_cool_down_hours: i32,
    /// iCrimeDaysInPrisonMod (100) and iCrimeMaxNumberofDaysinJail (7).
    pub days_in_prison_mod: i32,
    pub max_days_in_jail: i32,
    /// fCrimeGoldSkillPenaltyMult (0.1): jail resets floor(bounty * this) skills.
    pub gold_skill_penalty_mult: f32,
    /// iCrimeCommentNumber (2): comments a witness makes per crime. iNumberGuardsCrimeResponse (4): guards that answer one.
    pub crime_comment_number: i32,
    pub number_guards_crime_response: i32,
    /// iStealWarnings (2): the player is warned this many times before a witnessed theft is a crime.
    pub steal_warnings: i32,
    /// iCrimeFavorBaseValue (0), fCrimeFavorMult (1.0), fSpeechcraftFavorMin (0.5), fSpeechcraftFavorMax (1.0): the favor test.
    pub favor_base_value: i32,
    pub favor_mult: f32,
    pub speechcraft_favor_min: f32,
    pub speechcraft_favor_max: f32,
}

impl Default for Settings {
    fn default() -> Settings {
        Settings::ENGINE
    }
}

impl Settings {
    /// The exe's defaults.
    pub const ENGINE: Settings = Settings {
        gold_murder: 1000,
        gold_attack: 40,
        gold_trespass: 5,
        gold_pickpocket: 25,
        gold_escape: 100,
        gold_steal_mult: 0.5,
        gold_steal_horse: 25,
        gold_werewolf: 100,
        gold_min_value: 10,
        value_attack_value: 100,
        attack_on_sight_violent: 2999,
        attack_on_sight_non_violent: 0,
        arrest_on_sight_violent: 999,
        arrest_on_sight_non_violent: 1000,
        resist_arrest_timer: 300.0,
        enemy_cool_down_hours: 24,
        days_in_prison_mod: 100,
        max_days_in_jail: 7,
        gold_skill_penalty_mult: 0.1,
        crime_comment_number: 2,
        number_guards_crime_response: 4,
        steal_warnings: 2,
        favor_base_value: 0,
        favor_mult: 1.0,
        speechcraft_favor_min: 0.5,
        speechcraft_favor_max: 1.0,
    };

    /// With Skyrim.esm's overrides of the settings above (iCrimeGoldStealHorse 100, iCrimeGoldWerewolf 1000).
    pub const SKYRIM: Settings = Settings { gold_steal_horse: 100, gold_werewolf: 1000, ..Settings::ENGINE };

    /// The values `assault.rs` shares (iCrimeCommentNumber, iNumberGuardsCrimeResponse) taken from its settings.
    pub fn with_assault(mut self, a: &AssaultSettings) -> Settings {
        self.crime_comment_number = a.crime_comment_number;
        self.number_guards_crime_response = a.number_guards_crime_response;
        self
    }
}

// ---------------------------------------------------------------------------------------------------------------------
// The crime and its bounty
// ---------------------------------------------------------------------------------------------------------------------

/// The crime object's type (+4 of the 0x78-byte object built by 0x140736CB0, SE 41434), the `switch` of
/// `Character::sub_1405F80A0` (0x140600810).
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum CrimeType {
    /// 0: `Actor::StealAlarm` (0x1405E5DC0). Its gold is item value x count x the faction's steal multiplier.
    Steal,
    /// 1: `PlayerCharacter::sub_1405DE160` (0x1405E67B0, called by `AttemptPickpocket`).
    Pickpocket,
    /// 2: `Actor::TrespassAlarm` (0x1405E7C80, SE 36432).
    Trespass,
    /// 3: `Actor::SendAssaultAlarm` (0x1405E6E60 -> 0x1405E6EC0).
    Assault,
    /// 4: `Character::sub_1405DEF20` (0x1405E7570, from `Actor::KillImmediate`).
    Murder,
    /// 5: jail escape. The crime object of this type is created outside the functions read here (its bounty case is read).
    Escape,
    /// 6: `Character::sub_1405DFB30` (0x1405E8180, from 0x1407059B0).
    Werewolf,
}

impl CrimeType {
    pub fn from_code(c: u32) -> Option<CrimeType> {
        Some(match c {
            0 => CrimeType::Steal,
            1 => CrimeType::Pickpocket,
            2 => CrimeType::Trespass,
            3 => CrimeType::Assault,
            4 => CrimeType::Murder,
            5 => CrimeType::Escape,
            6 => CrimeType::Werewolf,
            _ => return None,
        })
    }

    pub fn code(self) -> u32 {
        self as u32
    }

    /// `sub_140737700` (0x140737700, SE 41441): `type == 3 || type == 4`. A violent crime adds to the violent bounty
    /// (`PlayerCharacter` vfunc +0x5C0 with this flag) and marks the faction "player enemy" (`TESFaction::sub_140355500`).
    pub fn violent(self) -> bool {
        matches!(self, CrimeType::Assault | CrimeType::Murder)
    }

    /// The comment subtype a witness says (`Actor::sub_1405D9DE0` 0x1405E2460) as (crime taken, crime ignored by the
    /// witness's factions), `switch` in 0x140667410: steal (0x26, 0x2F), pickpocket (0x29, 0x2E), trespass (0x31, 0x30), assault
    /// (0x2A, 0x2C), murder and escape (0x2B, 0x2D), werewolf (0x32, 0x32; no comment is said for type 6).
    pub fn comment_subtypes(self) -> (u32, u32) {
        match self {
            CrimeType::Steal => (0x26, 0x2F),
            CrimeType::Pickpocket => (0x29, 0x2E),
            CrimeType::Trespass => (0x31, 0x30),
            CrimeType::Assault => (0x2A, 0x2C),
            CrimeType::Murder | CrimeType::Escape => (0x2B, 0x2D),
            CrimeType::Werewolf => (0x32, 0x32),
        }
    }
}

/// FACT flags (TESFaction +0x58), as `0x140364E70` and `0x140364D20` read them.
pub mod fact_flags {
    /// bit 3: runtime "player enemy" (set by a violent crime or resisting arrest; clears itself, `faction_is_player_enemy`).
    pub const PLAYER_ENEMY: u32 = 0x8;
    /// 0x40: track crime.
    pub const TRACK_CRIME: u32 = 0x40;
    /// bit 7: ignore murder.
    pub const IGNORE_MURDER: u32 = 0x80;
    /// bit 8: ignore assault.
    pub const IGNORE_ASSAULT: u32 = 0x100;
    /// bit 9: ignore stealing.
    pub const IGNORE_STEALING: u32 = 0x200;
    /// bit 10: ignore trespass.
    pub const IGNORE_TRESPASS: u32 = 0x400;
    /// bit 11: do not report crimes against members (`Actor::sub_1405D3700` tests it, the faction list part).
    pub const NO_REPORT_AGAINST_MEMBERS: u32 = 0x800;
    /// bit 12: crime gold "use defaults": the CRVA values are replaced by the game settings at load (0x1403646A0).
    pub const USE_DEFAULTS: u32 = 0x1000;
    /// bit 13: ignore pickpocket.
    pub const IGNORE_PICKPOCKET: u32 = 0x2000;
    /// bit 16 (the byte at +0x5A, bit 0): ignore werewolf.
    pub const IGNORE_WEREWOLF: u32 = 0x10000;
}

/// A faction's crime values: the FACT CRVA subrecord (20 bytes, at TESFaction +0x90) and the FACT flags (+0x58).
///
/// CRVA: +0 arrest (bool), +1 attack on sight (bool), +2 murder (u16), +4 assault (u16), +6 trespass (u16), +8 pickpocket (u16),
/// +10 unknown (u16), +12 steal multiplier (f32), +16 escape (u16), +18 werewolf (u16).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct FactionCrime {
    pub flags: u32,
    pub arrest: bool,
    pub attack_on_sight: bool,
    pub murder: u16,
    pub assault: u16,
    pub trespass: u16,
    pub pickpocket: u16,
    pub unknown: u16,
    pub steal_mult: f32,
    pub escape: u16,
    pub werewolf: u16,
}

impl FactionCrime {
    /// Read a CRVA subrecord (20 bytes; the 12 and 16 byte forms of older records have no escape / werewolf values).
    pub fn from_crva(flags: u32, crva: &[u8]) -> Option<FactionCrime> {
        if crva.len() < 12 {
            return None;
        }
        let u16_at = |o: usize| u16::from_le_bytes([crva[o], crva[o + 1]]);
        let f = |o: usize| f32::from_le_bytes([crva[o], crva[o + 1], crva[o + 2], crva[o + 3]]);
        let more = crva.len() >= 20;
        Some(FactionCrime {
            flags,
            arrest: crva[0] != 0,
            attack_on_sight: crva[1] != 0,
            murder: u16_at(2),
            assault: u16_at(4),
            trespass: u16_at(6),
            pickpocket: u16_at(8),
            unknown: u16_at(10),
            steal_mult: if crva.len() >= 16 { f(12) } else { 0.0 },
            escape: if more { u16_at(16) } else { 0 },
            werewolf: if more { u16_at(18) } else { 0 },
        })
    }

    /// `TESFaction::InitializeAfterAllFormsAreReadFromFile` (0x1403646A0): a faction with the "use defaults" flag (0x1000)
    /// takes murder, assault, steal multiplier, trespass, pickpocket and escape from the game settings. The werewolf value
    /// and the two bools are not touched.
    pub fn init(mut self, s: &Settings) -> FactionCrime {
        if self.flags & fact_flags::USE_DEFAULTS != 0 {
            self.murder = s.gold_murder;
            self.assault = s.gold_attack;
            self.steal_mult = s.gold_steal_mult;
            self.trespass = s.gold_trespass;
            self.pickpocket = s.gold_pickpocket;
            self.escape = s.gold_escape;
        }
        self
    }

    /// `Character::sub_1405F80A0` (0x140600810, SE 36672): the bounty of a crime of this type in this faction.
    /// `value` is the crime's value (`steal_value`, only used by theft). A theft is `value x steal multiplier` truncated, at
    /// least 1 when the multiplier is not zero; the other types are the faction's fixed amounts.
    pub fn bounty(&self, t: CrimeType, value: u32) -> u32 {
        match t {
            CrimeType::Steal => {
                let g = value as f32 * self.steal_mult;
                if g < 1.0 && self.steal_mult != 0.0 {
                    1
                } else {
                    g as i64 as u32
                }
            }
            CrimeType::Pickpocket => self.pickpocket as u32,
            CrimeType::Trespass => self.trespass as u32,
            CrimeType::Assault => self.assault as u32,
            CrimeType::Murder => self.murder as u32,
            CrimeType::Escape => self.escape as u32,
            CrimeType::Werewolf => self.werewolf as u32,
        }
    }

    /// `TESFaction::sub_1403555B0` (0x140364E70, SE 24004): does the faction ignore this crime type? steal: flag 0x200,
    /// pickpocket 0x2000, trespass 0x400, assault 0x100, murder 0x80, werewolf 0x10000; escape (5) is never ignored.
    pub fn ignores(&self, t: CrimeType) -> bool {
        let bit = match t {
            CrimeType::Steal => fact_flags::IGNORE_STEALING,
            CrimeType::Pickpocket => fact_flags::IGNORE_PICKPOCKET,
            CrimeType::Trespass => fact_flags::IGNORE_TRESPASS,
            CrimeType::Assault => fact_flags::IGNORE_ASSAULT,
            CrimeType::Murder => fact_flags::IGNORE_MURDER,
            CrimeType::Escape => return false,
            CrimeType::Werewolf => fact_flags::IGNORE_WEREWOLF,
        };
        self.flags & bit != 0
    }
}

/// What was stolen: the crime object's +0x18 item and +0x20 count (`sub_140737C40`, SE 41444).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Stolen {
    /// The item's form is an NPC (form type 0x2B): a horse.
    pub is_horse: bool,
    /// `TESForm::GetGoldValue` of the item.
    pub gold_value: i32,
    pub count: i32,
}

/// `sub_140737C40` (0x140737C40, SE 41444): the value of a theft: iCrimeGoldStealHorse for a horse, else gold value x count
/// (wrapping `int` product). 0 when nothing is recorded.
pub fn steal_value(stolen: Option<Stolen>, s: &Settings) -> i32 {
    match stolen {
        None => 0,
        Some(st) if st.is_horse => s.gold_steal_horse,
        Some(st) => st.gold_value.wrapping_mul(st.count),
    }
}

/// The player's bounty in one crime faction (`PlayerCharacter` +0x9D8 hash map: +8 violent, +0xC non-violent).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Bounty {
    pub violent: i32,
    pub non_violent: i32,
}

impl Bounty {
    /// `GetCrimeGoldValue` (0x1406D4F30, vfunc +0x5D0): each part counted when positive, summed.
    pub fn total(&self) -> i32 {
        self.violent.max(0) + self.non_violent.max(0)
    }

    /// `ModCrimeGoldValue` (0x1406D4CF0, vfunc +0x5C0): add `delta` to the violent or the non-violent part, never below 0.
    pub fn modify(&mut self, violent: bool, delta: i32) {
        let part = if violent { &mut self.violent } else { &mut self.non_violent };
        *part = (*part + delta).max(0);
    }

    /// `ClearAllCrimeGold` (0x1406D5770, vfunc +0x978): both parts to 0.
    pub fn clear(&mut self) {
        *self = Bounty::default();
    }
}

/// `Character::sub_1405F7D20` (0x140600490, SE 36671), the part that touches the bounty: when the criminal is the player,
/// `bounty = faction.bounty(type, value)` is added to the faction's violent or non-violent gold, and a violent crime marks the
/// faction "player enemy". Returns the amount added and whether the faction becomes the player's enemy.
pub fn take_crime(b: &mut Bounty, f: &FactionCrime, t: CrimeType, value: u32) -> (u32, bool) {
    let amount = f.bounty(t, value);
    b.modify(t.violent(), amount as i32);
    (amount, t.violent())
}

// ---------------------------------------------------------------------------------------------------------------------
// Forgiving a crime
// ---------------------------------------------------------------------------------------------------------------------

/// The favor test (`sub_1405E25F0` 0x1405E25F0 over `sub_1406D4180` 0x1406D4180): a *unique* NPC (its base's flag bit 5)
/// forgives the player when its relationship value with the player is at least a threshold built from the crime's value.
///
/// ```text
/// v = value + (int)extra_favor            // extra_favor: the victim's ExtraFavorCost (extra data 0x97, +0x10), 0 without
/// scaled = ((fSpeechcraftFavorMin - fSpeechcraftFavorMax) * speech * 0.01 + fSpeechcraftFavorMax) * v     // 0x1403CD2A0
/// favor = max((int)scaled, 1)
/// forgives = iCrimeFavorBaseValue + favor * fCrimeFavorMult  (truncated)  <=  relationship_value
/// ```
pub fn favor_forgives(unique: bool, value: i32, extra_favor: f32, speech: f32, relationship_value: i32, s: &Settings) -> bool {
    if !unique {
        return false;
    }
    let v = value.wrapping_add(extra_favor as i32);
    let scaled = ((s.speechcraft_favor_min - s.speechcraft_favor_max) * speech * 0.01 + s.speechcraft_favor_max) * v as f32;
    let favor = (scaled as i32).max(1);
    let threshold = (favor as f32 * s.favor_mult + s.favor_base_value as f32) as i32;
    threshold <= relationship_value
}

/// One faction of the witness for the "ignores crime" test.
#[derive(Clone, Copy, Debug)]
pub struct WitnessFaction {
    pub crime: FactionCrime,
    /// The criminal is a member (`Actor` vfunc +0x7D8 with the faction).
    pub criminal_is_member: bool,
}

/// `Actor::sub_1405D3700` (VR 0x1405DBCC0, SE 36313): does actor A ignore this crime by `criminal`? Read from the disassembly
/// (the decompiler's version of the tail is wrong):
///
/// ```text
/// for each faction f of A (with A's faction changes) and then A's crime faction (not for a commanded A):
///     f ignores it when  (criminal exists and f has "no report against members" (0x800) and the criminal is a member of f)
///                    or  (f ignores this crime type (0x140364E70) and not (criminal exists and is a member of f))
/// if one did: ignored
/// else if type is pickpocket (1), or an assault on A itself (type 3 with victim == A): not ignored
/// else if the criminal is the player: ignored when the favor test passes
/// else not ignored
/// ```
pub fn crime_ignored(
    t: CrimeType,
    factions: &[WitnessFaction],
    criminal_exists: bool,
    criminal_is_player: bool,
    victim_is_a: bool,
    favor_test: bool,
) -> bool {
    for f in factions {
        let by_members = criminal_exists && f.crime.flags & fact_flags::NO_REPORT_AGAINST_MEMBERS != 0 && f.criminal_is_member;
        let by_type = f.crime.ignores(t) && !(criminal_exists && f.criminal_is_member);
        if by_members || by_type {
            return true;
        }
    }
    if t == CrimeType::Pickpocket || (t == CrimeType::Assault && victim_is_a) {
        return false;
    }
    criminal_is_player && favor_test
}

// ---------------------------------------------------------------------------------------------------------------------
// Theft: the owner sees it
// ---------------------------------------------------------------------------------------------------------------------

/// The inputs of `Actor::StealAlarm(thief, ref, item, count, total, owner, allow_warning)` (0x1405E5DC0, SE 36427).
#[derive(Clone, Copy, Debug)]
pub struct StealIn {
    /// The thief is the player (a teammate's theft is the player's); a theft by any other actor is no crime.
    pub thief_is_player: bool,
    /// The player's +0x12D4 bit 2 (crime enabled). Clear: nothing happens.
    pub player_crime_enabled: bool,
    /// The stolen-from reference is an actor that is not dead and ignores the crime (`crime_ignored`): it only says a line (0x2F).
    pub victim_actor_ignores: bool,
    /// The owner (the actor itself, or the first actor found for a faction owner): found at all.
    pub owner_found: bool,
    /// `RequestDetectionLevel(owner, thief, 3) > 0` (only when the owner is not dead).
    pub owner_detects: bool,
    /// Some other witness (`witnesses`, the list of the owner's neighbours that detect the thief at level 3) shares the crime
    /// faction and detects the thief, when the owner did not: it reports the theft instead.
    pub other_witness_reports: bool,
    /// The owner's process +0x137 byte is clear.
    pub owner_process_ready: bool,
    /// The thief has no scene running (vfunc +0x250 is null).
    pub thief_not_in_scene: bool,
    /// `allow_warning` (the caller's flag; the player's own pickups pass true).
    pub allow_warning: bool,
    /// The player's steal warnings so far (+0xCC0) and whether the stolen thing is a horse (no warning for a horse).
    pub warnings_given: i32,
    pub stolen_is_horse: bool,
    /// The thief's +0xE0 bit 15 is set and its stamp (+0x110) equals the current one: it was warned in this stretch already.
    pub warned_this_stretch: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum StealOut {
    /// No crime, no comment.
    Nothing,
    /// The victim says its line and nothing else (the crime is ignored, line 0x2F).
    VictimComments,
    /// The owner sees it and warns the thief (`sub_1405F4040`, SE 36555: a temporary package of type 0x22 on the player;
    /// `sub_1406D0AF0` adds 1 to the player's warnings, and starts fWarningTimer 5 on the first).
    Warn,
    /// Nobody who shares the crime faction saw it: the value is added to the faction's "stolen, no crime" gold
    /// (`PlayerCharacter::sub_1406B2250`), no bounty.
    UnseenTheft,
    /// A witness saw it: the crime object is made and taken (`take_crime`), the witnesses answer.
    Crime,
}

/// The owner's side of `Actor::StealAlarm`. The first two thefts in front of the owner are warnings (`iStealWarnings`), a
/// theft in front of nobody is stolen-value bookkeeping only, anything else is a crime with a bounty.
pub fn steal_alarm(i: &StealIn, s: &Settings) -> StealOut {
    if !i.thief_is_player || !i.player_crime_enabled {
        return StealOut::Nothing;
    }
    if i.victim_actor_ignores {
        return StealOut::VictimComments;
    }
    let warn_gate = i.owner_found
        && i.owner_detects
        && i.owner_process_ready
        && i.thief_not_in_scene
        && i.allow_warning
        && i.warnings_given < s.steal_warnings;
    if warn_gate && !i.stolen_is_horse && !i.warned_this_stretch {
        return StealOut::Warn;
    }
    if i.owner_found && (i.owner_detects || i.other_witness_reports) {
        StealOut::Crime
    } else {
        StealOut::UnseenTheft
    }
}

/// One actor from the witness list of a crime (`ProcessLists` 0x14061AC80, SE 37085: the high actors that detect the
/// criminal at level 3 and the victim).
// ---------------------------------------------------------------------------------------------------------------------
// (r890) The theft's owner actor and witnesses (docs/re/CRIME.md 2)
// ---------------------------------------------------------------------------------------------------------------------

/// `0x1406009B0`: an actor whose crime faction is `cf` is "of" the crime's faction `crime`: the same faction, or `crime` is in
/// `cf`'s shared crime group (TESFaction +0x80, the CRGR list; `0x140364F20`). An actor with no crime faction is of none.
pub fn of_crime_faction(cf: FormId, crime: FormId, cf_group: &[FormId]) -> bool {
    cf != 0 && (cf == crime || cf_group.contains(&crime))
}

/// A faction owner's actor (`0x14061A980` over the data handler's NPC records): the first record in order that is unique (ACBS
/// 0x20), lists the faction, and whose one actor is in the faction now. `members`: (NPC record, unique, lists the faction, its actor
/// and whether that actor is in the faction), in the data handler's order.
pub fn faction_owner_actor(members: &[(FormId, bool, bool, Option<(FormId, bool)>)]) -> Option<FormId> {
    members.iter().find_map(|&(_, unique, lists, actor)| match actor {
        Some((a, true)) if unique && lists => Some(a),
        _ => None,
    })
}

/// One listed witness of a theft (`0x14061AC80`'s list, then StealAlarm's walk over it).
#[derive(Clone, Debug, PartialEq)]
pub struct TheftWitness {
    pub actor: FormId,
    /// its crime faction (0 none) and that faction's shared crime group
    pub crime_faction: FormId,
    pub group: Vec<FormId>,
    /// a guard (+0xE0 bit 30): in the Guard Faction with a crime faction
    pub guard: bool,
    /// its crime faction's steal multiplier (+0x9C) as the engine has it after the defaults
    pub steal_mult: f32,
    /// `RequestDetectionLevel(witness, thief, 3) > 0` (the thief is the player: the guard test asks the player, the same here)
    pub detects: bool,
}

/// StealAlarm's walk over the witness list (CRIME.md 2): (seen by a witness of the crime's faction, the crime's faction after a
/// guard's, the witnesses handed the crime). The owner is not in the list's walk (it is the stolen-from reference only when an actor).
pub fn theft_witnesses(crime: FormId, ws: &[TheftWitness]) -> (bool, FormId, Vec<FormId>) {
    let (mut faction, mut guard_seen, mut seen) = (crime, false, false);
    let mut listed = Vec::new();
    for w in ws {
        if !guard_seen && w.crime_faction != 0 && w.crime_faction != crime && 0.0 < w.steal_mult && of_crime_faction(w.crime_faction, crime, &w.group) && w.detects && w.guard {
            faction = w.crime_faction;
            guard_seen = true;
        }
        if !seen && w.detects && of_crime_faction(w.crime_faction, crime, &w.group) {
            seen = true;
        }
        listed.push(w.actor);
    }
    (seen, faction, listed)
}

/// The steal warning's throttle (StealAlarm, the thief's +0xE0 bit 15 and its +0x110 stamp, CRIME.md 2): a warning may be given
/// when the bit is clear (it is then set, stamped with this game hour) or its stamp is another hour (it is cleared). Returns
/// (warning allowed, the new (bit, stamp)). `hour`: the game's whole hours since the start.
pub fn steal_warn_throttle(bit: bool, stamp: i64, hour: i64) -> (bool, (bool, i64)) {
    if !bit {
        (true, (true, hour))
    } else if stamp != hour {
        (true, (false, stamp))
    } else {
        (false, (true, stamp))
    }
}

#[derive(Clone, Copy, Debug)]
pub struct Witness {
    /// `IsInSharedCrimeFaction(w, the crime's faction)` and the witness's crime faction differs from it.
    pub shares_crime_faction: bool,
    /// The witness's crime faction has a non-zero bounty for this crime (steal: +0x9C > 0; pickpocket +0x98; murder +0x92).
    pub faction_has_bounty: bool,
    /// `RequestDetectionLevel(w, player, 3) > 0`.
    pub detects_player: bool,
    /// The witness is a guard (+0xE0 bit 30).
    pub guard: bool,
    /// Only for murder: `hostile_on_sight(w, killer)` would have made the witness attack anyway.
    pub hostile_on_sight_to_criminal: bool,
    /// Only for murder: the witness's knowledge of the victim has level > 0.
    pub knows_victim: bool,
}

/// Who takes the crime: the crime's faction is replaced by a guard witness's crime faction, else by the first other witness's
/// (steal 0x1405E5DC0, pickpocket 0x1405E67B0, murder 0x1405E7570). Returns the index of the witness whose crime faction wins.
pub fn crime_faction_witness(ws: &[Witness]) -> Option<usize> {
    let mut first_other: Option<usize> = None;
    for (n, w) in ws.iter().enumerate() {
        if first_other.is_none() && w.shares_crime_faction && w.faction_has_bounty && w.detects_player {
            if w.guard {
                return Some(n);
            }
            first_other = Some(n);
        }
    }
    first_other
}

/// The pickpocket crime (`PlayerCharacter::sub_1405DE160` 0x1405E67B0, SE 36428), after a detected attempt. It is made when the
/// thief is the player (or crime is enabled), the victim does not ignore it, the victim's +0x1FC bit 12 is clear, and the
/// thief is not a non-player with Sneak (actor value 0xF) at 100 who is sneaking. The victim always takes it (no
/// detection test); a guard victim does not turn hostile, any other victim does (`+0x1FC |= 0x800`).
pub fn pickpocket_alarm(player_crime_enabled: bool, victim_ignores: bool, victim_bit12_set: bool, thief_hidden_master: bool) -> bool {
    player_crime_enabled && !victim_ignores && !victim_bit12_set && !thief_hidden_master
}

/// The murder crime (`Character::sub_1405DEF20` 0x1405E7570, SE 36431; arguments victim, killer). The crime object (type 4) is
/// made only when the killer is the player with crime enabled (+0x12D4 bit 2), and not when the victim is in a brawl and the
/// killer is too or is a guard. It is *reported* (`Character::sub_1405F7D20` takes it) when `any_alert`
/// (`ProcessLists::sub_1407004B0`, 0x1407004B0, named only by use) holds or some witness shares the crime faction, detects the
/// player and knows the victim (level > 0). Reported, the faction becomes the player's enemy and every guard of it that sees the
/// player starts combat (0x140365780 -> 0x140705760). Returns whether it is reported.
pub fn murder_reported(any_alert: bool, witnesses: &[Witness]) -> bool {
    any_alert || witnesses.iter().any(|w| w.shares_crime_faction && w.detects_player && w.knows_victim)
}

// ---------------------------------------------------------------------------------------------------------------------
// The witness's turn and the guard's response
// ---------------------------------------------------------------------------------------------------------------------

/// What a witness R does with a crime on its turn (`ActorProcess` +0x440, 0x140667410, SE 38600).
#[derive(Clone, Copy, Debug)]
pub struct WitnessIn {
    pub crime: CrimeType,
    /// Comments R has made on this crime so far (the crime object's +0x6A).
    pub comments_made: u16,
    /// `RequestDetectionLevel(R, criminal, 3) > 0`, and the crime faction is set and R shares it.
    pub sees_criminal_in_faction: bool,
    /// `RequestDetectionLevel(R, victim actor, 3) > 0` (the victim is an actor).
    pub sees_victim: bool,
    pub in_combat: bool,
    /// `crime_ignored` for R.
    pub ignored: bool,
    pub guard: bool,
    pub shares_crime_faction: bool,
    /// `hostile_on_sight(R, criminal, any)` (`sub_1405E75B0`, 0x1405EFCD0).
    pub hostile_on_sight: bool,
    /// `should_help(R, victim)` and `should_help(R, criminal)` (0x1405F0290).
    pub helps_victim: bool,
    pub helps_criminal: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum WitnessAction {
    Nothing,
    /// `ActorProcess::Assault` (0x14064FC50): R attacks the criminal.
    Attack,
    /// `Character::sub_1405F3450`: R runs the alarm package against the criminal.
    Alarm,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct WitnessOut {
    /// The comment subtype R says (counted in the crime's +0x6A), if any.
    pub comment: Option<u32>,
    pub action: WitnessAction,
}

/// The witness's turn, exactly the branches of 0x140667410:
///
/// ```text
/// R sees the criminal and shares the crime faction:
///     R in combat: if R's factions ignore the crime fall to the victim path; else the crime is dropped from R's list
///     else (R not in combat), "bVar4" = comments_made < iCrimeCommentNumber, subtype by type (taken / ignored):
///         ignored by R: if bVar4 and the type is not 6: comment (the ignored subtype); no action
///         taken:  R joins the crime's witnesses; then
///             R is not a guard and (hostile on sight to the criminal, or the subtype is murder's 0x2B and R helps the victim):
///                 Attack (no comment)
///             else comment (the taken subtype) when bVar4, then the Alarm
/// otherwise (victim path, R sees the victim actor):
///     R attacks when the crime faction is R's and R is a guard that shares it, or R is hostile on sight to the criminal, or
///     (R helps the victim and (does not help the criminal or shares the crime faction)); a murder (type 4) also gets the
///     comment 0x2B while comments_made < iCrimeCommentNumber
/// ```
pub fn witness_turn(i: &WitnessIn, s: &Settings) -> WitnessOut {
    let cap = s.crime_comment_number.max(0) as u16;
    let victim_path = |i: &WitnessIn| -> WitnessOut {
        if !i.sees_victim {
            return WitnessOut { comment: None, action: WitnessAction::Nothing };
        }
        let attack = (i.guard && i.shares_crime_faction)
            || i.hostile_on_sight
            || (i.helps_victim && (!i.helps_criminal || i.shares_crime_faction));
        let comment = if i.crime == CrimeType::Murder && i.comments_made < cap { Some(0x2B) } else { None };
        WitnessOut { comment, action: if attack { WitnessAction::Attack } else { WitnessAction::Nothing } }
    };
    if !i.sees_criminal_in_faction {
        return victim_path(i);
    }
    if i.in_combat {
        return if i.ignored { victim_path(i) } else { WitnessOut { comment: None, action: WitnessAction::Nothing } };
    }
    let (taken, ignored_sub) = i.crime.comment_subtypes();
    let can_comment = i.comments_made < cap;
    if i.ignored {
        let comment = if can_comment && i.crime != CrimeType::Werewolf { Some(ignored_sub) } else { None };
        return WitnessOut { comment, action: WitnessAction::Nothing };
    }
    if !i.guard && (i.hostile_on_sight || (taken == 0x2B && i.helps_victim)) {
        return WitnessOut { comment: None, action: WitnessAction::Attack };
    }
    WitnessOut { comment: if can_comment { Some(taken) } else { None }, action: WitnessAction::Alarm }
}

/// A guard being told of a crime (`Character::sub_1405F3450`, 0x1405F3450, SE 36553, the guard branch: +0xE0 bit 30).
#[derive(Clone, Copy, Debug)]
pub struct GuardIn {
    /// The guard is in a state that does not answer: life state 6 or 3, in combat, `sub_1406256D0`, or the criminal's process
    /// flag +0x13A is set (the criminal is already in the arrested / handled state).
    pub busy_or_criminal_handled: bool,
    /// How many guards are already on the criminal (the criminal's process +0x10 +0x390).
    pub guards_on_criminal: i32,
    /// The guard's process +0x137 byte is clear.
    pub guard_process_ready: bool,
    pub criminal_is_player: bool,
    /// `Character::sub_1405DFE80(guard)`: the guard's faction has the player resisting arrest (`resisting_arrest`).
    pub faction_resisting_arrest: bool,
    /// The criminal's +0x1FC bit 15 (named only by use; read by this branch and by `hostile_on_sight`, assault.rs
    /// `target_flag_bit15`). Not the +0xE0 bit 15 that `attacks_player_on_sight` sets.
    pub criminal_attack_flag: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum GuardResponse {
    /// Does not answer (busy, or `iNumberGuardsCrimeResponse` guards already on the criminal).
    Ignore,
    /// `ActorProcess::Assault` (0x14064FC50) at once: no arrest, no dialogue.
    Attack,
    /// The guard runs the alarm package (type 0x15) and is counted (`guards_on_criminal + 1`).
    Alarm,
}

/// A guard answers a crime: it is not busy, fewer than iNumberGuardsCrimeResponse (4) guards are on the criminal, and then it
/// attacks if its process is ready and (the criminal is the player and its faction has the player resisting arrest, or the
/// criminal's attack flag is set), otherwise it joins the alarm.
pub fn guard_response(i: &GuardIn, s: &Settings) -> GuardResponse {
    if i.busy_or_criminal_handled || i.guards_on_criminal >= s.number_guards_crime_response {
        return GuardResponse::Ignore;
    }
    if i.guard_process_ready && ((i.criminal_is_player && i.faction_resisting_arrest) || i.criminal_attack_flag) {
        return GuardResponse::Attack;
    }
    GuardResponse::Alarm
}

/// What a guard of another crime faction does to a crime already carrying a faction (0x1405F3450, before the count): when the
/// guard's crime faction differs from the crime's, the crime moves to the guard's faction (the bounty is taken from the old one
/// and added to the new one) unless a guard already answered it (the crime's +0x4C), in which case the guard does nothing.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FactionSwitch {
    Keep,
    Skip,
    Move,
}

pub fn guard_takes_crime(crime_faction: FormId, guard_faction: FormId, crime_answered_by_guard: bool) -> FactionSwitch {
    if guard_faction != 0 && crime_faction != guard_faction {
        if crime_answered_by_guard {
            FactionSwitch::Skip
        } else {
            FactionSwitch::Move
        }
    } else {
        FactionSwitch::Keep
    }
}

/// What the alarm package does for an actor on each update (`ActorProcess` 0x140674720, SE 38620). The package is type 0x15; its
/// target is the criminal, its crimes a list. The procedure indexes are `AIProcess::AddToProcedureIndexRunning` (0x14064D950).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AlarmStep {
    /// Ends the package (`Actor::EndInterruptPackage`): the criminal's process +0x13A is set.
    End,
    /// `EndInterruptPackage` then `ActorProcess::Assault` on the criminal.
    Attack,
    /// Keep running: the procedure index (1 guard; 2, 3, 4 a witness). What each index runs is not decompiled.
    Proc(u8),
    /// A non-guard witness whose criminal is the player and has the +0x1FC bit 12 set (it saw the crime): the package is
    /// replaced (`vfunc +0x6C8` with the player's list item) and the actor stops.
    Replace,
    /// A guard has answered and the player is flagged (+0x1FC bit 12): the actor is re-targeted on the player
    /// (`ActorProcess::sub_14064D550`, `sub_14064DAB0`) with no procedure index set.
    Retarget,
}

#[derive(Clone, Copy, Debug)]
pub struct AlarmCrime {
    pub crime: CrimeType,
    /// The crime's +0x4C: a guard has answered it.
    pub answered_by_guard: bool,
    /// The victim of the crime is this actor.
    pub victim_is_me: bool,
    /// `hostile_on_sight(me, target, any)`; used for types below 3.
    pub hostile_on_sight: bool,
    /// The crime is a steal / pickpocket by the player on this actor's owner side: `type == 1`, or this actor is the owner, or
    /// its base's relation to the owner is not negative.
    pub mine_to_defend: bool,
}

#[derive(Clone, Copy, Debug)]
pub struct AlarmIn<'a> {
    pub guard: bool,
    pub target_flag_13a: bool,
    pub target_is_player: bool,
    /// The target's +0x1FC bit 12 (it has been seen to commit a crime; set on a victim/witness by the pickpocket alarm and
    /// `sub_1405ECBF0`).
    pub target_flag_bit12: bool,
    /// The target's +0xE0 bit 15 (set by `attacks_player_on_sight` when a non-guard's witnessed crimes reach the limit).
    pub target_flag_bit15: bool,
    pub crimes: &'a [AlarmCrime],
}

/// The alarm package's decision for one update. A guard runs procedure 1 (the run to the criminal and the greeting, see AI.md
/// 20b). A witness, over the package's crimes:
///
/// ```text
/// attack_now = for some crime: type < 3 and hostile on sight to the target, or type >= 3 and the victim is me
/// all_pending = no crime has +0x4C set (no guard has answered)
/// attack_now:           Attack
/// not all_pending:      Proc(4) (a guard answered); Retarget when the target is the player and flagged (bit 12)
///                       (the original also retargets when the actor's current package is a type-4 one that accepts it:
///                       not decompiled, 0x1D8 of that package)
/// all_pending, the actor defends (some theft or pickpocket of its own): target flagged bit 15: Attack, else Proc(3)
/// all_pending, nothing of its own: the player saw it (bit 12): Replace, else Proc(2)
/// ```
pub fn alarm_step(i: &AlarmIn) -> AlarmStep {
    if i.target_flag_13a {
        return AlarmStep::End;
    }
    if i.guard {
        return AlarmStep::Proc(1);
    }
    let mut attack_now = false;
    let mut all_pending = true;
    let mut defends = false;
    for c in i.crimes {
        if c.answered_by_guard {
            all_pending = false;
        } else if matches!(c.crime, CrimeType::Steal | CrimeType::Pickpocket) && i.target_is_player && c.mine_to_defend {
            defends = true;
        }
        if !attack_now {
            let t = c.crime.code();
            if t < 3 {
                attack_now = c.hostile_on_sight;
            } else {
                attack_now = c.victim_is_me;
            }
        }
    }
    if attack_now {
        return AlarmStep::Attack;
    }
    if !all_pending {
        return if i.target_is_player && i.target_flag_bit12 { AlarmStep::Retarget } else { AlarmStep::Proc(4) };
    }
    if defends {
        return if i.target_flag_bit15 { AlarmStep::Attack } else { AlarmStep::Proc(3) };
    }
    if i.target_flag_bit12 {
        AlarmStep::Replace
    } else {
        AlarmStep::Proc(2)
    }
}

// ---------------------------------------------------------------------------------------------------------------------
// When a guard goes for the player
// ---------------------------------------------------------------------------------------------------------------------

/// `Character::sub_1405EC080` (0x1405F4790, SE 36565): does A attack the player on sight (the crime part of the aggression
/// test)?
pub struct OnSightIn<'a> {
    /// A's +0x1FC bit 11 (it was hit by the player and retaliates).
    pub hit_by_player_flag: bool,
    pub guard: bool,
    /// A's crime faction exists. For a non-guard: it is the player's enemy (`faction_is_player_enemy`).
    pub crime_faction: bool,
    pub faction_is_player_enemy: bool,
    /// A's process runs a package of type 0x22 or 0x23 (a warning package): not an attacker.
    pub in_warning_package: bool,
    /// A has a process at all.
    pub has_process: bool,
    /// The crimes A witnessed (the extra list +0x70, those A is a witness of): their values (`steal_value` or the stored
    /// amount) in order. The sum reaching iCrimeValueAttackValue sets the player's +0xE0 bit 15.
    pub witnessed_values: &'a [i32],
    /// The player's violent and non-violent bounty in A's crime faction (vfunc +0x968, +0x970).
    pub violent: i32,
    pub non_violent: i32,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct OnSightOut {
    pub attacks: bool,
    /// The player's +0xE0 bit 15 is set (read by `guard_arrests_on_sight` as `player_in_combat_flag15`, which clears it, and by
    /// the alarm package as `AlarmIn::target_flag_bit15`).
    pub sets_player_bit15: bool,
}

pub fn attacks_player_on_sight(i: &OnSightIn, s: &Settings) -> OnSightOut {
    let no = OnSightOut { attacks: false, sets_player_bit15: false };
    let yes = OnSightOut { attacks: true, sets_player_bit15: false };
    if i.hit_by_player_flag {
        return yes;
    }
    if !i.guard {
        if i.crime_faction && i.faction_is_player_enemy {
            return yes;
        }
        if !i.has_process || i.in_warning_package {
            return no;
        }
        let mut sum = 0i32;
        for v in i.witnessed_values {
            sum = sum.wrapping_add(*v);
            if s.value_attack_value <= sum {
                return OnSightOut { attacks: true, sets_player_bit15: true };
            }
        }
        return no;
    }
    if !i.crime_faction {
        return no;
    }
    if s.attack_on_sight_violent >= 1 && i.violent > s.attack_on_sight_violent {
        return yes;
    }
    if s.attack_on_sight_non_violent >= 1 && i.non_violent > s.attack_on_sight_non_violent {
        return yes;
    }
    no
}

/// `Character::sub_140676F50` (0x1406803D0, SE 38716): a guard notices the player as someone to arrest.
pub struct ArrestIn {
    /// The player's +0x12D4 bit 6 is clear.
    pub player_flag_clear: bool,
    pub guard: bool,
    /// The target (the player) is dead, or the guard is in combat / on the alarm package (`sub_1405D1330`), or the guard's
    /// faction already has the player resisting arrest (`sub_1405DFE80`).
    pub dead_or_busy: bool,
    pub target_is_player: bool,
    /// The player's +0x1A3 (jail days / escaping) is non-zero.
    pub player_jailed: bool,
    /// The player is in combat and the player's +0xE0 bit 15 is set (that bit is then cleared).
    pub player_in_combat_flag15: bool,
    pub crime_faction: bool,
    pub faction_is_player_enemy: bool,
    /// `GetCrimeGold(faction)` total, and the violent / non-violent parts.
    pub total: i32,
    pub violent: i32,
    pub non_violent: i32,
}

pub fn guard_arrests_on_sight(i: &ArrestIn, s: &Settings) -> bool {
    if !i.player_flag_clear || !i.guard || i.dead_or_busy || !i.target_is_player || i.player_jailed {
        return false;
    }
    if i.player_in_combat_flag15 {
        return true;
    }
    if !i.crime_faction {
        return false;
    }
    if i.faction_is_player_enemy && i.total != 0 {
        return true;
    }
    if s.arrest_on_sight_non_violent > 0 && s.arrest_on_sight_non_violent < i.non_violent {
        return true;
    }
    s.arrest_on_sight_violent > 0 && s.arrest_on_sight_violent < i.violent
}

/// `TESFaction::sub_140355460` (0x140364D20, SE 24002): is the faction the player's enemy? The flag (0x8) lasts
/// iCrimeEnemyCoolDownTimer (24) game hours after `enemy_since_hours` (the stamp at +0xFC; `f32::MAX` is "none"); past that, or
/// with no stamp, the flag is cleared (the caller clears it) and the answer is false.
pub fn faction_is_player_enemy(flag: bool, enemy_since_hours: f32, now_hours: f32, s: &Settings) -> bool {
    if !flag {
        return false;
    }
    enemy_since_hours != f32::MAX && now_hours <= s.enemy_cool_down_hours as f32 + enemy_since_hours
}

/// `TESFaction::sub_1403557F0` (0x1403657F0, SE 24021): does the faction count the player as resisting arrest? `stamp` is the time
/// the player resisted (+0xF8, `-f32::MAX` none, set by `Actor::SetPlayerIsResistingArrest` 0x1405E8530 -> 0x140365780);
/// `now` is the engine's clock (DAT_142FFF43C). Resisting lasts fResistArrestTimer (300) while the faction is the player's
/// enemy; `player_flag` is `PlayerCharacter::sub_140624E20(player) != 0`, which keeps it on. When it ends the stamp is cleared.
pub fn resisting_arrest(stamp: f32, now: f32, faction_is_enemy: bool, player_flag: bool, s: &Settings) -> bool {
    if stamp == -f32::MAX {
        return false;
    }
    if (!faction_is_enemy || s.resist_arrest_timer <= now - stamp) && !player_flag {
        return false;
    }
    true
}

// ---------------------------------------------------------------------------------------------------------------------
// The end: paying and jail
// ---------------------------------------------------------------------------------------------------------------------

/// A witness of a transformation (`Character::sub_1405DFB30` 0x1405E8180, SE 36433, called with the creature and the player; the
/// werewolf crime, type 6, its bounty the faction's +0xA2).
#[derive(Clone, Copy, Debug)]
pub struct WerewolfWitness {
    /// `crime_ignored(witness, 6, ...)` (the witness's factions ignore a werewolf: FACT flag 0x10000).
    pub ignores: bool,
    /// `RequestDetectionLevel(w, creature, 3) > 0` or `RequestDetectionLevel(w, player, 3) > 0`.
    pub detects: bool,
}

/// The crime is taken (`Character::sub_1405F7D20`) when some witness that does not ignore it detects the player or the creature.
/// Needs the player with crime enabled (+0x12D4 bit 2) as the one who changed.
pub fn werewolf_reported(player_crime_enabled: bool, ws: &[WerewolfWitness]) -> bool {
    player_crime_enabled && ws.iter().any(|w| !w.ignores && w.detects)
}

/// `PlayerCharacter::SetEscaping(flag, escaped = true)` (0x1406D6480, SE 39574): a jail escape adds the jail faction's escape
/// gold (CRVA +16, iCrimeGoldEscape 100) to the player's *non-violent* gold there (vfunc +0x5C0 with violent = 0), ends the
/// jail state, and (when the player is resisting, `sub_140624E20`) makes that faction the player's enemy again. Returns the gold added.
pub fn escape_jail(b: &mut Bounty, f: &FactionCrime) -> u32 {
    let g = f.escape as u32;
    if g != 0 {
        b.modify(false, g as i32);
    }
    g
}

/// The arrest greeting's three choices (DGCrime* topics of quest 0x267EB; the fragments call these).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ArrestChoice {
    /// `Faction.PlayerPayCrimeGold(true, true)` -> `PlayerCharacter::PayFine` (0x1406D6220, vfunc +0x5E8).
    PayFine,
    /// `Faction.SendPlayerToJail(true, true)` -> a queued functor -> `GoToPrison` (0x1406D5AF0, vfunc +0x5D8).
    GoToJail,
    /// `Actor.SetPlayerResistingArrest()` -> 0x1405E8530: the faction becomes the player's enemy and its guards fight.
    Resist,
}

/// `PlayerCharacter::PayFine` (0x1406D6220): the whole bounty of the faction is wiped (`Bounty::clear`, vfunc +0x978) and
/// the same amount is taken from the player's gold through `sub_1405E5DD0` (0x1405EE4F0, container changes 0x1401F8580; read as
/// the removal). Returns (gold taken, the bounty after).
pub fn pay_fine(b: &Bounty) -> (i32, Bounty) {
    (b.total(), Bounty::default())
}

/// `sub_140676F50`'s sibling at 0x1406D6800 (SE 39576): the days in jail: `bounty / iCrimeDaysInPrisonMod` (unsigned), at most
/// iCrimeMaxNumberofDaysinJail (7), at least 1.
pub fn jail_days(bounty: i32, s: &Settings) -> i32 {
    if s.days_in_prison_mod <= 0 {
        return 1;
    }
    let d = (bounty as u32 / s.days_in_prison_mod as u32) as i32;
    if s.max_days_in_jail < d {
        s.max_days_in_jail
    } else if d < 1 {
        1
    } else {
        d
    }
}

/// `ServePrisonTime` (0x1406D5FF0): the player waits `days x 24` hours (`StartWaiting`), and the skill penalty
/// (`jail_skill_penalty`) runs once with the bounty.
pub fn jail_wait_hours(days: i32) -> i32 {
    days * 0x18
}

/// 0x14070DD70 (SE 40571): a jail term resets floor(bounty x fCrimeGoldSkillPenaltyMult) skills (the truncation is corrected
/// down for a negative product). Each reset takes the skill with the lowest positive progress (`pick_skill_to_reset`,
/// 0x14070E130); it stops early when none is positive.
pub fn jail_skill_penalty(bounty: u32, progress: &mut [f32; 18], s: &Settings) {
    if bounty == 0 {
        return;
    }
    let x = bounty as f32 * s.gold_skill_penalty_mult;
    let mut n = x as i32 as f32;
    if x - n < 0.0 {
        n -= 1.0;
    }
    let n = n as i64 as u32;
    for _ in 0..n {
        match pick_skill_to_reset(progress) {
            Some(k) => progress[k] = 0.0,
            None => return,
        }
    }
}

/// 0x14070E130 (SE 40574): the skill index (0..17) with the lowest progress above 0 (the first on a tie), or none.
pub fn pick_skill_to_reset(progress: &[f32; 18]) -> Option<usize> {
    let mut best = f32::MAX;
    let mut k = None;
    for (n, p) in progress.iter().enumerate() {
        if 0.0 < *p && *p < best {
            best = *p;
            k = Some(n);
        }
    }
    k
}

/// (r894) The pickpocket chance's game settings (`AIFormulas::ComputePickpocketSuccess` reads them; docs/re/CRIME.md 3a). `ENGINE`:
/// SkyrimVR.exe's defaults (Ghidra `g`); `SKYRIM`: with Skyrim.esm's GMST overrides (combat.json `gmst`: ActorSkillBase 20,
/// ActorSkillMult 1, TargetSkillBase 20, TargetSkillMult -0.25, AmountMult -0.1, WeightMult -4, MinChance 0, MaxChance 90).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct PickpocketSettings {
    pub actor_skill_base: f32,
    pub actor_skill_mult: f32,
    pub target_skill_base: f32,
    pub target_skill_mult: f32,
    pub amount_base: f32,
    pub amount_mult: f32,
    pub weight_base: f32,
    pub weight_mult: f32,
    pub detected: f32,
    pub min_chance: f32,
    pub max_chance: f32,
}

impl PickpocketSettings {
    pub const ENGINE: PickpocketSettings = PickpocketSettings {
        actor_skill_base: 40.0,
        actor_skill_mult: 0.0,
        target_skill_base: 20.0,
        target_skill_mult: -0.25,
        amount_base: 0.0,
        amount_mult: -0.05,
        weight_base: 0.0,
        weight_mult: -5.0,
        detected: 25.0,
        min_chance: 5.0,
        max_chance: 95.0,
    };
    pub const SKYRIM: PickpocketSettings = PickpocketSettings {
        actor_skill_base: 20.0,
        actor_skill_mult: 1.0,
        amount_mult: -0.1,
        weight_mult: -4.0,
        min_chance: 0.0,
        max_chance: 90.0,
        ..PickpocketSettings::ENGINE
    };
}

/// One attempt's inputs (`PlayerCharacter::AttemptPickpocket` 0x1406D58A0 gathers them): the thief's Pickpocket (actor value 0xD) and
/// the target's, the stack's gold value (`0x1401E9C20`: GetGoldValue x count, at least 1), its weight (`GetWeight` x count), and whether
/// the target detects the thief (`RequestDetectionLevel(target, thief, 3) > 0`).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct PickpocketIn {
    pub thief_skill: f32,
    pub target_skill: f32,
    pub value: u32,
    pub weight: f32,
    pub detected: bool,
}

/// (r894) `AIFormulas::ComputePickpocketSuccess` (VR 0x1403CCD90, SE 25822): the chance in whole percent.
/// ```text
/// c = ActorSkillMult x thief + ActorSkillBase + TargetSkillMult x target + TargetSkillBase + AmountMult x value + AmountBase
///     + WeightMult x weight + WeightBase;  detected: c -= fPickPocketDetected
/// c = perk entry point 0x38 (ModPickpocketChance)(thief, target, item) applied to c      (`perk`)
/// c = min(c, MaxChance); below MinChance: MinChance;  rounded half up: (int)c + (c - (int)c >= 0.5)
/// ```
/// The float sum is the engine's order (single precision).
pub fn pickpocket_chance(i: &PickpocketIn, s: &PickpocketSettings, perk: impl FnOnce(f32) -> f32) -> i32 {
    let mut c = s.target_skill_mult * i.target_skill + s.target_skill_base + s.actor_skill_mult * i.thief_skill + s.actor_skill_base
        + i.value as f32 * s.amount_mult
        + s.amount_base
        + s.weight_mult * i.weight
        + s.weight_base;
    if i.detected {
        c -= s.detected;
    }
    c = perk(c);
    let c = if c <= s.max_chance {
        if c < s.min_chance {
            s.min_chance
        } else {
            c
        }
    } else {
        s.max_chance
    };
    let t = c as i32;
    t + (c - t as f32 >= 0.5) as i32
}

/// (r894) AttemptPickpocket's roll: `BSRandom::UnsignedInt(rng, 100)` in [0, 100); the attempt fails (caught) when `chance <= roll`.
pub fn pickpocket_caught(chance: i32, roll: i32) -> bool {
    chance <= roll
}

/// (r896) The trespass warning package (type 0x17; built by 0x140742060 when the player enters a place it may not be in, 0x1405F5300:
/// +0x1FC bit 12 set, the package aimed at the player, radius 400): +0xE0 the timer, +0xE4 the warnings given (0), +0xE8 the owner,
/// +0xF0 the crime's id (-1: none yet), +0xF4 the warnings allowed (iTrespassWarnings, 2).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct TrespassWarn {
    pub timer: f32,
    pub given: i32,
    pub allowed: i32,
    /// the crime made by TrespassAlarm (0x1405E7C80), once
    pub crime: bool,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum TrespassStep {
    /// still trespassing, the timer running
    Wait,
    /// the warning procedure (0x14067B3A0): the warner comments 0x31 at the player, the timer += fAITrespassWarningTimer, given += 1
    Warn,
    /// TrespassAlarm (0x1405E7C80): the crime of type 2 with the owner (its faction's trespass gold) the first time, the area alarmed;
    /// later steps re-detect only. The timer += fAITrespassWarningTimer
    Crime { first: bool },
    /// the player left (+0x1FC bit 12 clear): the package ends
    Left,
}

impl TrespassWarn {
    pub fn new(allowed: i32) -> TrespassWarn {
        TrespassWarn { timer: 0.0, given: 0, allowed, crime: false }
    }

    /// One update of the warner's package (0x140690220) within 500 of the trespasser, `dt` seconds since the last, `warn_timer`
    /// fAITrespassWarningTimer. `forced`: the warner's base form's flag bit 17 (0x1402776D0 on actor +0x60; named by use only): the
    /// crime at once. The crime: `forced || allowed == 0 || (allowed < given && timer <= 0)`; else timer <= 0: a warning (the
    /// procedure checks bit 12 first); else the timer runs down and a player who left ends it. So with iTrespassWarnings 2 the
    /// player hears three warnings and the crime comes when the third one's timer runs out.
    pub fn step(&mut self, dt: f32, warn_timer: f32, trespassing: bool, forced: bool) -> TrespassStep {
        if forced || self.allowed == 0 || (self.allowed < self.given && self.timer <= 0.0) {
            let first = !self.crime;
            self.crime = true;
            self.timer += warn_timer;
            return TrespassStep::Crime { first };
        }
        if self.timer <= 0.0 {
            if !trespassing {
                return TrespassStep::Left;
            }
            self.given += 1;
            self.timer += warn_timer;
            return TrespassStep::Warn;
        }
        self.timer -= dt;
        if self.timer > warn_timer {
            self.timer = 0.0; // (`fVar11 * -1.0 + fVar11`: a timer over the setting is reset)
        }
        if !trespassing {
            return TrespassStep::Left;
        }
        TrespassStep::Wait
    }
}

/// (r894) A perk entry point's function (`BGSEntryPointFunction` type, the PRKE EPFT data): what one effect does to the value.
/// 1 set, 2 add, 3 multiply, 5 add AV x mult, 12 set to AV x mult, 13 multiply by AV x mult, 14 multiply by 1 + AV x mult;
/// `av`: the perk owner's actor value. None: a function this does not port.
pub fn entry_point_apply(value: f32, function: u8, data: &[f32], av: &dyn Fn(u32) -> f32) -> Option<f32> {
    let d0 = *data.first()?;
    let d1 = data.get(1).copied();
    Some(match function {
        1 => d0,
        2 => value + d0,
        3 => value * d0,
        5 => value + av(d0 as u32) * d1?,
        12 => av(d0 as u32) * d1?,
        13 => value * (av(d0 as u32) * d1?),
        14 => value * (1.0 + av(d0 as u32) * d1?),
        _ => return None,
    })
}

#[cfg(test)]
mod tests {

    /// (r890, CRIME.md 2) the shop's owner actor, a witness of the crime's faction or its group, a guard taking the crime, the
    /// warning's once-an-hour throttle
    #[test]
    fn theft_owner_witnesses_and_the_warning_throttle() {
        // faction 5A665: Lucan (unique, in it) comes before Camilla; a non-unique member is never the owner
        let m = [(0x1000, false, true, Some((0x2000, true))), (0x1347A, true, true, Some((0x13487, true))), (0x1347B, true, true, Some((0x13488, true)))];
        assert_eq!(faction_owner_actor(&m), Some(0x13487));
        assert_eq!(faction_owner_actor(&m[..1]), None);
        assert_eq!(faction_owner_actor(&[(0x1347A, true, true, Some((0x13487, false)))]), None, "its actor left the faction");
        let (wr, other, group) = (0x267EA, 0x28170, vec![0x267EA, 0x28170]);
        assert!(of_crime_faction(wr, wr, &[]) && of_crime_faction(other, wr, &group) && !of_crime_faction(other, wr, &[]) && !of_crime_faction(0, wr, &group));
        let w = |actor, cf, guard, detects| TheftWitness { actor, crime_faction: cf, group: group.clone(), guard, steal_mult: 0.5, detects };
        assert_eq!(theft_witnesses(wr, &[w(1, wr, false, false), w(2, 0, false, true)]), (false, wr, vec![1, 2]), "nobody of the faction saw it");
        assert_eq!(theft_witnesses(wr, &[w(1, wr, false, true)]), (true, wr, vec![1]));
        assert_eq!(theft_witnesses(wr, &[w(3, other, true, true)]), (true, other, vec![3]), "a guard of the group takes it for its own faction");
        assert_eq!(theft_witnesses(wr, &[w(3, other, false, true)]).1, wr, "a non-guard does not move it");
        // the throttle: the first theft may warn and stamps the hour; the same hour may not; another hour clears it
        assert_eq!(steal_warn_throttle(false, 0, 10), (true, (true, 10)));
        assert_eq!(steal_warn_throttle(true, 10, 10), (false, (true, 10)));
        assert_eq!(steal_warn_throttle(true, 10, 11), (true, (false, 10)));
    }
    use super::*;

    /// A default-flag faction as Skyrim.esm's holds make: "use defaults".
    fn hold() -> FactionCrime {
        FactionCrime {
            flags: fact_flags::TRACK_CRIME | fact_flags::USE_DEFAULTS,
            arrest: true,
            attack_on_sight: true,
            murder: 0,
            assault: 0,
            trespass: 0,
            pickpocket: 0,
            unknown: 0,
            steal_mult: 0.0,
            escape: 0,
            werewolf: 1000,
        }
        .init(&Settings::ENGINE)
    }

    #[test]
    fn bounties_with_the_vanilla_values() {
        let f = hold();
        assert_eq!((f.murder, f.assault, f.trespass, f.pickpocket, f.escape), (1000, 40, 5, 25, 100));
        assert_eq!(f.bounty(CrimeType::Murder, 0), 1000);
        assert_eq!(f.bounty(CrimeType::Assault, 0), 40);
        assert_eq!(f.bounty(CrimeType::Trespass, 0), 5);
        assert_eq!(f.bounty(CrimeType::Pickpocket, 0), 25);
        assert_eq!(f.bounty(CrimeType::Escape, 0), 100);
        assert_eq!(f.bounty(CrimeType::Werewolf, 0), 1000);
        // a theft is half its value, truncated; under 1 it is 1
        assert_eq!(f.bounty(CrimeType::Steal, 101), 50);
        assert_eq!(f.bounty(CrimeType::Steal, 1), 1);
        assert_eq!(f.bounty(CrimeType::Steal, 0), 1);
        // a zero multiplier gives nothing
        let z = FactionCrime { steal_mult: 0.0, flags: 0, ..f };
        assert_eq!(z.bounty(CrimeType::Steal, 500), 0);
    }

    #[test]
    fn crva_bytes_of_a_skyrim_hold() {
        // CrimeFactionHaafingar (Skyrim.esm): flags 0x9040, CRVA 0101e80328000500190000000000003f6400e803
        let crva = [0x01, 0x01, 0xe8, 0x03, 0x28, 0x00, 0x05, 0x00, 0x19, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x3f, 0x64, 0x00, 0xe8, 0x03];
        let f = FactionCrime::from_crva(0x9040, &crva).unwrap();
        assert!(f.arrest && f.attack_on_sight);
        assert_eq!((f.murder, f.assault, f.trespass, f.pickpocket, f.escape, f.werewolf), (1000, 40, 5, 25, 100, 1000));
        assert_eq!(f.steal_mult, 0.5);
        // the same under init: "use defaults" (0x1000) reproduces the stored values
        assert_eq!(f.init(&Settings::ENGINE), f);
        assert!(FactionCrime::from_crva(0, &crva[..8]).is_none());
    }

    #[test]
    fn init_overwrites_only_with_the_flag() {
        let f = FactionCrime { flags: 0, murder: 7, assault: 8, trespass: 9, pickpocket: 10, escape: 11, steal_mult: 0.25, werewolf: 12, ..hold() };
        assert_eq!(f.init(&Settings::ENGINE), f);
        let g = FactionCrime { flags: fact_flags::USE_DEFAULTS, ..f }.init(&Settings::ENGINE);
        assert_eq!((g.murder, g.assault, g.trespass, g.pickpocket, g.escape, g.steal_mult, g.werewolf), (1000, 40, 5, 25, 100, 0.5, 12));
    }

    #[test]
    fn violent_crimes_and_ignore_flags() {
        assert!(CrimeType::Assault.violent() && CrimeType::Murder.violent());
        assert!(!CrimeType::Steal.violent() && !CrimeType::Pickpocket.violent() && !CrimeType::Trespass.violent());
        assert!(!CrimeType::Escape.violent() && !CrimeType::Werewolf.violent());
        let f = FactionCrime { flags: 0x80 | 0x100 | 0x200 | 0x400 | 0x2000 | 0x10000, ..hold() };
        for t in [CrimeType::Steal, CrimeType::Pickpocket, CrimeType::Trespass, CrimeType::Assault, CrimeType::Murder, CrimeType::Werewolf] {
            assert!(f.ignores(t), "{t:?}");
            assert!(!FactionCrime { flags: 0, ..f }.ignores(t), "{t:?}");
        }
        assert!(!f.ignores(CrimeType::Escape));
        assert_eq!(CrimeType::from_code(4), Some(CrimeType::Murder));
        assert_eq!(CrimeType::from_code(7), None);
    }

    #[test]
    fn the_bounty_per_faction_and_horse_values() {
        let f = hold();
        let mut b = Bounty::default();
        assert_eq!(take_crime(&mut b, &f, CrimeType::Assault, 0), (40, true));
        assert_eq!(take_crime(&mut b, &f, CrimeType::Steal, 200), (100, false));
        assert_eq!((b.violent, b.non_violent, b.total()), (40, 100, 140));
        b.modify(true, -100);
        assert_eq!(b.violent, 0);
        assert_eq!(pay_fine(&b), (100, Bounty::default()));
        // a horse is a fixed value; anything else is gold value x count
        assert_eq!(steal_value(Some(Stolen { is_horse: true, gold_value: 5000, count: 1 }), &Settings::ENGINE), 25);
        assert_eq!(steal_value(Some(Stolen { is_horse: true, gold_value: 5000, count: 1 }), &Settings::SKYRIM), 100);
        assert_eq!(steal_value(Some(Stolen { is_horse: false, gold_value: 30, count: 4 }), &Settings::ENGINE), 120);
        assert_eq!(steal_value(None, &Settings::ENGINE), 0);
    }

    #[test]
    fn warnings_come_before_a_theft_is_a_crime() {
        let s = Settings::ENGINE;
        let base = StealIn {
            thief_is_player: true,
            player_crime_enabled: true,
            victim_actor_ignores: false,
            owner_found: true,
            owner_detects: true,
            other_witness_reports: false,
            owner_process_ready: true,
            thief_not_in_scene: true,
            allow_warning: true,
            warnings_given: 0,
            stolen_is_horse: false,
            warned_this_stretch: false,
        };
        assert_eq!(steal_alarm(&base, &s), StealOut::Warn);
        assert_eq!(steal_alarm(&StealIn { warnings_given: 1, ..base }, &s), StealOut::Warn);
        // the third time (iStealWarnings 2) it is a crime
        assert_eq!(steal_alarm(&StealIn { warnings_given: 2, ..base }, &s), StealOut::Crime);
        // a horse is never a warning; a warning already given this stretch makes it a crime
        assert_eq!(steal_alarm(&StealIn { stolen_is_horse: true, ..base }, &s), StealOut::Crime);
        assert_eq!(steal_alarm(&StealIn { warned_this_stretch: true, ..base }, &s), StealOut::Crime);
        // nobody saw it: only the unseen-theft bookkeeping
        assert_eq!(steal_alarm(&StealIn { owner_detects: false, ..base }, &s), StealOut::UnseenTheft);
        // ... unless another witness of the faction saw it
        assert_eq!(steal_alarm(&StealIn { owner_detects: false, other_witness_reports: true, ..base }, &s), StealOut::Crime);
        // not the player, or crime disabled: nothing
        assert_eq!(steal_alarm(&StealIn { thief_is_player: false, ..base }, &s), StealOut::Nothing);
        assert_eq!(steal_alarm(&StealIn { player_crime_enabled: false, ..base }, &s), StealOut::Nothing);
        assert_eq!(steal_alarm(&StealIn { victim_actor_ignores: true, ..base }, &s), StealOut::VictimComments);
    }

    #[test]
    fn the_favor_test_lets_a_friend_forgive() {
        let s = Settings::ENGINE;
        // speech 0, value 100: scaled 100, threshold 100: an ally (300) forgives, an acquaintance (0) does not
        assert!(favor_forgives(true, 100, 0.0, 0.0, 300, &s));
        assert!(!favor_forgives(true, 100, 0.0, 0.0, 0, &s));
        // speech 100 halves it: 50
        assert!(favor_forgives(true, 100, 0.0, 100.0, 50, &s));
        assert!(!favor_forgives(true, 100, 0.0, 0.0, 50, &s));
        // never for a non-unique NPC
        assert!(!favor_forgives(false, 1, 0.0, 0.0, 400, &s));
        // a tiny value still needs a relationship of 1
        assert!(!favor_forgives(true, 0, 0.0, 0.0, 0, &s));
        assert!(favor_forgives(true, 0, 0.0, 0.0, 1, &s));
    }

    #[test]
    fn who_ignores_a_crime() {
        let f = hold();
        let ign = FactionCrime { flags: fact_flags::IGNORE_ASSAULT, ..f };
        let wf = |c, m| WitnessFaction { crime: c, criminal_is_member: m };
        assert!(crime_ignored(CrimeType::Assault, &[wf(ign, false)], true, true, false, false));
        // a criminal who is a member of the ignoring faction is not excused by "ignores"
        assert!(!crime_ignored(CrimeType::Assault, &[wf(ign, true)], true, true, false, false));
        // "no report against members" forgives a member
        let nrm = FactionCrime { flags: fact_flags::NO_REPORT_AGAINST_MEMBERS, ..f };
        assert!(crime_ignored(CrimeType::Murder, &[wf(nrm, true)], true, false, false, false));
        assert!(!crime_ignored(CrimeType::Murder, &[wf(nrm, false)], true, false, false, false));
        // the favor test only counts for the player's crimes, never a pickpocket or an assault on the witness
        assert!(crime_ignored(CrimeType::Steal, &[], true, true, false, true));
        assert!(!crime_ignored(CrimeType::Pickpocket, &[], true, true, false, true));
        assert!(!crime_ignored(CrimeType::Assault, &[], true, true, true, true));
        assert!(!crime_ignored(CrimeType::Steal, &[], true, false, false, true));
    }

    fn witness() -> WitnessIn {
        WitnessIn {
            crime: CrimeType::Assault,
            comments_made: 0,
            sees_criminal_in_faction: true,
            sees_victim: true,
            in_combat: false,
            ignored: false,
            guard: false,
            shares_crime_faction: true,
            hostile_on_sight: false,
            helps_victim: false,
            helps_criminal: false,
        }
    }

    #[test]
    fn a_witness_comments_then_runs_the_alarm() {
        let s = Settings::ENGINE;
        let o = witness_turn(&witness(), &s);
        assert_eq!(o, WitnessOut { comment: Some(0x2A), action: WitnessAction::Alarm });
        // two comments per crime
        let o = witness_turn(&WitnessIn { comments_made: 2, ..witness() }, &s);
        assert_eq!(o, WitnessOut { comment: None, action: WitnessAction::Alarm });
        // a hostile non-guard attacks, saying nothing
        let o = witness_turn(&WitnessIn { hostile_on_sight: true, ..witness() }, &s);
        assert_eq!(o, WitnessOut { comment: None, action: WitnessAction::Attack });
        // a guard does not attack on that account
        let o = witness_turn(&WitnessIn { hostile_on_sight: true, guard: true, ..witness() }, &s);
        assert_eq!(o.action, WitnessAction::Alarm);
        // murder: a witness that helps the victim attacks
        let o = witness_turn(&WitnessIn { crime: CrimeType::Murder, helps_victim: true, ..witness() }, &s);
        assert_eq!(o.action, WitnessAction::Attack);
        // a crime its factions ignore gets the "ignored" line and nothing else; none for a werewolf
        let o = witness_turn(&WitnessIn { ignored: true, crime: CrimeType::Trespass, ..witness() }, &s);
        assert_eq!(o, WitnessOut { comment: Some(0x30), action: WitnessAction::Nothing });
        let o = witness_turn(&WitnessIn { ignored: true, crime: CrimeType::Werewolf, ..witness() }, &s);
        assert_eq!(o.comment, None);
        // in combat: a crime R's factions ignore goes to the victim path, any other is dropped
        let c = WitnessIn { in_combat: true, hostile_on_sight: true, ..witness() };
        assert_eq!(witness_turn(&c, &s).action, WitnessAction::Nothing);
        assert_eq!(witness_turn(&WitnessIn { ignored: true, ..c }, &s).action, WitnessAction::Attack);
        // the victim path: it sees only the victim; a guard sharing the faction attacks, a murder is commented on
        let v = WitnessIn { sees_criminal_in_faction: false, crime: CrimeType::Murder, guard: true, ..witness() };
        assert_eq!(witness_turn(&v, &s), WitnessOut { comment: Some(0x2B), action: WitnessAction::Attack });
        assert_eq!(witness_turn(&WitnessIn { sees_victim: false, ..v }, &s).action, WitnessAction::Nothing);
    }

    #[test]
    fn four_guards_answer_and_a_resisting_player_is_attacked() {
        let s = Settings::ENGINE;
        let g = GuardIn {
            busy_or_criminal_handled: false,
            guards_on_criminal: 0,
            guard_process_ready: true,
            criminal_is_player: true,
            faction_resisting_arrest: false,
            criminal_attack_flag: false,
        };
        assert_eq!(guard_response(&g, &s), GuardResponse::Alarm);
        assert_eq!(guard_response(&GuardIn { guards_on_criminal: 3, ..g }, &s), GuardResponse::Alarm);
        assert_eq!(guard_response(&GuardIn { guards_on_criminal: 4, ..g }, &s), GuardResponse::Ignore);
        assert_eq!(guard_response(&GuardIn { faction_resisting_arrest: true, ..g }, &s), GuardResponse::Attack);
        assert_eq!(guard_response(&GuardIn { criminal_attack_flag: true, criminal_is_player: false, ..g }, &s), GuardResponse::Attack);
        assert_eq!(guard_response(&GuardIn { faction_resisting_arrest: true, guard_process_ready: false, ..g }, &s), GuardResponse::Alarm);
        assert_eq!(guard_response(&GuardIn { busy_or_criminal_handled: true, ..g }, &s), GuardResponse::Ignore);
        assert_eq!(guard_takes_crime(0x267EA, 0x267EA, false), FactionSwitch::Keep);
        assert_eq!(guard_takes_crime(0x267EA, 0x28849, false), FactionSwitch::Move);
        assert_eq!(guard_takes_crime(0x267EA, 0x28849, true), FactionSwitch::Skip);
    }

    #[test]
    fn the_alarm_package_for_a_guard_and_a_witness() {
        let steal = AlarmCrime { crime: CrimeType::Steal, answered_by_guard: false, victim_is_me: false, hostile_on_sight: false, mine_to_defend: true };
        let base = AlarmIn { guard: false, target_flag_13a: false, target_is_player: true, target_flag_bit12: false, target_flag_bit15: false, crimes: &[steal] };
        assert_eq!(alarm_step(&AlarmIn { guard: true, ..base }), AlarmStep::Proc(1));
        assert_eq!(alarm_step(&AlarmIn { guard: true, target_flag_13a: true, ..base }), AlarmStep::End);
        assert_eq!(alarm_step(&base), AlarmStep::Proc(3));
        assert_eq!(alarm_step(&AlarmIn { target_flag_bit15: true, ..base }), AlarmStep::Attack);
        // a guard answered: index 4
        let ans = AlarmCrime { answered_by_guard: true, ..steal };
        assert_eq!(alarm_step(&AlarmIn { crimes: &[ans], ..base }), AlarmStep::Proc(4));
        assert_eq!(alarm_step(&AlarmIn { crimes: &[ans], target_flag_bit12: true, ..base }), AlarmStep::Retarget);
        // an assault on me: attack; a hostile witness of a steal: attack
        let hit = AlarmCrime { crime: CrimeType::Assault, victim_is_me: true, ..steal };
        assert_eq!(alarm_step(&AlarmIn { crimes: &[hit], ..base }), AlarmStep::Attack);
        let hos = AlarmCrime { hostile_on_sight: true, ..steal };
        assert_eq!(alarm_step(&AlarmIn { crimes: &[hos], ..base }), AlarmStep::Attack);
        // nothing of its own: index 2, or replaced once the player saw it
        let other = AlarmCrime { mine_to_defend: false, ..steal };
        assert_eq!(alarm_step(&AlarmIn { crimes: &[other], ..base }), AlarmStep::Proc(2));
        assert_eq!(alarm_step(&AlarmIn { crimes: &[other], target_flag_bit12: true, ..base }), AlarmStep::Replace);
    }

    #[test]
    fn guards_and_the_on_sight_limits() {
        let s = Settings::ENGINE;
        let g = OnSightIn {
            hit_by_player_flag: false,
            guard: true,
            crime_faction: true,
            faction_is_player_enemy: false,
            in_warning_package: false,
            has_process: true,
            witnessed_values: &[],
            violent: 0,
            non_violent: 0,
        };
        // attack on sight above 2999 violent; the non-violent limit 0 is off
        assert!(!attacks_player_on_sight(&OnSightIn { violent: 2999, ..g }, &s).attacks);
        assert!(attacks_player_on_sight(&OnSightIn { violent: 3000, ..g }, &s).attacks);
        assert!(!attacks_player_on_sight(&OnSightIn { non_violent: 100000, ..g }, &s).attacks);
        assert!(attacks_player_on_sight(&OnSightIn { hit_by_player_flag: true, ..g }, &s).attacks);
        // a non-guard: the faction at war, or 100 gold of witnessed crimes
        let n = OnSightIn { guard: false, ..g };
        assert!(!attacks_player_on_sight(&n, &s).attacks);
        assert!(attacks_player_on_sight(&OnSightIn { faction_is_player_enemy: true, ..n }, &s).attacks);
        let o = attacks_player_on_sight(&OnSightIn { witnessed_values: &[60, 40], ..n }, &s);
        assert_eq!(o, OnSightOut { attacks: true, sets_player_bit15: true });
        assert!(!attacks_player_on_sight(&OnSightIn { witnessed_values: &[60, 39], ..n }, &s).attacks);
        assert!(!attacks_player_on_sight(&OnSightIn { witnessed_values: &[500], in_warning_package: true, ..n }, &s).attacks);
        // arrest on sight: more than 1000 non-violent or 999 violent
        let a = ArrestIn {
            player_flag_clear: true,
            guard: true,
            dead_or_busy: false,
            target_is_player: true,
            player_jailed: false,
            player_in_combat_flag15: false,
            crime_faction: true,
            faction_is_player_enemy: false,
            total: 0,
            violent: 0,
            non_violent: 0,
        };
        assert!(!guard_arrests_on_sight(&ArrestIn { non_violent: 1000, ..a }, &s));
        assert!(guard_arrests_on_sight(&ArrestIn { non_violent: 1001, ..a }, &s));
        assert!(!guard_arrests_on_sight(&ArrestIn { violent: 999, ..a }, &s));
        assert!(guard_arrests_on_sight(&ArrestIn { violent: 1000, ..a }, &s));
        assert!(guard_arrests_on_sight(&ArrestIn { faction_is_player_enemy: true, total: 40, ..a }, &s));
        assert!(!guard_arrests_on_sight(&ArrestIn { faction_is_player_enemy: true, total: 0, ..a }, &s));
        assert!(!guard_arrests_on_sight(&ArrestIn { player_jailed: true, violent: 5000, ..a }, &s));
    }

    #[test]
    fn enemy_marks_and_resisting_arrest_wear_off() {
        let s = Settings::ENGINE;
        // the mark lasts 24 game hours
        assert!(faction_is_player_enemy(true, 100.0, 124.0, &s));
        assert!(!faction_is_player_enemy(true, 100.0, 124.5, &s));
        assert!(!faction_is_player_enemy(true, f32::MAX, 0.0, &s));
        assert!(!faction_is_player_enemy(false, 100.0, 101.0, &s));
        // resisting lasts 300 s while the faction is the enemy
        assert!(resisting_arrest(1000.0, 1299.0, true, false, &s));
        assert!(!resisting_arrest(1000.0, 1300.0, true, false, &s));
        assert!(!resisting_arrest(1000.0, 1010.0, false, false, &s));
        assert!(resisting_arrest(1000.0, 5000.0, true, true, &s));
        assert!(!resisting_arrest(-f32::MAX, 5000.0, true, true, &s));
    }

    #[test]
    fn jail_terms_and_the_skill_penalty() {
        let s = Settings::ENGINE;
        // one day per 100 gold, 1 to 7
        assert_eq!(jail_days(40, &s), 1);
        assert_eq!(jail_days(250, &s), 2);
        assert_eq!(jail_days(700, &s), 7);
        assert_eq!(jail_days(100000, &s), 7);
        assert_eq!(jail_wait_hours(jail_days(250, &s)), 48);
        // a 1000 bounty resets 100 skills' worth of picks, but only those with progress, lowest first
        let mut p = [0.0f32; 18];
        p[3] = 5.0;
        p[7] = 2.0;
        p[9] = 2.0;
        assert_eq!(pick_skill_to_reset(&p), Some(7));
        jail_skill_penalty(20, &mut p, &s);
        assert_eq!((p[7], p[9], p[3]), (0.0, 0.0, 5.0));
        jail_skill_penalty(1000, &mut p, &s);
        assert_eq!(p, [0.0; 18]);
        assert_eq!(pick_skill_to_reset(&p), None);
        // under 10 gold resets none
        let mut q = [1.0f32; 18];
        jail_skill_penalty(9, &mut q, &s);
        assert_eq!(q, [1.0; 18]);
    }

    #[test]
    fn crime_faction_of_the_witnesses_and_reporting() {
        let w = |guard, shares| Witness {
            shares_crime_faction: shares,
            faction_has_bounty: true,
            detects_player: true,
            guard,
            hostile_on_sight_to_criminal: false,
            knows_victim: false,
        };
        // the first sharing witness, a guard before any other
        assert_eq!(crime_faction_witness(&[w(false, false), w(false, true), w(true, true)]), Some(1));
        assert_eq!(crime_faction_witness(&[w(true, true), w(false, true)]), Some(0));
        assert_eq!(crime_faction_witness(&[w(false, false)]), None);
        // a murder is reported by an alert, or a witness that knows the victim
        assert!(!murder_reported(false, &[w(false, true)]));
        assert!(murder_reported(true, &[]));
        assert!(murder_reported(false, &[Witness { knows_victim: true, ..w(false, true) }]));
        assert!(!murder_reported(false, &[Witness { knows_victim: true, ..w(false, false) }]));
        assert!(pickpocket_alarm(true, false, false, false));
        assert!(!pickpocket_alarm(true, true, false, false));
    }

    #[test]
    fn pickpocket_chance_decompiled() {
        // (r894) Skyrim.esm's settings: a 15-Pickpocket thief on a 15-skill NPC, a 10-gold 0.5-weight thing, unseen:
        // 15 + 20 - 3.75 + 20 - 1 - 2 = 48.25 -> 48; seen: -25 -> 23.25 -> 23
        let s = PickpocketSettings::SKYRIM;
        let i = PickpocketIn { thief_skill: 15.0, target_skill: 15.0, value: 10, weight: 0.5, detected: false };
        assert_eq!(pickpocket_chance(&i, &s, |c| c), 48);
        assert_eq!(pickpocket_chance(&PickpocketIn { detected: true, ..i }, &s, |c| c), 23);
        // the rounding is half up: 48.5 -> 49
        assert_eq!(pickpocket_chance(&PickpocketIn { weight: 0.4375, ..i }, &s, |c| c), 49);
        // clamped to [MinChance, MaxChance]: a 1000-gold thing 0, a master thief on nothing 90
        assert_eq!(pickpocket_chance(&PickpocketIn { value: 1000, ..i }, &s, |c| c), 0);
        assert_eq!(pickpocket_chance(&PickpocketIn { thief_skill: 100.0, value: 1, weight: 0.0, ..i }, &s, |c| c), 90);
        // the perk entry point runs before the clamp (Light Fingers' +20 on the 48.25)
        assert_eq!(pickpocket_chance(&i, &s, |c| c + 20.0), 68);
        // the exe's own defaults differ (MinChance 5, MaxChance 95, ActorSkillMult 0)
        assert_eq!(pickpocket_chance(&PickpocketIn { value: 1000, ..i }, &PickpocketSettings::ENGINE, |c| c), 5);
        // caught when chance <= roll (roll in 0..99): 48 succeeds on 0..47, is caught on 48..99
        assert!(!pickpocket_caught(48, 47) && pickpocket_caught(48, 48) && pickpocket_caught(0, 0) && !pickpocket_caught(90, 89));
        // the entry point functions
        let av = |a: u32| if a == 103 { 50.0 } else { 0.0 };
        assert_eq!(entry_point_apply(10.0, 2, &[20.0], &av), Some(30.0));
        assert_eq!(entry_point_apply(10.0, 1, &[100.0], &av), Some(100.0));
        assert_eq!(entry_point_apply(10.0, 14, &[103.0, 0.01], &av), Some(15.0));
        assert_eq!(entry_point_apply(10.0, 9, &[1.0], &av), None);
    }

    #[test]
    fn escape_and_werewolf() {
        let f = hold();
        let mut b = Bounty { violent: 0, non_violent: 30 };
        assert_eq!(escape_jail(&mut b, &f), 100);
        assert_eq!((b.violent, b.non_violent), (0, 130));
        let w = |ignores, detects| WerewolfWitness { ignores, detects };
        assert!(werewolf_reported(true, &[w(true, true), w(false, true)]));
        assert!(!werewolf_reported(true, &[w(true, true), w(false, false)]));
        assert!(!werewolf_reported(false, &[w(false, true)]));
    }

    #[test]
    fn the_comment_subtypes() {
        assert_eq!(CrimeType::Pickpocket.comment_subtypes(), (0x29, 0x2E));
        assert_eq!(CrimeType::Murder.comment_subtypes(), (0x2B, 0x2D));
        assert_eq!(CrimeType::Trespass.comment_subtypes(), (0x31, 0x30));
        assert_eq!(CrimeType::Werewolf.comment_subtypes(), (0x32, 0x32));
    }

    /// (r896) The trespass warning package's steps (0x140690220, 0x14067B3A0, 0x140742060; docs/re/CRIME.md 3b), iTrespassWarnings 2,
    /// fAITrespassWarningTimer 5 (Skyrim.esm), updates every second.
    #[test]
    fn r896_trespass_warnings_then_the_crime() {
        let mut w = TrespassWarn::new(2);
        let mut seen = Vec::new();
        for _ in 0..20 {
            let s = w.step(1.0, 5.0, true, false);
            if s != TrespassStep::Wait {
                seen.push(s);
            }
        }
        assert_eq!(&seen[..4], &[TrespassStep::Warn, TrespassStep::Warn, TrespassStep::Warn, TrespassStep::Crime { first: true }], "{seen:?}");
        assert!(seen[4..].iter().all(|s| *s == TrespassStep::Crime { first: false }), "{seen:?}");
        // leaving between warnings ends it with no crime
        let mut l = TrespassWarn::new(2);
        assert_eq!(l.step(1.0, 5.0, true, false), TrespassStep::Warn);
        assert_eq!(l.step(1.0, 5.0, false, false), TrespassStep::Left);
        assert!(!l.crime);
        // no warnings allowed, or a forcing warner: the crime at once
        assert_eq!(TrespassWarn::new(0).step(1.0, 5.0, true, false), TrespassStep::Crime { first: true });
        assert_eq!(TrespassWarn::new(2).step(1.0, 5.0, true, true), TrespassStep::Crime { first: true });
    }
}
