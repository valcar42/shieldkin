//! Assault, alarms, aggression and flee: who joins a fight and who runs. Decompiled from SkyrimVR.exe 1.4.15
//! (docs/re/AI.md section 19 has the pseudocode, the addresses and what is not decompiled). Pure decisions over plain
//! data: the caller (the sim's NPC runtime) gathers the inputs from its own world and applies the outputs.
//!
//! - Reactions: `relationship_reaction`, `faction_pair_reaction`, `reaction` (`Actor::GetFactionReaction` 0x1405FF8E0 over
//!   `Character::sub_1405F7200` 0x1405FF970): 0 neutral, 1 enemy, 2 ally, 3 friend.
//! - Aggression: `hostile_on_sight` (`Character::sub_1405E7610` 0x1405EFD30, SE 36534): does A attack B on sight, by A's
//!   AIDT aggression (0 unaggressive, 1 aggressive, 2 very aggressive, 3 frenzied).
//! - A hit: `FriendHits` (ExtraFriendHits, type 0x44) and `on_hit` (the victim's turn, 0x140631470, SE 37672): ignore, tolerate
//!   (a friend or ally allowed iFriendHit/iAllyHit hits), or the crime path.
//! - The alarm: `assault_alarm` (`Character::sub_1405DE870` 0x1405E6EC0, SE 36430), `crime_broadcast_responds`
//!   (0x14067D8B0, SE 38667: the crime area; iCrimeAlarmRecDistance), `should_help` (0x1405F0290, SE 36536: AIDT assistance and
//!   morality) and `joins_fight` (0x1407D16C0, SE 45579).
//! - Flee: `CombatState` (the combat state's ctor 0x1407D5090, ratio update 0x1407D5F50, `CheckShouldFlee` 0x1407D60C0,
//!   Boost Confidence 0x1407D5E20), `confidence_threshold` (0x14019DB70), `strength` (0x14062DD90) and
//!   `flees_before_combat` (0x140680550, SE 38717: an unaggressive actor facing an attacker).
//!
//! Data: tools/re/assault_export.py (`assault.txt`: GM settings, FA/FR factions and reactions, RL relationships, AI AIDT,
//! NF factions and crime faction), parsed by `Catalog`. Settings: the ESM's value wins over the exe default
//! (`Settings::SKYRIM` vs `Settings::ENGINE`).
use super::engine_rng;
use crate::rng::Rolls;
use std::collections::BTreeMap;

pub type FormId = u32;

// ---------------------------------------------------------------------------------------------------------------------
// Settings
// ---------------------------------------------------------------------------------------------------------------------

/// The game settings these rules read.
#[derive(Clone, Debug, PartialEq)]
pub struct Settings {
    /// iFriendHitCombatAllowed (exe 3, Skyrim.esm 4), iFriendHitNonCombatAllowed (0), iAllyHitCombatAllowed (1000),
    /// iAllyHitNonCombatAllowed (3): how many hits in `friend_hit_timer` a friend / ally ignores. 1000 and up: any number.
    pub friend_hit_combat_allowed: i32,
    pub friend_hit_non_combat_allowed: i32,
    pub ally_hit_combat_allowed: i32,
    pub ally_hit_non_combat_allowed: i32,
    /// fFriendHitTimer (10 s): hits older than this are forgotten. fFriendMinimumLastHitTime (0.5 s): a hit that comes
    /// sooner than this after the last recorded one is not counted.
    pub friend_hit_timer: f32,
    pub friend_minimum_last_hit_time: f32,
    /// iCrimeAlarmRecDistance (4000) and iCrimeAlarmLowRecDistance (2000), game units.
    pub crime_alarm_rec_distance: i32,
    pub crime_alarm_low_rec_distance: i32,
    /// iNumberGuardsCrimeResponse (4), iCrimeCommentNumber (2).
    pub number_guards_crime_response: i32,
    pub crime_comment_number: i32,
    /// iRelationship{Lover, Ally, Confidant, Friend, Acquaintance, Rival, Foe, Enemy, Archnemesis}Value, indexed by the
    /// REL rank 0..=8 (400, 300, 200, 100, 0, -100, -200, -300, -400).
    pub relationship: [i32; 9],
    /// fConfidence{Cowardly, Cautious, Average, Brave, Foolhardy}, indexed by the AIDT confidence 0..=4 (exe 1000, 2, 1,
    /// 0.5, 0; Skyrim.esm 1000, 0.375, 0.15, 0.0375, 0).
    pub confidence: [f32; 5],
    /// fCombatConfidenceModifierMin / Max (exe -0.5 / 0.5; Skyrim.esm -0.25 / 1.0): the random offset each combat state
    /// adds to a cautious, average or brave actor's confidence.
    pub confidence_modifier_min: f32,
    pub confidence_modifier_max: f32,
    /// fCombatThreatRatioUpdateTime (5), fCombatStrengthUpdateTime (1), fCombatGroupCombatStrengthUpdateTime (2).
    pub threat_ratio_update_time: f32,
    pub strength_update_time: f32,
    pub group_strength_update_time: f32,
    /// fArmorScalingFactor (exe 0.15, Skyrim.esm 0.12).
    pub armor_scaling_factor: f32,
}

impl Default for Settings {
    fn default() -> Settings {
        Settings::ENGINE
    }
}

impl Settings {
    /// The exe's defaults.
    pub const ENGINE: Settings = Settings {
        friend_hit_combat_allowed: 3,
        friend_hit_non_combat_allowed: 0,
        ally_hit_combat_allowed: 1000,
        ally_hit_non_combat_allowed: 3,
        friend_hit_timer: 10.0,
        friend_minimum_last_hit_time: 0.5,
        crime_alarm_rec_distance: 4000,
        crime_alarm_low_rec_distance: 2000,
        number_guards_crime_response: 4,
        crime_comment_number: 2,
        relationship: [400, 300, 200, 100, 0, -100, -200, -300, -400],
        confidence: [1000.0, 2.0, 1.0, 0.5, 0.0],
        confidence_modifier_min: -0.5,
        confidence_modifier_max: 0.5,
        threat_ratio_update_time: 5.0,
        strength_update_time: 1.0,
        group_strength_update_time: 2.0,
        armor_scaling_factor: 0.15,
    };

    /// With Skyrim.esm's overrides (the exported `GM` lines of assault.txt).
    pub const SKYRIM: Settings = Settings {
        friend_hit_combat_allowed: 4,
        confidence: [1000.0, 0.375, 0.15, 0.0375, 0.0],
        confidence_modifier_min: -0.25,
        confidence_modifier_max: 1.0,
        armor_scaling_factor: 0.12,
        ..Settings::ENGINE
    };

    /// The exe defaults with the `GM name value` lines of assault.txt applied.
    pub fn from_catalog(c: &Catalog) -> Settings {
        let mut s = Settings::ENGINE;
        let g = |n: &str| c.gm.get(n).copied();
        macro_rules! set_i {
            ($f:ident, $n:expr) => {
                if let Some(v) = g($n) {
                    s.$f = v as i32;
                }
            };
        }
        macro_rules! set_f {
            ($f:ident, $n:expr) => {
                if let Some(v) = g($n) {
                    s.$f = v;
                }
            };
        }
        set_i!(friend_hit_combat_allowed, "iFriendHitCombatAllowed");
        set_i!(friend_hit_non_combat_allowed, "iFriendHitNonCombatAllowed");
        set_i!(ally_hit_combat_allowed, "iAllyHitCombatAllowed");
        set_i!(ally_hit_non_combat_allowed, "iAllyHitNonCombatAllowed");
        set_f!(friend_hit_timer, "fFriendHitTimer");
        set_f!(friend_minimum_last_hit_time, "fFriendMinimumLastHitTime");
        set_i!(crime_alarm_rec_distance, "iCrimeAlarmRecDistance");
        set_i!(crime_alarm_low_rec_distance, "iCrimeAlarmLowRecDistance");
        set_i!(number_guards_crime_response, "iNumberGuardsCrimeResponse");
        set_i!(crime_comment_number, "iCrimeCommentNumber");
        set_f!(confidence_modifier_min, "fCombatConfidenceModifierMin");
        set_f!(confidence_modifier_max, "fCombatConfidenceModifierMax");
        set_f!(threat_ratio_update_time, "fCombatThreatRatioUpdateTime");
        set_f!(strength_update_time, "fCombatStrengthUpdateTime");
        set_f!(group_strength_update_time, "fCombatGroupCombatStrengthUpdateTime");
        set_f!(armor_scaling_factor, "fArmorScalingFactor");
        for (i, n) in ["Cowardly", "Cautious", "Average", "Brave", "Foolhardy"].iter().enumerate() {
            if let Some(v) = g(&format!("fConfidence{n}")) {
                s.confidence[i] = v;
            }
        }
        for (i, n) in ["Lover", "Ally", "Confidant", "Friend", "Acquaintance", "Rival", "Foe", "Enemy", "Archnemesis"].iter().enumerate() {
            if let Some(v) = g(&format!("iRelationship{n}Value")) {
                s.relationship[i] = v as i32;
            }
        }
        s
    }
}

// ---------------------------------------------------------------------------------------------------------------------
// Reactions
// ---------------------------------------------------------------------------------------------------------------------

/// `FIGHT_REACTION`: how one actor regards another (REL ranks and FACT XNAM use the same codes).
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum Reaction {
    Neutral = 0,
    Enemy = 1,
    Ally = 2,
    Friend = 3,
}

impl Reaction {
    pub fn from_code(c: u32) -> Reaction {
        match c {
            1 => Reaction::Enemy,
            2 => Reaction::Ally,
            3 => Reaction::Friend,
            _ => Reaction::Neutral,
        }
    }
    /// Ally or friend (reaction 2 or 3, as `acquire.rs` uses).
    pub fn is_friendly(self) -> bool {
        matches!(self, Reaction::Ally | Reaction::Friend)
    }
}

/// The start of `Character::sub_1405F7200` (0x1405FF970) for two NPCs: the relationship value (the REL rank's setting,
/// `BGSRelationship::GetRelationship` 0x140355D30 finds the pair either way round; no relationship: the Acquaintance value, 0)
/// gives: at least iRelationshipConfidantValue (200): ally; above Acquaintance (0): friend; below iRelationshipFoeValue
/// (-200): enemy; else neutral.
pub fn relationship_reaction(value: i32, s: &Settings) -> Reaction {
    if value >= s.relationship[2] {
        Reaction::Ally
    } else if value > s.relationship[4] {
        Reaction::Friend
    } else if value < s.relationship[6] {
        Reaction::Enemy
    } else {
        Reaction::Neutral
    }
}

/// One step of the faction loop (0x1405FFC2F..): neutral takes any reaction, an enemy is replaced by any non-neutral one
/// (the last wins), a friend becomes an ally, an ally stays (and ends the loop).
pub fn merge_reaction(cur: Reaction, r: Reaction) -> Reaction {
    match cur {
        Reaction::Neutral => r,
        Reaction::Enemy => {
            if r != Reaction::Neutral {
                r
            } else {
                Reaction::Enemy
            }
        }
        Reaction::Friend => {
            if r == Reaction::Ally {
                Reaction::Ally
            } else {
                Reaction::Friend
            }
        }
        Reaction::Ally => Reaction::Ally,
    }
}

/// FACT XNAM: faction -> (other faction -> combat reaction). Only A's faction's own list is read (not B's).
pub type FactionReactions = BTreeMap<(FormId, FormId), Reaction>;

/// The faction-to-faction part of `Character::sub_1405F7200`: for each of A's factions (outer) and each of B's (inner), the
/// reaction A's faction lists toward B's faction merges into `start` (`relationship_reaction`). A faction list holds only
/// the factions with rank >= 0 (`TESActorBaseData` list copy 0x14019B6B0 skips rank -1; a faction change with rank -1
/// removes one, 0x14019B540): pass them filtered, in list order.
pub fn faction_pair_reaction(start: Reaction, a: &[FormId], b: &[FormId], table: &FactionReactions) -> Reaction {
    let mut cur = start;
    'outer: for fa in a {
        for fb in b {
            if let Some(&r) = table.get(&(*fa, *fb)) {
                cur = merge_reaction(cur, r);
            }
            if cur == Reaction::Ally {
                break 'outer;
            }
        }
    }
    cur
}

/// What A thinks of B when B is not the player: relationship, then factions.
pub fn reaction(rel_value: i32, a: &[FormId], b: &[FormId], table: &FactionReactions, s: &Settings) -> Reaction {
    let start = relationship_reaction(rel_value, s);
    if start == Reaction::Ally {
        return Reaction::Ally; // the engine returns 2 before looking at factions
    }
    faction_pair_reaction(start, a, b, table)
}

// ---------------------------------------------------------------------------------------------------------------------
// Aggression: does A attack B on sight
// ---------------------------------------------------------------------------------------------------------------------

/// How `Character::sub_1405E7610` is called: `Cached` (-1: `GetHostileToActor`, `StartCombat`, the alarms; keeps its answer
/// in the ActorKnowledge for the frame), `Normal` (0) and `Forced` (1: `CanAttackActor`, whether an actor may join a
/// combat group).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SightMode {
    Cached,
    Normal,
    Forced,
}

/// The inputs of `hostile_on_sight`: A is the actor deciding, B the one it sees. Each field names the engine value.
#[derive(Clone, Debug)]
pub struct OnSight {
    /// A's AIDT aggression (actor value 0): -1 never; 0..=3.
    pub aggression: i32,
    pub mode: SightMode,
    /// A and B are the same actor.
    pub same_actor: bool,
    /// A is the player's teammate (+0xE0 bit 26) or a commanded actor (+0x1FE bit 0), and so has a master.
    pub has_master: bool,
    /// Master branch: B is not alive in combat terms: `IsInCombat` (vfunc +0x728) is false.
    pub target_in_combat: bool,
    /// Master branch: B is a child (vfunc +0x2F0).
    pub target_is_child: bool,
    /// Master branch: B is the combat target of the master or of A.
    pub target_fights_master_or_me: bool,
    /// B has a master (a teammate: the player; a commanded actor: its commander): A's answer is then its answer for that
    /// master (the caller calls again with the master as B; this is only the flag).
    pub target_has_master: bool,
    pub target_is_player: bool,
    /// A is a teammate (+0xE0 bit 26).
    pub me_teammate: bool,
    /// A is a guard (+0xE0 bit 30).
    pub me_guard: bool,
    /// A's +0x1FC bit 11: set by the assault alarm on an actor that saw the player hit it and ignored the crime.
    pub me_hit_by_player_flag: bool,
    /// A's +0x1FC & 0x10800 == 0x10800.
    pub me_flags_10800: bool,
    /// `Character::sub_1405EC080(A)`: A attacks the player on sight (flag, or the crime faction's bounty over
    /// iAttackOnSightViolent / NonViolent).
    pub me_attacks_player_on_sight: bool,
    /// `Character::sub_1405DFE80(A)`: A's crime faction has the player resisting arrest (fResistArrestTimer) or A is in a
    /// faction at war with the player.
    pub me_hostile_to_player_faction: bool,
    /// The player's process +0x13A byte (`FUN_14064F1F0`), and the player's +0x25A bit 6.
    pub player_flag_13a: bool,
    pub player_flag_25a_bit6: bool,
    /// B's +0x1FC bit 15.
    pub target_flag_bit15: bool,
    /// `reaction(A, B)`: from the ActorKnowledge when it has one (cached), else `Character::sub_1405F7200`.
    pub reaction: Reaction,
    /// B's combat target is A (`IsCombatTarget(B, A)`) and B is not fleeing: B is already coming for A.
    pub target_attacking_me: bool,
    /// B's AIDT aggression.
    pub target_aggression: i32,
}

/// `Character::sub_1405E7610` (0x1405EFD30, SE 36534): does A attack B on sight? `perk_override` is the result of
/// `ApplyPerkEntries(7, A, B)` (entry point 7 can change it); `None` leaves the answer.
///
/// ```text
/// aggression == -1 or B == A: no
/// A has a master (teammate / commanded):
///     (unless B is the player, the player's flag 0x13A is clear, and A is a teammate that was hit (flag 11) or attacks the
///      player on sight with aggression >= 1, or flags 0x10800 are both set)
///         B must be in combat, not a child, and the target of the master or of A; else no
///     yes
/// B has a master: the answer for that master
/// aggression == 3: yes
/// B is the player:
///     B's flag 15: the table below
///     A not a guard, or (player flag 25A.6 clear and A not hostile to the player's faction):
///         player flag 13A clear and A's flag 11: yes
///         else the table
///     A is a guard otherwise: yes
/// the table (reaction r; "forced" when mode is Forced, or B is already attacking A):
///     not forced: aggression 0: r enemy and B's flag 15;  1: r enemy;  2: r neutral or enemy
///     forced:     yes, unless r is ally or friend and B is not frenzied
/// ```
pub fn hostile_on_sight(i: &OnSight, perk_override: Option<bool>) -> bool {
    if i.aggression == -1 || i.same_actor {
        return false;
    }
    if i.has_master {
        let mut r = true;
        let skip = (!i.target_is_player || i.player_flag_13a)
            || ((!i.me_teammate || (!i.me_hit_by_player_flag && (!i.me_attacks_player_on_sight || i.aggression < 1))) && !i.me_flags_10800);
        if skip && (!i.target_in_combat || i.target_is_child || !i.target_fights_master_or_me) {
            r = false;
        }
        return r;
    }
    if i.target_has_master {
        return false; // the caller asks again with the master as B
    }
    if i.aggression == 3 {
        return true;
    }
    let forced = i.mode == SightMode::Forced || (i.mode == SightMode::Cached && !i.target_is_player && i.target_attacking_me);
    let table = |forced: bool| -> bool {
        if !forced {
            match i.aggression {
                0 => i.reaction == Reaction::Enemy && i.target_flag_bit15,
                1 => i.reaction == Reaction::Enemy,
                2 => (i.reaction as u32) < 2,
                _ => true,
            }
        } else {
            !(i.target_aggression != 3 && i.reaction.is_friendly())
        }
    };
    let result = if i.target_is_player {
        if i.target_flag_bit15 {
            table(forced)
        } else if !i.me_guard || (!i.player_flag_25a_bit6 && !i.me_hostile_to_player_faction) {
            if !i.player_flag_13a && i.me_hit_by_player_flag {
                true
            } else {
                table(forced)
            }
        } else {
            true
        }
    } else {
        table(forced)
    };
    perk_override.unwrap_or(result)
}

/// (r1004) An actor that watches a target inside its aggro radii: the engine's guard-package data (`GuardPackageData` +0x10 warnings, +0x14
/// timer), zero when the watch begins and whenever the target leaves every radius.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct AggroWatch {
    pub timer: f32,
    pub warnings: i32,
}

/// What `aggro_step` says this moment.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AggroAct {
    /// The target is outside every radius: the watch ends.
    Left,
    Watch,
    /// It says its warning line.
    Warn,
    /// It attacks. `warned_out`: the target stood in the warn radii until the warnings ran out; false: it is inside the attack radius.
    Attack { warned_out: bool },
    /// Aggression 0 and Confidence 0 where another would attack: it runs (`Actor::InitiateFlee`), it never fights.
    Flee,
}

/// The warnings a guard package without data allows (0x140679390: `iVar7 = 2`): it attacks once it has said MORE than this many.
pub const AGGRO_WARNINGS: i32 = 2;

/// The aggro radius behaviour toward a target at squared distance `d2` (0x140679390, SE 14330's u16 radii; docs/re/AI.md 19.11). Inside
/// `attack`: at once. Inside `warn_attack`: a warning each `interval` (fWarningTimer 5 s), counted, and the attack one interval after the
/// last. Inside `warn` only: a warning each interval, never counted. `can_warn`: it detects the target (the line waits for it).
/// Not here: the timer stands still while the actor speaks a line (its length is each voice file's).
pub fn aggro_step(w: &mut AggroWatch, ai: &AiData, d2: f32, dt: f32, interval: f32, can_warn: bool) -> AggroAct {
    let within = |r: u32| d2 < (r as f32) * (r as f32);
    let (attack, warn_attack) = (within(ai.attack), within(ai.warn_attack));
    let warn_only = !warn_attack && within(ai.warn);
    if !attack && !warn_attack && !warn_only {
        *w = AggroWatch::default();
        return AggroAct::Left;
    }
    w.timer += dt;
    if !attack {
        let due = w.timer >= interval;
        if !(due && AGGRO_WARNINGS < w.warnings) {
            if !(due && can_warn) {
                return AggroAct::Watch;
            }
            w.timer = 0.0;
            w.warnings += !warn_only as i32;
            return AggroAct::Warn;
        }
    }
    if ai.aggression == 0 && ai.confidence == 0 {
        return AggroAct::Flee;
    }
    AggroAct::Attack { warned_out: !attack }
}

/// `Actor::CanAttackActor` (0x1405EFC20, SE 36532): may A attack B (used by the combat manager to let an actor into a group).
pub fn can_attack(a_is_player_mount: bool, a_teammate: bool, b_teammate: bool, b_is_player: bool, both_brawling: bool, same: bool, on_sight_forced: bool) -> bool {
    if same {
        return false;
    }
    if both_brawling {
        return true; // Character::sub_140624AF0 on both
    }
    if !b_is_player && (a_is_player_mount || a_teammate || b_teammate) {
        return true;
    }
    on_sight_forced
}

// ---------------------------------------------------------------------------------------------------------------------
// A hit: friend hits and the victim's response
// ---------------------------------------------------------------------------------------------------------------------

/// ExtraFriendHits (BSExtraDataList type 0x44; 0x140149550 / 0x1401496B0 / 0x140122AE0): the times of the recent hits.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct FriendHits {
    pub times: Vec<f32>,
}

impl FriendHits {
    /// `register_and_count` (0x140122AE0): drop the hits older than fFriendHitTimer, add this one unless the last recorded
    /// is under fFriendMinimumLastHitTime old, and return the count.
    pub fn register(&mut self, now: f32, s: &Settings) -> u32 {
        self.expire(now, s);
        let sooner = self.times.last().is_some_and(|&t| now - t < s.friend_minimum_last_hit_time);
        if !sooner {
            self.times.push(now);
        }
        self.expire(now, s);
        self.times.len() as u32
    }
    fn expire(&mut self, now: f32, s: &Settings) {
        self.times.retain(|&t| now - t <= s.friend_hit_timer);
    }
    /// The counter is removed (a victim allowed 1000 hits or more, or flagged: 0x140122C80).
    pub fn reset(&mut self) {
        self.times.clear();
    }
}

/// The inputs of the victim's turn after being hit (`Character::sub_140628...` at 0x140631470, SE 37672), V the victim, X
/// the attacker.
#[derive(Clone, Debug)]
pub struct HitIn {
    /// V is dead (vfunc +0x4D0 with 1), a ghost (`Actor::GetGhost`), X is V or null, X has no process, or X's equipped
    /// weapon has flag 0x1000 at +0x198: V does nothing.
    pub ignored: bool,
    pub x_is_player: bool,
    /// V has a combat controller (V is in combat) and X is one of its targets (0x14050E070).
    pub v_has_controller: bool,
    pub x_is_v_target: bool,
    /// What V thinks of the player (`Actor::GetFactionReaction`), and V's follow target is the player (`sub_1405F6810`).
    pub reaction_to_player: Reaction,
    pub v_follows_player: bool,
    /// V's form flag 0x100000 (+0x10 bit 20): any number of hits is allowed.
    pub v_form_flag_100000: bool,
    /// The comment is allowed: `Character::sub_1405D2330` is false, V is not in dialogue and `sub_1405D17C0(V, 5)` is false.
    pub can_comment: bool,
    /// V owns something the hit counts as trespass against: V has an owner (`TESObjectREFR::GetOwner`) that resolves.
    pub v_owned: bool,
    /// V's group already lists X as a target and X's process flag 0x136.2 is clear: not a new offence.
    pub already_known_offender: bool,
    /// V is a guard (+0xE0 bit 30); X is a guard; X is in combat (X +0x1F0 non-null).
    pub v_guard: bool,
    pub x_guard: bool,
    pub x_in_combat: bool,
    /// V is in combat / is fleeing / is the player.
    pub v_in_combat: bool,
    pub v_fleeing: bool,
    pub v_is_player: bool,
    /// `Actor::CanAttackActor(V, X)` and `IsDoingFavor(X)`.
    pub v_can_attack_x: bool,
    pub x_doing_favor: bool,
    /// V's flags >> 14 & 1.
    pub v_flag_14: bool,
}

/// What the victim does.
#[derive(Clone, Debug, PartialEq)]
pub struct HitOut {
    /// Nothing (the early returns).
    pub ignore: bool,
    /// A friend or ally within its allowance: `Some(comment)`; the turn ends here.
    pub tolerated: Option<bool>,
    /// The hit count and the allowance, when the friend rule ran.
    pub count_allowed: Option<(u32, i32)>,
    /// `Actor::TrespassAlarm` (the owned case) instead of the assault alarm.
    pub trespass_alarm: bool,
    /// `Actor::SendAssaultAlarm` is called (it may still decide there is no crime: `assault_alarm`), possibly twice in the engine; once here.
    pub assault_alarm: bool,
    /// `ActorProcess::Assault` (0x140658FA0): V's AI reacts (fights, flees or yields by its own data).
    pub react: bool,
    /// The combat controller is told it was attacked (0x14050DD90): sets the combat state's last-attacked time, the group's
    /// target position, and caps its stealth points at fCombatStealthPointAttackedMaxValue (50).
    pub controller_notified: bool,
}

/// The victim's response to a hit (0x140631470, SE 37672).
///
/// 1. V dead, a ghost, X null / V, X without a process or with the flagged weapon: nothing. Calm effects on V end (archetype 6).
/// 2. If V is not already fighting X: X the player, V an ally or friend of the player (or following it): the allowance is
///    iFriendHit (friend) or iAllyHit (ally) `Combat` when V has a controller, else `NonCombat` (1000 for a flagged V; 1000
///    and up reset the counter). Allowance >= 1 and the hits in the last fFriendHitTimer seconds (hits closer than
///    fFriendMinimumLastHitTime count once, this one included) not above it: tolerated; V comments (a line, subtype 0x1D)
///    only if allowed, and the turn ends.
/// 3. Past the allowance, or not a friend: an owned V gets a trespass alarm; otherwise, for a new offence, the assault alarm.
/// 4. A new offence by anyone: a guard V with no controller reports an NPC attacker that is itself in combat; V that may
///    attack X (or X does a favor), V not the player: if V has no controller and X is no guard, V that neither fights, flees
///    nor already raised the alarm raises it; V reacts (`ActorProcess::Assault`) unless its flag 14 is set.
/// 5. If X is a known target nothing more; else a V not fighting and not the player's X raises the alarm; V's controller is told.
pub fn on_hit(i: &HitIn, hits: &mut FriendHits, now: f32, s: &Settings) -> HitOut {
    let mut o = HitOut { ignore: false, tolerated: None, count_allowed: None, trespass_alarm: false, assault_alarm: false, react: false, controller_notified: false };
    if i.ignored {
        o.ignore = true;
        return o;
    }
    let mut alarmed = false;
    let mut new_offence = !i.already_known_offender;
    let tgt_known = i.v_has_controller && i.x_is_v_target;
    if !tgt_known {
        if i.x_is_player {
            let friendly = i.reaction_to_player.is_friendly() || i.v_follows_player;
            if friendly {
                let n = if i.v_form_flag_100000 {
                    1000
                } else if i.reaction_to_player == Reaction::Friend {
                    if i.v_has_controller { s.friend_hit_combat_allowed } else { s.friend_hit_non_combat_allowed }
                } else if i.v_has_controller {
                    s.ally_hit_combat_allowed
                } else {
                    s.ally_hit_non_combat_allowed
                };
                if n >= 1 {
                    if n >= 1000 {
                        hits.reset();
                    }
                    let c = hits.register(now, s);
                    o.count_allowed = Some((c, n));
                    if c as i64 <= n as i64 {
                        o.tolerated = Some(i.can_comment);
                        return o;
                    }
                }
            }
            if i.v_owned {
                o.trespass_alarm = true;
                new_offence = true;
            } else if new_offence {
                o.assault_alarm = true;
                alarmed = true;
            }
        }
        // the common tail
        if new_offence {
            if !i.x_is_player && i.v_guard && !i.v_has_controller && i.x_in_combat {
                if !alarmed {
                    o.assault_alarm = true;
                }
                return o;
            }
            if (i.v_can_attack_x || i.x_doing_favor) && !i.v_is_player {
                if !i.v_has_controller && !i.x_guard && !(i.v_in_combat || i.v_fleeing || alarmed) {
                    o.assault_alarm = true;
                    alarmed = true;
                }
                if !i.v_flag_14 {
                    o.react = true;
                }
            }
        }
    }
    if !alarmed && new_offence && !i.v_in_combat && !i.x_is_player {
        o.assault_alarm = true;
    }
    if !i.v_flag_14 && i.v_has_controller {
        o.controller_notified = true;
    }
    o
}

// ---------------------------------------------------------------------------------------------------------------------
// The assault alarm and the crime area
// ---------------------------------------------------------------------------------------------------------------------

/// `Character::sub_1405DE870` (0x1405E6EC0, SE 36430): V reports an assault by X.
#[derive(Clone, Debug)]
pub struct AlarmIn {
    pub v_has_process: bool,
    pub v_in_kill_move: bool,
    /// X is the player and the player's +0x12D4 bit 2 is clear: no crime.
    pub x_is_player: bool,
    pub player_crime_enabled: bool,
    /// V and X are both in a brawl (`Character::sub_140624AF0`, a vfunc +0x6A8 test): no crime.
    pub both_brawling: bool,
    pub x_guard: bool,
    /// `hostile_on_sight(V, X, V's aggression, Normal)`: V would have attacked X anyway: no crime.
    pub v_hostile_on_sight: bool,
    /// V's faction ignores assault (`Actor::sub_1405D3700(V, 3, X, V, bounty)`, FACT flag "ignore assault", and the victim not in the crime faction's reach).
    pub crime_ignored: bool,
    /// V detects X (`RequestDetectionLevel(V, X, 3) > 0`).
    pub v_detects_x: bool,
    /// V is in combat.
    pub v_in_combat: bool,
    /// Some witness that detects X shares V's crime faction (`IsInSharedCrimeFaction` and detects the player).
    pub witness_in_crime_faction: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AlarmOut {
    /// No crime is recorded.
    None,
    /// The crime is ignored by V's faction; X is the player and V saw it: V's +0x1FC bit 11 is set, so V attacks the player
    /// on sight (`hostile_on_sight` `me_hit_by_player_flag`) instead of reporting.
    Retaliate,
    /// An assault crime (type 3) is created with the bounty of V's crime faction (CRVA assault, else iCrimeGoldAttack), the
    /// witnesses are collected, `V` itself witnesses when `v_witnesses`, and the area is alarmed (`crime_broadcast_responds`).
    Reported { v_witnesses: bool },
}

/// The gate of `SendAssaultAlarm`.
pub fn assault_alarm(i: &AlarmIn) -> AlarmOut {
    if !i.v_has_process || i.v_in_kill_move || (i.x_is_player && !i.player_crime_enabled) || i.both_brawling || i.x_guard || i.v_hostile_on_sight {
        return AlarmOut::None;
    }
    if i.crime_ignored {
        return if i.x_is_player && i.v_detects_x { AlarmOut::Retaliate } else { AlarmOut::None };
    }
    AlarmOut::Reported { v_witnesses: i.witness_in_crime_faction || (!i.v_in_combat && i.v_detects_x) }
}

/// One responder of the crime area (`ProcessLists` crime alarm, 0x14067D8B0, SE 38667), for each actor R in the four process lists.
#[derive(Clone, Debug)]
pub struct Responder {
    /// R is alive, enabled (form flags & 0x820 == 0) and has a process.
    pub available: bool,
    /// R is in the same space (`Character::sub_140608DE0` equal) as the criminal; its squared distance to the criminal; or,
    /// for another space, the squared distance to the nearest door of the criminal's cell that leads to R's space.
    pub same_space: bool,
    pub dist2_to_criminal: f32,
    pub dist2_to_linking_door: Option<f32>,
    /// R is a guard (+0xE0 bit 30) and no guard has answered this crime yet; or R is not a guard and is hostile on sight to the criminal.
    pub guard: bool,
    pub guard_already_responded: bool,
    pub hostile_on_sight_to_criminal: bool,
    /// R shares the crime faction (`IsInSharedCrimeFaction(R, crime faction)`), is not ignoring crime (`sub_1405DD6F0`), its
    /// flags & 0x3C000 != 0x1C000, and is not in combat (unless the player's +0x12D3 bit 6 is set).
    pub in_crime_faction: bool,
    pub ignores_crime: bool,
    pub flags_3c000_ok: bool,
    pub in_combat: bool,
    pub player_flag_12d3_bit6: bool,
}

/// What R does.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Responds {
    No,
    /// `Actor::StartCombat(R, criminal)`: the crime is the player's.
    StartCombat,
    /// `Character::sub_1405F3450` (0x1405F3450, SE 36553): R runs the alarm package (type 0x15) against the criminal; a guard
    /// goes to arrest or attack (`iNumberGuardsCrimeResponse` guards at most; a player with bounty over the on-sight
    /// limits is attacked: `ActorProcess::Assault`).
    Alarm,
}

/// The radius test of the crime area: same space: within iCrimeAlarmRecDistance (4000) of the criminal; another space:
/// within iCrimeAlarmLowRecDistance (2000) of a door of the criminal's cell that leads to R's space.
pub fn crime_broadcast_responds(r: &Responder, crime_is_players: bool, s: &Settings) -> Responds {
    if !r.available {
        return Responds::No;
    }
    let near = if r.same_space {
        let d = s.crime_alarm_rec_distance as f32;
        r.dist2_to_criminal <= d * d
    } else {
        let d = s.crime_alarm_low_rec_distance as f32;
        r.dist2_to_linking_door.is_some_and(|x| x <= d * d)
    };
    if !near {
        return Responds::No;
    }
    let qualifies = (r.guard && !r.guard_already_responded) || (!r.guard && r.hostile_on_sight_to_criminal);
    if !(qualifies && r.in_crime_faction && !r.ignores_crime && r.flags_3c000_ok && (!r.in_combat || r.player_flag_12d3_bit6)) {
        return Responds::No;
    }
    if crime_is_players {
        Responds::StartCombat
    } else {
        Responds::Alarm
    }
}

// ---------------------------------------------------------------------------------------------------------------------
// Who helps whom
// ---------------------------------------------------------------------------------------------------------------------

/// The inputs of `Character::sub_1405E7B70` (0x1405F0290, SE 36536, the GetShouldHelp condition): does A help B? A and B
/// are first resolved: a commanded B is replaced by its commander (the call repeats), a commanded A by its commander as the
/// helper, a teammate A acts as the player.
#[derive(Clone, Debug)]
pub struct Help {
    pub same_actor: bool,
    /// A's AIDT assistance (actor value 5): 0 nobody, 1 allies, 2 friends and allies.
    pub assistance: i32,
    /// A's AIDT morality / responsibility (actor value 3): above 0, A will not help a wanted B.
    pub morality: i32,
    /// B is the player and `Character::sub_1405DFE80(A)` (A's faction wants the player), or B has guards after it
    /// (B's process +0x10 +0x390 >= 1), or B is wanted (process flag 0x136.2) and no member of B's group is hostile to A.
    pub b_wanted: bool,
    pub b_is_teammate: bool,
    pub b_aggression: i32,
    /// `reaction(A, B)`.
    pub reaction: Reaction,
    /// A is a teammate and B is the player: A helps unless it attacks the player on sight (`sub_1405EC080`).
    pub a_teammate: bool,
    pub b_is_player: bool,
    pub a_attacks_player_on_sight: bool,
}

/// `should_help` for the plain case (both non-commanded, A not a teammate of the player, B not a teammate): A helps B when
/// B is not wanted (or A has morality 0 or below), B's aggression is not 3, and A's assistance covers the reaction (1: ally;
/// 2: ally or friend). A is the same actor: yes. For a teammate A the engine asks the player's question about B (the
/// caller calls with the player as A); for the player as B, a teammate helps unless it attacks the player on sight.
pub fn should_help(h: &Help) -> bool {
    if h.same_actor {
        return true;
    }
    let free = !h.b_wanted || h.morality <= 0;
    if free && h.a_teammate && h.b_is_player {
        return !h.a_attacks_player_on_sight;
    }
    // a teammate A and another B: the engine goes on with (player, B): the caller does that
    if h.b_is_teammate {
        return false; // the engine goes on with (A, player): the caller does that
    }
    if !free {
        return false;
    }
    if h.b_aggression == 3 {
        return false;
    }
    match h.assistance {
        1 => h.reaction == Reaction::Ally,
        2 => h.reaction.is_friendly(),
        _ => false,
    }
}

/// `CombatManager` 0x1407D16C0 (SE 45579): may A join the fight B is in? A must help B and help none of the targets of B's
/// group, and be hostile on sight to none of B's group members.
pub fn joins_fight(helps_b: bool, helps_any_target_of_bs_group: bool, hostile_to_any_member_of_bs_group: bool) -> bool {
    helps_b && !helps_any_target_of_bs_group && !hostile_to_any_member_of_bs_group
}

// ---------------------------------------------------------------------------------------------------------------------
// Flee
// ---------------------------------------------------------------------------------------------------------------------

/// `CombatState::ctor` 0x1407D5090: the random offset added to a confidence of 1..=3 (one game-MT draw).
pub fn confidence_modifier(rolls: &mut Rolls, s: &Settings) -> f32 {
    engine_rng::mt_range(rolls, s.confidence_modifier_min, s.confidence_modifier_max)
}

/// `0x14019DB70`: the flee threshold for a (fractional) confidence: clamp to 0..=4, interpolate linearly between the
/// settings of the floor and ceiling.
pub fn confidence_threshold(x: f32, s: &Settings) -> f32 {
    let x = if x <= 4.0 { if x < 0.0 { 0.0 } else { x } } else { 4.0 };
    let lo = x as i32 as f32;
    let hi = if lo - x < 0.0 { lo + 1.0 } else { lo };
    let lo = if x - lo < 0.0 { lo - 1.0 } else { lo };
    let t = |i: f32| s.confidence[i as usize];
    (t(hi) - t(lo)) * (x - lo) + t(lo)
}

/// `Character::sub_140624F20` (0x14062DD90): an actor's combat strength = health / (1 - min(0.99, damageResist x
/// fArmorScalingFactor x 0.01 + base_reduction)) x offense. `base_reduction` is `Actor` vfunc +0x748; `offense` is its attack
/// damage (`Character::sub_1405E74C0`: the equipped weapons' damage, else unarmed, cached in the process).
pub fn strength(health: f32, damage_resist: f32, base_reduction: f32, offense: f32, s: &Settings) -> f32 {
    let mut r = s.armor_scaling_factor * damage_resist * 0.01 + base_reduction;
    if r >= 0.99 {
        r = 0.99;
    }
    (health / (1.0 - r)) * offense
}

/// One group member as the strength sums see it.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Side {
    pub strength: f32,
    pub fleeing: bool,
}

/// Own side: the actor's own strength (if above 0) plus every other member that is not fleeing (0x14079C010).
pub fn ally_strength(own: f32, others: &[Side]) -> f32 {
    let mut t = 0.0;
    if own > 0.0 {
        t += own;
    }
    for o in others {
        if !o.fleeing && o.strength > 0.0 {
            t += o.strength;
        }
    }
    t
}

/// The enemies' total (group +0xD0, 0x14079BCC0): every target that is not fleeing with strength >= 0.
pub fn enemy_strength(enemies: &[Side]) -> f32 {
    enemies.iter().filter(|e| !e.fleeing && e.strength >= 0.0).map(|e| e.strength).sum()
}

/// The part of the combat state the flee rules use (CombatState: +0x00 ratio, +0x04 fleeing, +0x28 last attacked, +0x6D
/// confidence, +0x70 modifier).
#[derive(Clone, Debug, PartialEq)]
pub struct CombatState {
    /// +0x00: allies' strength over the enemies' (100 until computed).
    pub ratio: f32,
    /// +0x04: the Flee behaviour is running (set by 0x14081DA90 when the Flee context starts; IsFleeing reads it).
    pub fleeing: bool,
    /// +0x28: the game time of the last hit on this actor (starts at -FLT_MAX).
    pub last_attacked: f32,
    /// +0x6D: the actor's confidence level 0..=4 (AIDT confidence at the time; Boost Confidence raises it).
    pub confidence: u8,
    /// +0x70.
    pub modifier: f32,
    /// +0xAC: the game time of the last ratio update.
    pub last_ratio_update: f32,
}

impl CombatState {
    /// The constructor (0x1407D5090 and the confidence read 0x1407D539F): `confidence` is the AIDT confidence, `modifier` a
    /// `confidence_modifier` draw.
    pub fn new(confidence: u8, modifier: f32, now: f32) -> CombatState {
        CombatState { ratio: 100.0, fleeing: false, last_attacked: f32::MIN, confidence, modifier, last_ratio_update: now }
    }

    /// The controller was told its actor was attacked (0x14050DD90 -> 0x1407D5930).
    pub fn attacked(&mut self, now: f32) {
        self.last_attacked = now;
    }

    /// Whether the ratio is due (every fCombatThreatRatioUpdateTime).
    pub fn ratio_due(&self, now: f32, s: &Settings) -> bool {
        s.threat_ratio_update_time <= now - self.last_ratio_update && now - self.last_ratio_update != s.threat_ratio_update_time
    }

    /// `0x1407D5F50`: the ratio, every fCombatThreatRatioUpdateTime. It is reset to 100 unless the actor is fleeing and moving; then
    /// it is recomputed only within 120 s of the last hit on the actor, for an actor whose aggression is not 3, and only
    /// when the enemies' total is above 0 (`ally` is `ally_strength`, `enemy` is `enemy_strength`).
    pub fn update_ratio(&mut self, now: f32, aggression: i32, fleeing_and_pathing: bool, ally: f32, enemy: f32) {
        self.last_ratio_update = now;
        if !fleeing_and_pathing {
            self.ratio = 100.0;
            if now - self.last_attacked < 120.0 && aggression != 3 && ally >= 0.0 && enemy > 0.0 {
                self.ratio = ally / enemy;
            }
        }
    }

    /// The confidence the check uses: the level plus the modifier, the modifier only for levels 1..=3 (`level & 0xFB != 0`).
    pub fn effective_confidence(&self) -> f32 {
        let mut x = self.confidence as f32;
        if self.confidence & 0xFB != 0 {
            x += self.modifier;
        }
        x
    }

    /// `CombatState::CheckShouldFlee` (0x1407D60C0, SE 45660): an actor in life state 7 (essential, down) or a child flees; else
    /// it flees when the threshold of its confidence is above the ratio. Foolhardy (4) with no modifier: threshold 0, never;
    /// cowardly (0): 1000, always.
    pub fn check_should_flee(&self, essential_down: bool, is_child: bool, s: &Settings) -> bool {
        if essential_down || is_child {
            return true;
        }
        confidence_threshold(self.effective_confidence(), s) > self.ratio
    }

    /// The "Boost Confidence" node (0x1407D5E20): while the level is under 4 and its own setting is under 100 (not cowardly),
    /// the level goes up by one.
    pub fn boost_confidence(&mut self, s: &Settings) -> bool {
        if self.confidence < 4 && s.confidence[self.confidence as usize] < 100.0 {
            self.confidence += 1;
            return true;
        }
        false
    }

    /// Entering the Flee behaviour (0x14081DA90).
    pub fn begin_flee(&mut self) {
        self.fleeing = true;
    }
}

/// `CombatBehaviorContextFlee::CheckShouldFlee` (0x14081DB30): the Flee selector's own gate: it stops when the actor has a
/// parent cell (`sub_1405D23A0` non-zero) and its combat target is in another one.
pub fn flee_context_continues(actor_has_cell: bool, same_cell_as_target: bool) -> bool {
    !(actor_has_cell && !same_cell_as_target)
}

/// `stops_fleeing`: the Movement and LowCombat trees re-ask `CheckShouldFlee` (0x1408325CA, 0x140841CC3); when it turns false
/// the Flee branch is left. The actor stops fleeing when the check is false, or the Flee context no longer applies, or the
/// target is gone (the group drops it: AI.md 12.6).
pub fn stops_fleeing(state: &CombatState, essential_down: bool, is_child: bool, context_continues: bool, s: &Settings) -> bool {
    !context_continues || !state.check_should_flee(essential_down, is_child, s)
}

/// `Character::sub_1406770D0` (0x140680550, SE 38717): an actor that is not in combat, with aggression 0 or below, runs from B
/// (B alive and attacking it on sight: `hostile_on_sight(B, A)`) when its strength over B's (B's 0 counts as 1) is under the
/// threshold of its confidence (no modifier: the plain AV). `a_confidence` is the confidence actor value truncated.
pub fn flees_before_combat(f: &Facing, s: &Settings) -> bool {
    if f.a_in_combat || f.b_dead || f.a_aggression > 0 || !f.b_hostile_on_sight_to_a {
        return false;
    }
    let b = if f.b_strength == 0.0 { 1.0 } else { f.b_strength };
    // 0x14019DB40: the setting of the level; a level above 4 reads 0
    let threshold = if (0..=4).contains(&f.a_confidence) { s.confidence[f.a_confidence as usize] } else { 0.0 };
    f.a_strength / b < threshold
}

/// The inputs of `flees_before_combat`: A the actor deciding, B the one that would attack it.
#[derive(Clone, Copy, Debug)]
pub struct Facing {
    pub a_in_combat: bool,
    pub b_dead: bool,
    /// A's AIDT aggression.
    pub a_aggression: i32,
    /// `hostile_on_sight(B, A)` (mode Cached).
    pub b_hostile_on_sight_to_a: bool,
    /// `strength` of each (`Character::sub_140624F20(actor, -1)`).
    pub a_strength: f32,
    pub b_strength: f32,
    /// A's confidence actor value truncated to an int.
    pub a_confidence: i32,
}

// ---------------------------------------------------------------------------------------------------------------------
// The data
// ---------------------------------------------------------------------------------------------------------------------

/// AIDT (TESAIForm +8, SE 14330): the packed AI data.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct AiData {
    pub aggression: u8,
    pub confidence: u8,
    pub energy: u8,
    pub morality: u8,
    pub mood: u8,
    pub assistance: u8,
    /// Aggro radius behaviour (bit 20).
    pub aggro_radius: bool,
    pub warn: u32,
    pub warn_attack: u32,
    pub attack: u32,
}

/// The ACBS template flag "use AI data" and "use factions" (TESActorBaseData +0x1A: bit 4 and bit 2).
pub const TEMPLATE_AI_DATA: u16 = 1 << 4;
pub const TEMPLATE_FACTIONS: u16 = 1 << 2;

#[derive(Clone, Debug, Default)]
struct AiRec {
    ai: AiData,
    template: FormId,
    tflags: u16,
}

#[derive(Clone, Debug, Default)]
struct NpcFactions {
    crime: FormId,
    factions: Vec<(FormId, i8)>,
}

/// assault.txt.
#[derive(Clone, Debug, Default)]
pub struct Catalog {
    pub gm: BTreeMap<String, f32>,
    /// FACT flags (DATA) by faction.
    pub faction_flags: BTreeMap<FormId, u32>,
    pub reactions: FactionReactions,
    /// REL: the pair (lower id, higher id) -> rank 0..=8.
    pub relationships: BTreeMap<(FormId, FormId), u8>,
    ai: BTreeMap<FormId, AiRec>,
    nf: BTreeMap<FormId, NpcFactions>,
    /// (r562) leveled character lists (LVLN, loadout.txt `N` lines): list -> its entries' forms (an NPC_ or another list). Empty: none
    /// known, and a "use factions" template that is a list resolves to no factions (as before). `with_char_lists` sets it.
    pub char_lists: BTreeMap<FormId, Vec<FormId>>,
}

fn hex(s: &str) -> Option<u32> {
    u32::from_str_radix(s, 16).ok()
}

fn kv<'a>(parts: &[&'a str], key: &str) -> Option<&'a str> {
    parts.iter().find_map(|p| p.strip_prefix(key).and_then(|r| r.strip_prefix('=')))
}

impl Catalog {
    pub fn parse(text: &str) -> Catalog {
        let mut c = Catalog::default();
        for line in text.lines() {
            let p: Vec<&str> = line.split_whitespace().collect();
            match p.first().copied() {
                Some("GM") if p.len() >= 3 => {
                    if let Ok(v) = p[2].parse::<f32>() {
                        c.gm.insert(p[1].to_string(), v);
                    }
                }
                Some("FA") if p.len() >= 2 => {
                    if let (Some(f), Some(fl)) = (hex(p[1]), kv(&p, "flags")) {
                        let b = (0..fl.len() / 2).filter_map(|i| u8::from_str_radix(&fl[2 * i..2 * i + 2], 16).ok()).collect::<Vec<_>>();
                        if b.len() >= 4 {
                            c.faction_flags.insert(f, u32::from_le_bytes([b[0], b[1], b[2], b[3]]));
                        }
                    }
                }
                Some("FR") if p.len() >= 5 => {
                    if let (Some(a), Some(b), Ok(r)) = (hex(p[1]), hex(p[2]), p[4].parse::<u32>()) {
                        c.reactions.insert((a, b), Reaction::from_code(r));
                    }
                }
                Some("RL") if p.len() >= 4 => {
                    if let (Some(a), Some(b), Ok(r)) = (hex(p[1]), hex(p[2]), p[3].parse::<u8>()) {
                        c.relationships.insert((a.min(b), a.max(b)), r);
                    }
                }
                Some("AI") if p.len() >= 3 => {
                    let n = |k: &str| kv(&p, k).and_then(|v| v.parse::<u32>().ok()).unwrap_or(0);
                    if let Some(id) = hex(p[1]) {
                        c.ai.insert(
                            id,
                            AiRec {
                                ai: AiData {
                                    aggression: n("agg") as u8,
                                    confidence: n("conf") as u8,
                                    energy: n("energy") as u8,
                                    morality: n("moral") as u8,
                                    mood: n("mood") as u8,
                                    assistance: n("assist") as u8,
                                    aggro_radius: n("radius") != 0,
                                    warn: n("warn"),
                                    warn_attack: n("warnattack"),
                                    attack: n("attack"),
                                },
                                template: kv(&p, "tplt").and_then(hex).unwrap_or(0),
                                tflags: kv(&p, "tflags").and_then(|v| u16::from_str_radix(v, 16).ok()).unwrap_or(0),
                            },
                        );
                    }
                }
                Some("NF") if p.len() >= 2 => {
                    if let Some(id) = hex(p[1]) {
                        let mut nf = NpcFactions { crime: kv(&p, "crime").and_then(hex).unwrap_or(0), factions: Vec::new() };
                        for f in kv(&p, "factions").unwrap_or("").split(',').filter(|s| !s.is_empty()) {
                            if let Some((a, r)) = f.split_once(':') {
                                if let (Some(a), Ok(r)) = (hex(a), r.parse::<i8>()) {
                                    nf.factions.push((a, r));
                                }
                            }
                        }
                        c.nf.insert(id, nf);
                    }
                }
                _ => {}
            }
        }
        c
    }

    /// The NPC's AI data after templates: an NPC whose template flags have "use AI data" takes its template's (resolved
    /// first when the template has one of its own, `TESActorBaseData::CopyFromTemplateForms` 0x140371D80).
    pub fn ai_data(&self, npc: FormId) -> Option<AiData> {
        self.ai_depth(npc, 0)
    }

    fn ai_depth(&self, npc: FormId, depth: u32) -> Option<AiData> {
        let r = self.ai.get(&npc)?;
        if r.tflags & TEMPLATE_AI_DATA != 0 && r.template != 0 && depth < 16 {
            if let Some(t) = self.ai_depth(r.template, depth + 1) {
                return Some(t);
            }
        }
        Some(r.ai)
    }

    /// `ai_data`, but None when a template the NPC takes its AI data from is not an NPC in the catalogue (a leveled list: which
    /// actor, and so which AI data, is the engine's pick at the spawn): the record's own AI data is not what the actor has.
    pub fn ai_data_resolved(&self, npc: FormId) -> Option<AiData> {
        let mut at = npc;
        for _ in 0..16 {
            let r = self.ai.get(&at)?;
            if r.tflags & TEMPLATE_AI_DATA == 0 || r.template == 0 {
                return Some(r.ai);
            }
            at = r.template;
        }
        None
    }

    /// (r613) `ai_data_resolved` for a placed leveled actor whose leveled list gave `pick` (the server's roll, leveledpick.rs): the
    /// template chain is walked while each record has "use AI data"; where it reaches a template that is no NPC_ here (the leveled
    /// list) the pick's AI data stands in, as the engine copies the generated NPC's from the pick (`CopyFromTemplateForms`). A record
    /// without the flag keeps its own (Bleak Falls Sanctum's sarcophagus sleepers 000B7989, 000567CB: Aggression 0 whatever the pick).
    pub fn ai_data_with_pick(&self, npc: FormId, pick: FormId) -> Option<AiData> {
        let mut at = npc;
        for _ in 0..16 {
            let r = self.ai.get(&at)?;
            if r.tflags & TEMPLATE_AI_DATA == 0 || r.template == 0 {
                return Some(r.ai);
            }
            if !self.ai.contains_key(&r.template) {
                return self.ai_data_resolved(pick);
            }
            at = r.template;
        }
        None
    }

    /// (r613) `factions` for a placed leveled actor whose list gave `pick`: the chain is walked while each record has "use factions";
    /// a template that is no NPC_ here (the list) gives the pick's factions. A record without the flag keeps its own.
    pub fn factions_with_pick(&self, npc: FormId, pick: FormId) -> Vec<FormId> {
        let mut at = npc;
        for _ in 0..16 {
            match self.ai.get(&at) {
                Some(r) if r.tflags & TEMPLATE_FACTIONS != 0 && r.template != 0 => {
                    if self.ai.contains_key(&r.template) || self.nf.contains_key(&r.template) {
                        at = r.template;
                    } else {
                        return self.factions(pick);
                    }
                }
                _ => return self.factions(at),
            }
        }
        Vec::new()
    }

    /// The factions of the NPC with rank >= 0 (after templates: "use factions"), in list order, and its crime faction.
    pub fn factions(&self, npc: FormId) -> Vec<FormId> {
        self.factions_depth(npc, 0).0
    }

    pub fn crime_faction(&self, npc: FormId) -> FormId {
        self.factions_depth(npc, 0).1
    }

    fn factions_depth(&self, npc: FormId, depth: u32) -> (Vec<FormId>, FormId) {
        let tpl = self.ai.get(&npc).filter(|r| r.tflags & TEMPLATE_FACTIONS != 0 && r.template != 0 && depth < 16);
        if let Some(r) = tpl {
            return self.factions_depth(r.template, depth + 1);
        }
        match self.nf.get(&npc) {
            Some(n) => (n.factions.iter().filter(|(_, r)| *r != -1).map(|(f, _)| *f).collect(), n.crime),
            None => self.list_factions(npc, depth).unwrap_or_default(),
        }
    }

    /// (r562) A "use factions" template that is a leveled character list (no NPC_ record here: `char_lists` has it): the engine copies
    /// the factions of the NPC_ it picks from the list at the actor's level (`CopyFromTemplateForms` on the generated NPC). Where every
    /// entry gives the same factions and crime faction the pick does not matter, and that answer is exact; where they differ (or an
    /// entry is unknown) None: the pick decides, not known here. MQ106's Sahloknir 00032D9B -> 0005EACE -> list 0005EACF: all 14
    /// entries give CreatureFaction 00000013 + DragonFaction 00032D9C, the faction that makes him the players' enemy.
    fn list_factions(&self, list: FormId, depth: u32) -> Option<(Vec<FormId>, FormId)> {
        let entries = self.char_lists.get(&list).filter(|e| !e.is_empty() && depth < 16)?;
        let mut got: Option<(Vec<FormId>, FormId)> = None;
        for &e in entries {
            let f = if self.ai.contains_key(&e) || self.nf.contains_key(&e) { self.factions_depth(e, depth + 1) } else { self.list_factions(e, depth + 1)? };
            match &got {
                None => got = Some(f),
                Some(g) if *g == f => {}
                Some(_) => return None,
            }
        }
        got
    }

    /// (r562) The leveled character lists the faction rule reads (`list_factions`).
    pub fn with_char_lists(mut self, lists: BTreeMap<FormId, Vec<FormId>>) -> Catalog {
        self.char_lists = lists;
        self
    }

    /// The relationship value of two NPCs (the REL rank's setting, Acquaintance when there is none).
    pub fn relationship_value(&self, a: FormId, b: FormId, s: &Settings) -> i32 {
        match self.relationships.get(&(a.min(b), a.max(b))) {
            Some(&r) => s.relationship[(r as usize).min(8)],
            None => s.relationship[4],
        }
    }

    /// `reaction(A, B)` for two NPCs from the data.
    pub fn npc_reaction(&self, a: FormId, b: FormId, s: &Settings) -> Reaction {
        reaction(self.relationship_value(a, b, s), &self.factions(a), &self.factions(b), &self.reactions, s)
    }
}

// ---------------------------------------------------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ai::test_data;

    const ORGNAR: FormId = 0x13479;
    const DELPHINE: FormId = 0x13478;
    const BANDIT: FormId = 0x37C00; // EncBandit01MissileNordM
    const GUARD: FormId = 0xAA8FC; // EncGuardImperialM05MaleGuard
    const BEAR: FormId = 0x23A8B; // EncBearCave

    fn sight(aggression: i32, reaction: Reaction) -> OnSight {
        OnSight {
            aggression,
            mode: SightMode::Normal,
            same_actor: false,
            has_master: false,
            target_in_combat: false,
            target_is_child: false,
            target_fights_master_or_me: false,
            target_has_master: false,
            target_is_player: false,
            me_teammate: false,
            me_guard: false,
            me_hit_by_player_flag: false,
            me_flags_10800: false,
            me_attacks_player_on_sight: false,
            me_hostile_to_player_faction: false,
            player_flag_13a: false,
            player_flag_25a_bit6: false,
            target_flag_bit15: false,
            reaction,
            target_attacking_me: false,
            target_aggression: 1,
        }
    }

    #[test]
    fn aggression_table() {
        // unaggressive: only an enemy that carries the hostile flag; aggressive: an enemy; very aggressive: neutrals too;
        // frenzied: everyone
        for (agg, neutral, enemy, ally) in [(0, false, false, false), (1, false, true, false), (2, true, true, false), (3, true, true, true)] {
            assert_eq!(hostile_on_sight(&sight(agg, Reaction::Neutral), None), neutral, "aggression {agg} vs neutral");
            assert_eq!(hostile_on_sight(&sight(agg, Reaction::Enemy), None), enemy, "aggression {agg} vs enemy");
            assert_eq!(hostile_on_sight(&sight(agg, Reaction::Ally), None), ally, "aggression {agg} vs ally");
        }
        let mut flagged = sight(0, Reaction::Enemy);
        flagged.target_flag_bit15 = true;
        assert!(hostile_on_sight(&flagged, None));
        assert!(!hostile_on_sight(&sight(-1, Reaction::Enemy), None));
        // a friend does not strike back at an ally that is coming for it, unless that ally is frenzied
        let mut coming = sight(1, Reaction::Friend);
        coming.mode = SightMode::Forced;
        assert!(!hostile_on_sight(&coming, None));
        coming.target_aggression = 3;
        assert!(hostile_on_sight(&coming, None));
    }

    #[test]
    fn the_player_and_the_guards() {
        // a guard that is told the player is wanted attacks; a citizen hit by the player (flag 11) attacks back
        let mut g = sight(1, Reaction::Neutral);
        g.target_is_player = true;
        g.me_guard = true;
        assert!(!hostile_on_sight(&g, None));
        g.me_hostile_to_player_faction = true;
        assert!(hostile_on_sight(&g, None));
        let mut c = sight(1, Reaction::Neutral);
        c.target_is_player = true;
        assert!(!hostile_on_sight(&c, None));
        c.me_hit_by_player_flag = true;
        assert!(hostile_on_sight(&c, None));
        c.player_flag_13a = true;
        assert!(!hostile_on_sight(&c, None));
    }

    #[test]
    fn a_follower_fights_who_fights_its_master() {
        let mut f = sight(1, Reaction::Ally);
        f.has_master = true;
        f.me_teammate = true;
        assert!(!hostile_on_sight(&f, None), "not in combat");
        f.target_in_combat = true;
        f.target_fights_master_or_me = true;
        assert!(hostile_on_sight(&f, None));
        f.target_is_child = true;
        assert!(!hostile_on_sight(&f, None));
    }

    #[test]
    fn relationships_and_factions() {
        let s = Settings::SKYRIM;
        assert_eq!(relationship_reaction(0, &s), Reaction::Neutral);
        assert_eq!(relationship_reaction(100, &s), Reaction::Friend);
        assert_eq!(relationship_reaction(200, &s), Reaction::Ally);
        assert_eq!(relationship_reaction(-200, &s), Reaction::Neutral, "a foe is only neutral");
        assert_eq!(relationship_reaction(-300, &s), Reaction::Enemy);
        let mut t = FactionReactions::new();
        t.insert((1, 9), Reaction::Enemy);
        t.insert((2, 9), Reaction::Friend);
        t.insert((3, 9), Reaction::Ally);
        // neutral takes the first, an enemy is overruled by a later friend, a friend by a later ally, and an ally ends it
        assert_eq!(faction_pair_reaction(Reaction::Neutral, &[1], &[9], &t), Reaction::Enemy);
        assert_eq!(faction_pair_reaction(Reaction::Neutral, &[1, 2], &[9], &t), Reaction::Friend);
        assert_eq!(faction_pair_reaction(Reaction::Neutral, &[1, 2, 3], &[9], &t), Reaction::Ally);
        assert_eq!(faction_pair_reaction(Reaction::Friend, &[1], &[9], &t), Reaction::Friend, "a friend does not become an enemy");
        assert_eq!(faction_pair_reaction(Reaction::Neutral, &[9], &[1], &t), Reaction::Neutral, "only A's own list counts");
    }

    #[test]
    fn friend_hits_count_once_per_half_second_and_expire() {
        let s = Settings::SKYRIM;
        let mut h = FriendHits::default();
        assert_eq!(h.register(0.0, &s), 1);
        assert_eq!(h.register(0.2, &s), 1, "closer than fFriendMinimumLastHitTime: the same hit");
        assert_eq!(h.register(1.0, &s), 2);
        assert_eq!(h.register(2.0, &s), 3);
        assert_eq!(h.register(10.5, &s), 3, "the hit at 0.0 is older than 10 s and dropped");
    }

    fn hit() -> HitIn {
        HitIn {
            ignored: false,
            x_is_player: true,
            v_has_controller: false,
            x_is_v_target: false,
            reaction_to_player: Reaction::Neutral,
            v_follows_player: false,
            v_form_flag_100000: false,
            can_comment: true,
            v_owned: false,
            already_known_offender: false,
            v_guard: false,
            x_guard: false,
            x_in_combat: false,
            v_in_combat: false,
            v_fleeing: false,
            v_is_player: false,
            v_can_attack_x: true,
            x_doing_favor: false,
            v_flag_14: false,
        }
    }

    #[test]
    fn a_friend_of_the_player_ignores_a_few_hits() {
        let s = Settings::SKYRIM;
        // an ally out of combat: iAllyHitNonCombatAllowed 3 hits, the 4th is a crime
        let mut i = hit();
        i.reaction_to_player = Reaction::Ally;
        let mut h = FriendHits::default();
        for n in 0..3 {
            let o = on_hit(&i, &mut h, n as f32, &s);
            assert_eq!(o.tolerated, Some(true), "hit {n}");
            assert!(!o.assault_alarm);
        }
        let o = on_hit(&i, &mut h, 3.0, &s);
        assert_eq!(o.tolerated, None);
        assert!(o.assault_alarm && o.react);
        // a friend out of combat is allowed none; in combat 4 (Skyrim.esm)
        let mut f = hit();
        f.reaction_to_player = Reaction::Friend;
        assert!(on_hit(&f, &mut FriendHits::default(), 0.0, &s).assault_alarm);
        f.v_has_controller = true;
        let mut h = FriendHits::default();
        for n in 0..4 {
            assert!(on_hit(&f, &mut h, n as f32, &s).tolerated.is_some(), "hit {n}");
        }
        assert!(on_hit(&f, &mut h, 4.0, &s).tolerated.is_none());
        // an ally in combat is allowed 1000
        let mut a = hit();
        a.reaction_to_player = Reaction::Ally;
        a.v_has_controller = true;
        let mut h = FriendHits::default();
        for n in 0..50 {
            assert!(on_hit(&a, &mut h, n as f32, &s).tolerated.is_some());
        }
    }

    #[test]
    fn a_stranger_or_an_enemy_reports_the_player() {
        let s = Settings::SKYRIM;
        let o = on_hit(&hit(), &mut FriendHits::default(), 0.0, &s);
        assert!(o.assault_alarm && o.react && o.tolerated.is_none());
        // an owned victim: trespass instead
        let mut owned = hit();
        owned.v_owned = true;
        let o = on_hit(&owned, &mut FriendHits::default(), 0.0, &s);
        assert!(o.trespass_alarm && o.assault_alarm, "the trespass alarm, and the common tail still raises the assault alarm");
        // already fighting X: nothing new, the controller is told
        let mut fight = hit();
        fight.v_has_controller = true;
        fight.x_is_v_target = true;
        fight.v_in_combat = true;
        fight.already_known_offender = true;
        let o = on_hit(&fight, &mut FriendHits::default(), 0.0, &s);
        assert!(!o.assault_alarm && !o.react && o.controller_notified);
        let mut dead = hit();
        dead.ignored = true;
        assert!(on_hit(&dead, &mut FriendHits::default(), 0.0, &s).ignore);
    }

    #[test]
    fn the_assault_alarm_gate() {
        let base = AlarmIn {
            v_has_process: true,
            v_in_kill_move: false,
            x_is_player: true,
            player_crime_enabled: true,
            both_brawling: false,
            x_guard: false,
            v_hostile_on_sight: false,
            crime_ignored: false,
            v_detects_x: true,
            v_in_combat: false,
            witness_in_crime_faction: false,
        };
        assert_eq!(assault_alarm(&base), AlarmOut::Reported { v_witnesses: true });
        assert_eq!(assault_alarm(&AlarmIn { v_hostile_on_sight: true, ..base.clone() }), AlarmOut::None, "it would have attacked anyway");
        assert_eq!(assault_alarm(&AlarmIn { both_brawling: true, ..base.clone() }), AlarmOut::None);
        assert_eq!(assault_alarm(&AlarmIn { x_guard: true, ..base.clone() }), AlarmOut::None);
        assert_eq!(assault_alarm(&AlarmIn { crime_ignored: true, ..base.clone() }), AlarmOut::Retaliate);
        assert_eq!(assault_alarm(&AlarmIn { crime_ignored: true, v_detects_x: false, ..base }), AlarmOut::None);
    }

    #[test]
    fn the_crime_area_and_who_answers() {
        let s = Settings::SKYRIM;
        let r = Responder {
            available: true,
            same_space: true,
            dist2_to_criminal: 3900.0 * 3900.0,
            dist2_to_linking_door: None,
            guard: true,
            guard_already_responded: false,
            hostile_on_sight_to_criminal: false,
            in_crime_faction: true,
            ignores_crime: false,
            flags_3c000_ok: true,
            in_combat: false,
            player_flag_12d3_bit6: false,
        };
        assert_eq!(crime_broadcast_responds(&r, true, &s), Responds::StartCombat);
        assert_eq!(crime_broadcast_responds(&r, false, &s), Responds::Alarm);
        assert_eq!(crime_broadcast_responds(&Responder { dist2_to_criminal: 4100.0 * 4100.0, ..r.clone() }, true, &s), Responds::No, "past 4000");
        assert_eq!(crime_broadcast_responds(&Responder { guard_already_responded: true, ..r.clone() }, true, &s), Responds::No);
        // a citizen answers only if it would attack the criminal on sight; another space: 2000 from the door
        let c = Responder { guard: false, hostile_on_sight_to_criminal: false, ..r.clone() };
        assert_eq!(crime_broadcast_responds(&c, true, &s), Responds::No);
        assert_eq!(crime_broadcast_responds(&Responder { hostile_on_sight_to_criminal: true, ..c }, true, &s), Responds::StartCombat);
        let far = Responder { same_space: false, dist2_to_linking_door: Some(1900.0 * 1900.0), ..r.clone() };
        assert_eq!(crime_broadcast_responds(&far, true, &s), Responds::StartCombat);
        assert_eq!(crime_broadcast_responds(&Responder { dist2_to_linking_door: Some(2100.0 * 2100.0), ..far }, true, &s), Responds::No);
        assert_eq!(crime_broadcast_responds(&Responder { in_crime_faction: false, ..r }, true, &s), Responds::No);
    }

    fn help(assistance: i32, reaction: Reaction) -> Help {
        Help {
            same_actor: false,
            assistance,
            morality: 3,
            b_wanted: false,
            b_is_teammate: false,
            b_aggression: 1,
            reaction,
            a_teammate: false,
            b_is_player: false,
            a_attacks_player_on_sight: false,
        }
    }

    #[test]
    fn assistance_and_morality() {
        assert!(!should_help(&help(0, Reaction::Ally)), "helps nobody");
        assert!(should_help(&help(1, Reaction::Ally)));
        assert!(!should_help(&help(1, Reaction::Friend)), "allies only");
        assert!(should_help(&help(2, Reaction::Friend)));
        assert!(!should_help(&help(2, Reaction::Neutral)));
        assert!(!should_help(&Help { b_aggression: 3, ..help(2, Reaction::Ally) }), "not a frenzied one");
        // a moral actor does not help a wanted one; an immoral one does
        assert!(!should_help(&Help { b_wanted: true, ..help(2, Reaction::Ally) }));
        assert!(should_help(&Help { b_wanted: true, morality: 0, ..help(2, Reaction::Ally) }));
        assert!(joins_fight(true, false, false) && !joins_fight(true, true, false) && !joins_fight(true, false, true));
    }

    #[test]
    fn the_confidence_thresholds() {
        let s = Settings::SKYRIM;
        assert_eq!(confidence_threshold(4.0, &s), 0.0);
        assert!((confidence_threshold(3.0, &s) - 0.0375).abs() < 1e-6);
        assert!((confidence_threshold(2.0, &s) - 0.15).abs() < 1e-6);
        assert!((confidence_threshold(1.0, &s) - 0.375).abs() < 1e-6);
        assert_eq!(confidence_threshold(0.0, &s), 1000.0);
        assert!((confidence_threshold(2.5, &s) - 0.09375).abs() < 1e-6);
        assert_eq!(confidence_threshold(7.0, &s), 0.0, "clamped to 4");
        assert_eq!(confidence_threshold(-1.0, &s), 1000.0, "clamped to 0");
    }

    #[test]
    fn who_flees_by_strength() {
        let s = Settings::SKYRIM;
        let mut avg = CombatState::new(2, 0.0, 0.0);
        avg.attacked(1.0);
        avg.update_ratio(5.0, 1, false, 1.0, 20.0); // 0.05 < 0.15: flees
        assert!(avg.check_should_flee(false, false, &s));
        let mut orgnar = CombatState::new(3, 0.0, 0.0);
        orgnar.attacked(1.0);
        orgnar.update_ratio(5.0, 1, false, 1.0, 20.0); // 0.05 > 0.0375: stays
        assert!(!orgnar.check_should_flee(false, false, &s));
        orgnar.update_ratio(10.0, 1, false, 0.5, 20.0); // 0.025: flees
        assert!(orgnar.check_should_flee(false, false, &s));
        // a hit more than 120 s ago, or a frenzied actor: the ratio stays 100
        let mut old = CombatState::new(2, 0.0, 0.0);
        old.attacked(1.0);
        old.update_ratio(200.0, 1, false, 0.1, 20.0);
        assert_eq!(old.ratio, 100.0);
        let mut frenzied = CombatState::new(0, 0.0, 0.0);
        frenzied.attacked(1.0);
        frenzied.update_ratio(5.0, 3, false, 0.1, 20.0);
        assert_eq!(frenzied.ratio, 100.0);
        // the modifier moves the level between settings (only for 1..=3); Boost Confidence raises the level
        let mut c = CombatState::new(2, 1.0, 0.0);
        assert!((c.effective_confidence() - 3.0).abs() < 1e-6);
        assert_eq!(CombatState::new(4, 1.0, 0.0).effective_confidence(), 4.0);
        assert!(c.boost_confidence(&s) && c.confidence == 3);
        assert!(!CombatState::new(0, 0.0, 0.0).boost_confidence(&s), "cowardly stays cowardly");
        // a child, or an essential actor that is down, flees; it stops when the check turns false
        assert!(CombatState::new(4, 0.0, 0.0).check_should_flee(false, true, &s));
        assert!(stops_fleeing(&orgnar, false, false, false, &s), "the Flee context ended");
        orgnar.update_ratio(15.0, 1, false, 5.0, 20.0);
        assert!(stops_fleeing(&orgnar, false, false, true, &s), "the odds turned");
    }

    #[test]
    fn the_unaggressive_run_before_the_fight() {
        let s = Settings::SKYRIM;
        // a civilian of confidence 2 (threshold 0.15) facing a bandit twice as strong holds; at a twentieth of his strength he runs
        assert!(!flees_before_combat(&Facing { a_in_combat: false, b_dead: false, a_aggression: 0, b_hostile_on_sight_to_a: true, a_strength: 10.0, b_strength: 20.0, a_confidence: 2 }, &s));
        assert!(flees_before_combat(&Facing { a_in_combat: false, b_dead: false, a_aggression: 0, b_hostile_on_sight_to_a: true, a_strength: 1.0, b_strength: 20.0, a_confidence: 2 }, &s));
        assert!(!flees_before_combat(&Facing { a_in_combat: false, b_dead: false, a_aggression: 1, b_hostile_on_sight_to_a: true, a_strength: 1.0, b_strength: 20.0, a_confidence: 2 }, &s), "an aggressive actor fights instead");
        assert!(flees_before_combat(&Facing { a_in_combat: false, b_dead: false, a_aggression: 0, b_hostile_on_sight_to_a: true, a_strength: 10.0, b_strength: 1.0, a_confidence: 0 }, &s), "cowardly: unless he is 1000 times stronger");
        assert!(!flees_before_combat(&Facing { a_in_combat: false, b_dead: false, a_aggression: 0, b_hostile_on_sight_to_a: true, a_strength: 0.0, b_strength: 1.0, a_confidence: 4 }, &s), "foolhardy: a zero strength is not under 0");
    }

    #[test]
    fn strength_formula() {
        let s = Settings::SKYRIM;
        assert!((strength(100.0, 0.0, 0.0, 10.0, &s) - 1000.0).abs() < 1e-3);
        // 200 armour: 200 x 0.12 x 0.01 = 0.24 -> health / 0.76
        assert!((strength(100.0, 200.0, 0.0, 1.0, &s) - 100.0 / 0.76).abs() < 1e-3);
        assert!((strength(100.0, 5000.0, 0.0, 1.0, &s) - 100.0 / 0.01).abs() < 1e-1, "capped at 0.99");
        assert_eq!(ally_strength(5.0, &[Side { strength: 3.0, fleeing: false }, Side { strength: 4.0, fleeing: true }]), 8.0);
        assert_eq!(enemy_strength(&[Side { strength: 3.0, fleeing: false }, Side { strength: 4.0, fleeing: true }]), 3.0);
    }

    #[test]
    fn the_modifier_is_one_game_draw_in_its_range() {
        let s = Settings::SKYRIM;
        let mut r = Rolls { seed: 7, entity: 1, stream: 1, tick: 0, n: 0 };
        for _ in 0..50 {
            let m = confidence_modifier(&mut r, &s);
            assert!((-0.25..=1.0).contains(&m));
        }
    }

    /// The real records.
    #[test]
    fn real_records() {
        let Some(text) = test_data("assault.txt") else { return };
        let c = Catalog::parse(&text);
        let s = Settings::from_catalog(&c);
        assert_eq!(s.friend_hit_combat_allowed, 4);
        assert!((s.confidence[1] - 0.375).abs() < 1e-6 && (s.confidence[3] - 0.0375).abs() < 1e-6);
        assert_eq!(s.confidence[0], 1000.0, "cowardly is not overridden");
        assert!((s.confidence_modifier_max - 1.0).abs() < 1e-6);
        // Orgnar: aggressive, brave, morality 1, helps allies; Delphine: aggressive, foolhardy, morality 3
        let o = c.ai_data(ORGNAR).unwrap();
        assert_eq!((o.aggression, o.confidence, o.morality, o.assistance), (1, 3, 1, 1));
        let d = c.ai_data(DELPHINE).unwrap();
        assert_eq!((d.aggression, d.confidence, d.morality, d.assistance), (1, 4, 3, 1));
        // a bandit (its template's data): very aggressive, foolhardy, helps friends and allies
        let b = c.ai_data(BANDIT).unwrap();
        assert_eq!((b.aggression, b.confidence, b.assistance), (2, 4, 2));
        // a guard (via the guard template): aggressive, foolhardy, helps friends and allies
        let g = c.ai_data(GUARD).unwrap();
        assert_eq!((g.aggression, g.confidence, g.assistance), (1, 4, 2));
        // a cave bear: unaggressive with an aggro radius
        let bear = c.ai_data(BEAR).unwrap();
        assert_eq!((bear.aggression, bear.aggro_radius, bear.warn, bear.attack), (0, true, 2500, 1500));
        // the faction table: Orgnar's crime faction is CrimeFactionWhiterun
        assert_eq!(c.crime_faction(ORGNAR), 0x267EA);
        assert!(c.factions(ORGNAR).contains(&0x267EA));
        // the bandit and Orgnar: no faction relation, no relationship: neutral; the very aggressive bandit attacks him on
        // sight, the aggressive Orgnar does not attack the bandit
        let r = c.npc_reaction(BANDIT, ORGNAR, &s);
        assert_eq!(r, Reaction::Neutral);
        assert!(hostile_on_sight(&OnSight { aggression: b.aggression as i32, ..sight(0, r) }, None));
        assert!(!hostile_on_sight(&OnSight { aggression: o.aggression as i32, ..sight(0, c.npc_reaction(ORGNAR, BANDIT, &s)) }, None));
        // Delphine and Orgnar are allies by relationship (rank 2 = confidant, 200): Orgnar's assistance 1 covers an ally
        assert_eq!(c.relationship_value(DELPHINE, ORGNAR, &s), 200);
        assert_eq!(c.npc_reaction(ORGNAR, DELPHINE, &s), Reaction::Ally);
        assert!(should_help(&Help { morality: o.morality as i32, ..help(o.assistance as i32, c.npc_reaction(ORGNAR, DELPHINE, &s)) }));
        // Orgnar does not help a wanted Delphine (morality 1) but would help an unwanted one
        assert!(!should_help(&Help { b_wanted: true, morality: o.morality as i32, ..help(o.assistance as i32, Reaction::Ally) }));
        // Orgnar, brave, flees a fight he is losing badly; Delphine, foolhardy, never
        let mut st = CombatState::new(o.confidence, 0.0, 0.0);
        st.attacked(1.0);
        st.update_ratio(5.0, o.aggression as i32, false, 1.0, 100.0);
        assert!(st.check_should_flee(false, false, &s));
        let mut st = CombatState::new(d.confidence, 0.25, 0.0);
        st.attacked(1.0);
        st.update_ratio(5.0, d.aggression as i32, false, 0.0001, 100.0);
        assert!(!st.check_should_flee(false, false, &s));
    }

    #[test]
    fn every_npc_resolves() {
        let Some(text) = test_data("assault.txt") else { return };
        let c = Catalog::parse(&text);
        let mut n = 0;
        for &id in c.ai.keys() {
            let a = c.ai_data(id).unwrap();
            assert!(a.aggression <= 3 && a.confidence <= 4 && a.assistance <= 2 && a.morality <= 3, "{id:08X}: {a:?}");
            n += 1;
        }
        assert!(n > 1000, "{n} NPCs");
    }
}
