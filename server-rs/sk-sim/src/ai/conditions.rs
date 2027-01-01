//! The condition engine (CTDA): docs/re/AI.md section 9. SkyrimVR.exe 1.4.15:
//! - `TESCondition::IsTrue` 0x140454470 (SE 29078): a list, OR binding to the next item, groups ANDed, lazy.
//! - `TESConditionItem::IsTrue` 0x140455010 (SE 29090): run-on, swap, alias / package-data parameters, the default
//!   reference parameter, the "needs a subject" gate, the function call, the comparison (0x140454380, SE 29076).
//! - The script function table at 0x141E75A00 (0x50-byte entries: name, opcode, requires-reference, parameter count and
//!   types, condition function at +0x40), and each condition function cited in `FUNCTIONS`.
//!
//! Every function here returns what the engine's does, including its value for a missing or wrong-type argument. A
//! function that is not decompiled yet is an error (`Unsupported`), never a guess.
pub use super::sandbox::RefId;
use crate::rng::Rolls;

/// A form id (load order), 0 = none.
pub type FormId = u32;

/// One CTDA (32 bytes as stored; package_export.py writes them with load-order form ids).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Item {
    /// byte 0: compare op (bits 5..7), flags (bit 0 OR, 0x02 use aliases, 0x04 value is a global, 0x08 use package
    /// data, 0x10 swap subject and target).
    pub op_flags: u8,
    /// bytes 4..8: the comparison value (f32), or a GLOB form id when flag 0x04.
    pub value_bits: u32,
    pub func: u16,
    pub p1: u32,
    pub p2: u32,
    /// 0 subject, 1 target, 2 reference, 3 combat target, 4 linked reference, 5 quest alias, 6 package data, 7 event data.
    pub run_on: u32,
    pub reference: u32,
    /// The alias id (run-on 5), the package input id (run-on 6), the event member (7).
    pub p3: i32,
    /// The string parameter (CIS2, or CIS1), e.g. GetVMQuestVariable's variable name ("::Count_var").
    pub text: Text,
}

/// A condition's string parameter, inline so `Item` stays `Copy` (64 bytes; longer strings are refused by `parse`).
#[derive(Clone, Copy, PartialEq, Eq)]
pub struct Text {
    len: u8,
    bytes: [u8; 64],
}

impl Default for Text {
    fn default() -> Self {
        Text { len: 0, bytes: [0; 64] }
    }
}

impl std::fmt::Debug for Text {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{:?}", self.as_str())
    }
}

impl Text {
    pub fn new(s: &str) -> Option<Text> {
        let b = s.as_bytes();
        if b.len() > 64 {
            return None;
        }
        let mut t = Text { len: b.len() as u8, ..Default::default() };
        t.bytes[..b.len()].copy_from_slice(b);
        Some(t)
    }
    pub fn as_str(&self) -> &str {
        std::str::from_utf8(&self.bytes[..self.len as usize]).unwrap_or("")
    }
    pub fn is_empty(&self) -> bool {
        self.len == 0
    }
}

pub mod flag {
    pub const OR: u8 = 0x01;
    pub const ALIASES: u8 = 0x02;
    pub const GLOBAL: u8 = 0x04;
    pub const PACKAGE_DATA: u8 = 0x08;
    pub const SWAP: u8 = 0x10;
}

impl Item {
    pub fn parse(b: &[u8]) -> Option<Item> {
        if b.len() < 32 {
            return None;
        }
        let u = |o: usize| u32::from_le_bytes([b[o], b[o + 1], b[o + 2], b[o + 3]]);
        Some(Item { op_flags: b[0], value_bits: u(4), func: u16::from_le_bytes([b[8], b[9]]), p1: u(12), p2: u(16), run_on: u(20), reference: u(24), p3: u(28) as i32, text: Text::default() })
    }
    /// From the export's hex.
    pub fn from_hex(h: &str) -> Option<Item> {
        if h.len() < 64 || !h.is_ascii() {
            return None;
        }
        let b: Option<Vec<u8>> = (0..32).map(|i| u8::from_str_radix(&h[2 * i..2 * i + 2], 16).ok()).collect();
        Item::parse(&b?)
    }
    /// A `C` / `TC` line's fields after the form (and node) ids: the hex, then optional ` s1=` / ` s2=` (%XX-escaped).
    pub fn from_export(fields: &[&str]) -> Option<Item> {
        let mut it = Item::from_hex(fields.first()?)?;
        for f in &fields[1..] {
            if let Some(v) = f.strip_prefix("s2=").or_else(|| f.strip_prefix("s1=")) {
                let mut out = Vec::new();
                let b = v.as_bytes();
                let mut i = 0;
                while i < b.len() {
                    if b[i] == b'%' && i + 2 < b.len() {
                        out.push(u8::from_str_radix(std::str::from_utf8(&b[i + 1..i + 3]).ok()?, 16).ok()?);
                        i += 3;
                    } else {
                        out.push(b[i]);
                        i += 1;
                    }
                }
                it.text = Text::new(&String::from_utf8(out).ok()?)?;
            }
        }
        Some(it)
    }
    pub fn op(&self) -> u8 {
        (self.op_flags & 0xE0) >> 5
    }
    pub fn is_or(&self) -> bool {
        self.op_flags & flag::OR != 0
    }
}

/// 0x140454380: 0 ==, 1 !=, 2 >, 3 >=, 4 <, 5 <= (f32).
pub fn compare(op: u8, a: f32, b: f32) -> bool {
    match op {
        0 => a == b,
        1 => a != b,
        2 => a > b,
        3 => a >= b,
        4 => a < b,
        5 => a <= b,
        _ => true,
    }
}

/// A package data input's value, for run-on 6, flag 0x08 and GetNumericPackageData.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum PackageValue {
    Int(i32),
    Float(f32),
    Bool(bool),
    Ref(RefId),
    /// (r851) the running actor itself (PTDA types 5 and 6, 0x140453040)
    Actor,
    Other,
}

/// What the condition is evaluated for (`ConditionCheckParams`): +0x00 subject, +0x08 target, +0x10 quest, +0x30 the
/// package data.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Solution {
    pub subject: RefId,
    pub target: RefId,
    pub quest: FormId,
    /// The package whose inputs flag 0x08 / run-on 6 / GetNumericPackageData read (0 none).
    pub package: FormId,
}

/// A faction's vendor data (FACT VENV / VEND / VENC / PLVD / vendor conditions): the faction object's +0xA8 start hour, +0xAA end hour,
/// +0xAC radius, +0xB8 location (type at +0x08, value at +0x10), +0xC0 conditions, +0xC8 the vendor chest.
#[derive(Clone, Debug, Default)]
pub struct Vendor {
    pub start: u16,
    pub end: u16,
    pub radius: u32,
    pub chest: FormId,
    /// PLVD type (-1: none), and its value (a reference, a cell)
    pub loc_type: i32,
    pub loc_value: FormId,
    pub conds: Vec<Item>,
}

/// The world the functions read. Answers are the engine's own state; the server supplies them from its model.
pub trait CondEnv {
    /// The form type byte (+0x1A) of a form or reference, None when it does not exist.
    fn form_type(&self, f: FormId) -> Option<u8>;
    /// The reference's base object, or its leveled base when it has one (ExtraLeveledCreature).
    fn base_object(&self, r: RefId) -> FormId;
    fn quest_stage(&self, q: FormId) -> u16;
    fn quest_stage_done(&self, q: FormId, stage: u16) -> bool;
    /// TESQuest +0xDC bit 0 set, bit 7 clear, nothing at +0x248.
    fn quest_running(&self, q: FormId) -> bool;
    /// TESQuest +0xDC bit 1.
    fn quest_completed(&self, q: FormId) -> bool;
    /// A GLOB's value (TESGlobal +0x34).
    fn global(&self, g: FormId) -> Option<f32>;
    /// `Actor` vfunc +0x7D8 (IsInFaction).
    fn in_faction(&self, actor: RefId, faction: FormId) -> bool;
    /// `Actor::GetFactionRank(faction, actor is the player)`.
    fn faction_rank(&self, actor: RefId, faction: FormId) -> i32;
    /// `TESObjectREFR::GetDistance(a, b, true, either persistent)`.
    fn distance(&self, a: RefId, b: RefId) -> f32;
    /// `TESObjectREFR::sub_140299B40(a, b, true, false)`: squared, f32::MAX across spaces.
    fn distance_sq(&self, a: RefId, b: RefId) -> f32;
    /// `Actor` vfunc +0x4D0 (IsDead(true)).
    fn is_dead(&self, actor: RefId) -> bool;
    /// The actor's sit/sleep state, +0xC0 bits 14-17 (0 not sitting, 1 want to sit, 2 waiting for the sit
    /// animation, 3 sitting, 4 want to stand; 5 want to sleep, 6 waiting for the sleep animation, 7 sleeping, 8 want to
    /// wake: GetSleeping); the sim's actor in its furniture (`flag::SEATED`) is 3.
    fn sit_state(&self, actor: RefId) -> u8;
    /// The reference is disabled (SE 21430/21431).
    fn is_disabled(&self, r: RefId) -> bool;
    /// The reference's linked reference with no keyword (SE 11632), 0 none.
    fn linked_ref(&self, r: RefId) -> RefId;
    /// `BGSLocation::IsInLocation(location, r)`.
    fn in_location(&self, location: FormId, r: RefId) -> bool;
    /// The race of the reference's base NPC (TESNPC +0x158), 0 when the base is not an NPC.
    fn race(&self, r: RefId) -> FormId;
    /// The reference's parent cell (+0x60), 0 none.
    fn cell(&self, r: RefId) -> FormId;
    /// The cells the players are in, where the environment's player is a party of several (the server's story): GetInCell on the
    /// player holds when any of them is in the cell. Empty: the player is one reference (`cell`).
    fn party_cells(&self) -> Vec<FormId> {
        Vec::new()
    }
    /// (r669) Each party member's place as (its cell's worldspace, 0 for an interior; whether the cell is an interior), where the
    /// environment's player is a party of several (the server's story): GetInWorldspace and IsInInterior on the player hold when they
    /// hold for any member, as GetInCell (67) reads `party_cells`. Empty: the player is one reference (`worldspace`, `in_interior`).
    fn party_places(&self) -> Vec<(FormId, bool)> {
        Vec::new()
    }
    /// The parent cell is an interior (cell +0x40 bit 0).
    fn in_interior(&self, r: RefId) -> bool;
    fn worldspace(&self, r: RefId) -> FormId;
    /// The FLST contains the form.
    fn list_contains(&self, list: FormId, f: FormId) -> bool;
    /// The actor's factions in the order the engine walks them (extra data, then the base's SNAM list).
    fn factions_of(&self, _actor: RefId) -> Vec<FormId> {
        Vec::new()
    }
    /// A faction's vendor data, None when it is not a vendor faction.
    fn vendor(&self, _faction: FormId) -> Option<Vendor> {
        None
    }
    /// `FUN_14063BBE0`: the actor's spell visit finds `spell`: its added spells (+0x190), its base's (+0xA8), its race's, its process's.
    fn has_spell(&self, _actor: RefId, _spell: FormId) -> bool {
        false
    }
    /// `ActorValueOwner::GetActorValue(av)` of an actor.
    fn actor_value(&self, actor: RefId, av: u32) -> f32;
    /// `ActorValueOwner::GetBaseActorValue(av)` (the owner at actor +0xB0, vfunc +0x18): the skills (actor values 6..=23) from the
    /// record or the player's report; None where the environment does not know it (the condition is then refused, not guessed).
    fn base_actor_value(&self, _actor: RefId, _av: u32) -> Option<f32> {
        None
    }
    /// GameHour, day of week (0..6), Sky's IsRaining / IsSnowing.
    fn game_hour(&self) -> f32;
    fn day_of_week(&self) -> i32;
    fn raining(&self) -> bool;
    fn snowing(&self) -> bool;
    /// The actor's combat target (Actor +0xFC handle), 0 none.
    fn combat_target(&self, actor: RefId) -> RefId;
    /// The reference filling alias `alias` of `quest`, 0 none.
    fn alias_ref(&self, quest: FormId, alias: u32) -> RefId;
    /// (r989, SK_PACKAGE_ALIAS_CONDS) The reference that alias `alias` of `package`'s own quest holds, for condition function `func` run on
    /// it (run-on 5) where the solution names no quest; None: not known, or not a function whose answer about it is known.
    fn package_alias_ref(&self, _package: FormId, _alias: i32, _func: u16) -> Option<RefId> {
        None
    }
    /// A data input of `package`, by input id.
    fn package_input(&self, package: FormId, id: u8) -> Option<PackageValue>;
    /// The package's location input `id` contains `r` (BGSPackageDataLocation vfunc +0x18).
    fn within_package_location(&self, package: FormId, id: u8, r: RefId) -> bool;
    /// GetVMQuestVariable / GetVMScriptVariable (0x1402E7700): the variable `name` of the first of `form`'s attached
    /// Conditional scripts that has it (Int as float, Float, Bool 1/0, other types 0); None = no such variable (the
    /// engine answers 0). The server's Papyrus VM answers this: `Vm::conditional_var`.
    fn vm_variable(&self, form: FormId, name: &str) -> Option<f32>;
    /// (mq-run round 264) The condition function about to be judged (`item_eval`), so an environment can say which function read what
    /// it lacks (worlddata `CondWorld::missing`).
    fn note_function(&self, _func: u16) {}
    /// (r851) The function's value when another part of the server has it (the region sim's and the schedule's conditions: the story's
    /// model ran this same function, worlddata.rs `CondWorld::answer`); None: run it here.
    fn answer(&self, _func: u16, _s: RefId, _p1: u64, _p2: u64, _sol: &Solution) -> Option<f64> {
        None
    }
    /// `package_input` for the actor the package runs on: an input that is the actor's own linked reference (PTDA type 3) is per actor
    fn package_input_of(&self, package: FormId, id: u8, _actor: RefId) -> Option<PackageValue> {
        self.package_input(package, id)
    }
    /// HasLinkedRef (362, 0x1402F3970 -> GetLinkedRef 0x140127780): the link by `keyword` (0: the default one)
    fn linked_ref_by(&self, r: RefId, _keyword: FormId) -> RefId {
        self.linked_ref(r)
    }
    /// GetDestroyed (203): the reference's destroyed flag (TESForm flags bit 23)
    fn is_destroyed(&self, _r: RefId) -> Option<bool> {
        None
    }
    /// GetIsEditorLocation (565): the location of the reference's editor place (vfunc +0x1E0) is `location` or inside it
    fn editor_in_location(&self, _location: FormId, _r: RefId) -> Option<bool> {
        None
    }
    /// GetHealthPercentage (430): the actor's Health and its permanent value
    fn health(&self, _actor: RefId) -> Option<(f32, f32)> {
        None
    }
    /// IsLocationLoaded (625): a cell of the location is loaded (BGSLocation +0xC8 > 0)
    fn location_loaded(&self, _location: FormId) -> Option<bool> {
        None
    }
    /// WornApparelHasKeywordCount (722): how many worn items have the keyword
    fn worn_keyword_count(&self, _r: RefId, _keyword: FormId) -> Option<u32> {
        None
    }
    /// IsOwner (278): the reference's owner (ExtraOwnership; 0 none)
    fn owner(&self, _r: RefId) -> Option<FormId> {
        None
    }
    /// GetLocked (5): the reference's lock is shut
    fn is_locked(&self, _r: RefId) -> Option<bool> {
        None
    }
    /// GetPos (6)
    fn position(&self, _r: RefId) -> Option<[f32; 3]> {
        None
    }
    /// GetGraphVariableInt (675): the animation graph's variable
    fn graph_int(&self, _r: RefId, _name: &str) -> Option<i32> {
        None
    }
    /// `TESObjectREFR` vfunc +0x240 (HasKeyword).
    fn has_keyword(&self, r: RefId, keyword: FormId) -> bool;
    /// `Actor` vfunc +0x728 (IsInCombat).
    fn in_combat(&self, actor: RefId) -> bool;
    /// `Character::sub_1406256D0` (SE 37611) = IsIgnoringCombat (process +0x139; the IsIgnoringCombat condition
    /// function 0x1402F4DF0 returns it): with IsInCombat's parameter set, an actor ignoring combat is not in combat.
    fn ignoring_combat(&self, actor: RefId) -> bool;
    /// BGSScene +0xB0: the scene is playing.
    fn scene_playing(&self, scene: FormId) -> bool;
    /// IsSceneActionComplete (0x1402F07D0 -> 0x140358A10): the scene's action whose INAM is `id` has its state's bit 1 (done)
    /// (BGSSceneAction +0x14; no such action: false). None: the environment does not run scenes (the condition is refused).
    fn scene_action_complete(&self, _scene: FormId, _id: u32) -> Option<bool> {
        None
    }
    /// The player character (PlayerCharacter singleton 0x142FEB9F0), which GetPCIsRace / GetPCIsSex run on.
    fn player(&self) -> RefId;
    /// The reference has a container (`TESObjectREFR::GetContainer`, SE 19276) and inventory changes (SE 15801).
    fn has_inventory(&self, r: RefId) -> bool;
    /// `InventoryChanges::GetItemCount(item)` of the reference's inventory (SE 15868, an i16).
    fn item_count(&self, r: RefId, item: FormId) -> i16;
    /// TESForm vfunc +0x138 (IsBoundObject).
    fn is_bound_object(&self, f: FormId) -> bool;
    /// A FLST's forms as loaded (BGSListForm +0x20), not the ones scripts added (+0x38).
    fn list_forms(&self, list: FormId) -> Vec<FormId>;
    /// The actor's form flag 0x40 (+0x10 bit 6): it has talked to the player (GetTalkedToPC).
    fn talked_to_pc(&self, actor: RefId) -> bool;
    /// `TESNPC::GetGender` (SE 23922) of the reference's base, when the base is an NPC_ (0 male, 1 female).
    fn sex(&self, r: RefId) -> Option<i32>;
    /// The base object's voice type (vfunc +0x248 on the reference's base), 0 none.
    fn voice_type(&self, r: RefId) -> FormId;
    /// The actor's +0x1FE bit 0 (a commanded actor: summoned, raised).
    fn is_commanded(&self, actor: RefId) -> bool;
    /// IsInDialogueWithPlayer: an actor's `Character::sub_1405CFD30` (SE 36219); a talking activator (base type 0x19)
    /// is the menu's speaker (MenuTopicManager +0x68); anything else is not.
    fn in_dialogue_with_player(&self, r: RefId) -> bool;
    /// (mq-run round 428) IsGreetingPlayer (0x1402EE820): the subject is an actor (form type 0x3E) with a process, its process flag
    /// middle-high +0x454 is set (the getter 0x140658CD0) and its dialogue target (Actor +0xF8) is the player. The flag's setter
    /// (0x140658CF0) is called with 1 where a talk with the actor starts (0x1405E5880: the talker's dialogue package at it; the
    /// console's speak-a-sound 0x1403247E0) and with 0 where the talk ends (0x140604280, 0x1405F0790, 0x1407408A0), at its death
    /// (Actor::Kill SE 36872) and at 0x140335C30. An environment that tracks no talk answers the fresh start's 0.
    fn greeting_player(&self, _actor: RefId) -> bool {
        false
    }

    // ---- the functions decompiled for the start-game quests (docs/re/AI.md 9.5). What an environment does not track answers as
    // the engine's state at a fresh start (the defaults here); a server with the data overrides them. ----

    /// The relationship between the two references' base NPCs (`FUN_140355d30`: the hash of the pair, ids ordered), as the
    /// table 0x141E911A0 maps its rank: 4 Lover .. 0 Acquaintance .. -4 Archnemesis; 0 (raw rank 4) when there is none.
    fn relationship_rank(&self, _a: RefId, _b: RefId) -> i32 {
        0
    }
    /// The actor wears the item (its ExtraContainerChanges entry is worn, `FUN_140123980`).
    fn is_worn(&self, _actor: RefId, _item: FormId) -> bool {
        false
    }
    /// The package the actor runs now and its template (`FUN_140447110`), 0 none (`FUN_1405e3860`).
    fn current_package(&self, _actor: RefId) -> (FormId, FormId) {
        (0, 0)
    }
    /// The death counter of an actor base (`FUN_140166800` over the singleton 0x142FEB6F8's list).
    fn dead_count(&self, _base: FormId) -> i32 {
        0
    }
    /// `TESNPC` level as `FUN_14019c480` computes it: the base's level, or the player's level times the multiplier
    /// (0.001 steps) when the base scales, held within the calc min and max when they are set.
    fn level(&self, _actor: RefId) -> u16 {
        1
    }
    /// The player's level (the player base's +0x40).
    fn player_level(&self) -> u16 {
        1
    }
    /// The actor's +0x1FC bit 12 (trespassing).
    fn trespassing(&self, _actor: RefId) -> bool {
        false
    }
    /// The package the actor runs now (the process's running-package data, process +0x18: its package +0x20 and interrupt
    /// flags +0x28; for a commanded actor the interrupting package's, `FUN_140685250`). Some(None): it runs none (or has no
    /// process); None: not known here, so a function that reads it is refused.
    fn running_package(&self, _actor: RefId) -> Option<Option<RunningPackage>> {
        None
    }
    /// `Actor::RequestDetectionLevel(observer, target, 3)` (0x140605190): the observer's detection level of the target
    /// (both actors with a process). None: not known here (refused).
    fn detection_level(&self, _observer: RefId, _target: RefId) -> Option<i32> {
        None
    }
    /// The actor's weapon state (+0xC4 bits 5-7: 0 sheathed, 1 wanting to draw, 2 drawing, 3 drawn, 4 wanting to
    /// sheathe, 5 sheathing). None: not known here (refused).
    fn weapon_state(&self, _actor: RefId) -> Option<u8> {
        None
    }
    /// `MagicTarget::HasMagicEffectWithKeyword` (0x140557400): an active effect's base effect has the keyword. None: not
    /// known here (refused).
    fn has_effect_keyword(&self, _r: RefId, _keyword: FormId) -> Option<bool> {
        None
    }
    /// `ExtraContainerChanges::Data::WornHasKeyword` (0x1401E9D10): a worn item's base object has the keyword. None: not
    /// known here (refused).
    fn worn_has_keyword(&self, _r: RefId, _keyword: FormId) -> Option<bool> {
        None
    }
    /// `MagicItem::HasKeyword` (0x140112320, the BGSKeywordForm sub-object's vfunc +0x20) of the spell the actor has selected
    /// for casting source `source` (0 left hand, 1 right hand, 2 other/voice, 3 instant; `Actor`+0x1C0 + source * 8): the
    /// spell's own keywords (BGSKeywordForm::HasKeyword 0x140197F70), else any of its effects' base effects' keywords (the
    /// effect visitor 0x140113C10: `EffectItem`+0x10 -> `EffectSetting`+0x40 HasKeyword). No spell selected: false. None: not
    /// known here (refused).
    fn spell_has_keyword(&self, _actor: RefId, _source: u32, _keyword: FormId) -> Option<bool> {
        None
    }
    /// An active effect of the actor's is a disease spell's and not dispelled (GetDisease). None: not known (refused).
    fn has_disease(&self, _actor: RefId) -> Option<bool> {
        None
    }
    /// `Actor::IsBribed` / `Actor::IsIntimidated` (0x1405DA470 / 0x1405DA3C0): bribed or intimidated and the +0x17C date
    /// not passed. None: not known here (refused).
    fn bribed_or_intimidated(&self, _actor: RefId) -> Option<bool> {
        None
    }
    /// The actor base's ACBS flag 0x20 (Unique). None: not known.
    fn is_unique(&self, _actor: RefId) -> Option<bool> {
        None
    }
    /// HasLoaded3D: the reference's 3D is loaded (`TESObjectREFR::Get3D` not null). None: not known here (refused).
    fn loaded_3d(&self, _r: RefId) -> Option<bool> {
        None
    }
    /// GetIsFlying (0x1402F1190): the actor is in a flight state. None: not known here (refused; the flight states are the games').
    fn is_flying(&self, _actor: RefId) -> Option<bool> {
        None
    }
    /// GetFlyingState (0x1402F1250): the actor's flight state (Papyrus `Actor.GetFlyingState`'s value: 0 on the ground). None: not known
    /// here (refused; the flight states are the games', except a flight the server itself runs or a dragon a script or Dragonrend grounded).
    fn flying_state(&self, _actor: RefId) -> Option<i32> {
        None
    }
    /// GetLocationCleared (0x1402F0C50) on the location: Some(true) only when it is known cleared (a script's `Location.SetCleared`).
    /// None: not known (refused): the engine also clears a location by itself (its boss's death), which is not modelled.
    fn location_cleared(&self, _location: FormId) -> Option<bool> {
        None
    }
    /// IsBleedingOut (0x1402E8000): the actor is in its bleedout (an essential, or a script's no-bleedout-recovery, at no health). None:
    /// not known here (refused; a fight's health is the games' or the server fight's: sk-papyrus model.rs `bleeding`).
    fn is_bleeding_out(&self, _actor: RefId) -> Option<bool> {
        None
    }
    /// GetEquippedShout (0x1402F03D0): the shout the actor has equipped (`Actor` +0x1D0; 0 none). None: not known here (refused).
    fn equipped_shout(&self, _actor: RefId) -> Option<FormId> {
        None
    }
    /// (mq-run round 270) GetEquippedItemType (0x1402F0550 -> `TESForm::GetEquippedItemTypeId` 0x140196C20) of the actor's hand (0 left,
    /// 1 right): shield 10, torch 11, a weapon its animation type (crossbow 12), other magic 9, nothing 0. None: not known (refused).
    fn equipped_item_type(&self, _actor: RefId, _hand: i32) -> Option<i32> {
        None
    }
    /// GetOpenState (0x1402EB290) of a door: 1 open, 2 opening, 3 closed, 4 closing (Papyrus's documented values; 0 not a door).
    /// None: the door's state is not known here (refused).
    fn open_state(&self, _r: RefId) -> Option<u8> {
        None
    }
    /// `ActorProcess::IsArrested` (0x140661980, the process's +0x10 -> +0x462). None: not known here (refused).
    fn arrested(&self, _actor: RefId) -> Option<bool> {
        None
    }
    /// IsCurrentFurnitureRef (0x1402E7440): the furniture handle of the actor's process (`Actor`+0xF0 -> 0x140688370, the
    /// middle-high process' +0x208 that the furniture entry 0x1406878D0 writes from sit state 1 until `ClearFurniture`) resolves
    /// to `furn` (0: the actor is in no furniture). None: not known here (refused).
    fn is_current_furniture(&self, _actor: RefId, _furn: RefId) -> Option<bool> {
        None
    }
    /// `FUN_1405EBD60`: the actor's process favor flag (process +0x10 -> +0x459): the player has asked it for a favor.
    fn favor_state(&self, _actor: RefId) -> bool {
        false
    }
    /// The reference's container handle (+0x70) equals the parameter reference's (`FUN_1401244E0` / `FUN_1402AD090`).
    fn in_container(&self, _object: RefId, _container: RefId) -> bool {
        false
    }
    /// The actor's +0xE0 bit 30 (a guard).
    fn is_guard(&self, _actor: RefId) -> bool {
        false
    }
    /// `BGSLocation` +0xD0: the integer a script set for the keyword on the location (`SetKeywordData`), 0 none.
    fn location_keyword_data(&self, _location: FormId, _keyword: FormId) -> i32 {
        0
    }
    /// The reference's current location (`FUN_1402AABF0`) carries the keyword.
    fn location_has_keyword(&self, _r: RefId, _keyword: FormId) -> bool {
        false
    }
    /// The actor's +0xE0 bit 26 (a teammate of the player).
    fn player_teammate(&self, _actor: RefId) -> bool {
        false
    }
    /// The size of the actor's combat group (`vfunc +0x6B0`, group +0x30), 0 none.
    fn group_member_count(&self, _actor: RefId) -> u32 {
        0
    }
    /// The actor base's crime faction (`FUN_1405E2CE0`), 0 none.
    fn crime_faction(&self, _actor: RefId) -> FormId {
        0
    }
    /// The player's bounty with a faction (PlayerCharacter vfunc +0x5D0).
    fn crime_gold(&self, _faction: FormId) -> i32 {
        0
    }
    /// How often the actor was hit by a friend (`FUN_140122C10` of its extra data).
    fn friend_hit(&self, _actor: RefId) -> i32 {
        0
    }
    /// The trespass warning level the actor's process holds; -1 when there is none.
    fn trespass_warning_level(&self, _actor: RefId) -> i32 {
        -1
    }
    /// The base's AI confidence (AIDT byte 1: 0 cowardly .. 4 foolhardy); None when the export has none.
    fn confidence(&self, _actor: RefId) -> Option<u8> {
        None
    }
    /// The actor is sneaking (state flag 0x200 set, 0x400 clear, and not `FUN_140240690`).
    fn sneaking(&self, _actor: RefId) -> bool {
        false
    }

    // ---- the dialogue's common gates (the dialogue audit's ranking, 2026-11-17). None: not known here, so the function is refused. ----

    /// The reference's gold: Gold001 (form 0xF, `FUN_14019FB10`) counted over its container and inventory changes (`Actor::GetGoldAmount`
    /// 0x1405EFA10; GetGold's `InventoryChanges` count of form 0xF is the same count for the player, whose base container holds none);
    /// 0 without a container or inventory changes.
    fn gold(&self, _r: RefId) -> Option<i32> {
        None
    }
    /// The player's bounty with a faction: (`PlayerCharacter` vfunc +0x5D0 GetCrimeGoldValue, +0x968 the violent part, +0x970 the
    /// non-violent part). A faction with none: zeros.
    fn player_crime_gold(&self, _faction: FormId) -> Option<[u32; 3]> {
        None
    }
    /// `Actor::IsBribed` (0x1405DA470): +0x1FC bit 10 and the +0x17C expiry date not passed.
    fn bribed(&self, _actor: RefId) -> Option<bool> {
        None
    }
    /// `MagicTarget::HasMagicEffect` (0x140557380): an active effect (any: the visitor 0x14055BCB0 does not filter) whose base effect
    /// (`FUN_140540E90`) is `effect`.
    fn has_magic_effect(&self, _r: RefId, _effect: FormId) -> Option<bool> {
        None
    }
    /// For IsWeaponOut: (a weapon (form type 0x29) in either hand's equipped entry (the process's middle-high data +0x220 / +0x260,
    /// `FUN_140683850`), a spell selected in the left or right casting source (`Actor` +0x1C0 / +0x1C8)).
    fn hands(&self, _actor: RefId) -> Option<(bool, bool)> {
        None
    }
    /// `PlayerCharacter` +0xD18: the days the player spent in jail (GetDaysInJail reads it for any actor subject).
    fn days_in_jail(&self) -> Option<u32> {
        None
    }
    /// The reference's current location (`FUN_1402AABF0`), 0 none.
    fn current_location(&self, _r: RefId) -> Option<FormId> {
        None
    }
    /// A form's own keywords (its BGSKeywordForm, `HasKeyword` vfunc +0x20: the KWDA list) include `keyword`, e.g. a location's.
    fn form_has_keyword(&self, _form: FormId, _keyword: FormId) -> Option<bool> {
        None
    }
    /// `Actor::HasPerk` (0x1406025A0 -> the process's perk check `FUN_14068B160`; no process: false).
    fn has_perk(&self, _actor: RefId, _perk: FormId) -> Option<bool> {
        None
    }

    // ---- the remaining main-quest gates (2026-11-17, docs/re/AI.md 14.11) ----

    /// The reference's map marker flags: its ExtraMapMarker (extra data type 0x2C, `FUN_140123670` -> +0x10 the MapMarkerData) flags byte
    /// (+0x10: bit 0 visible, bit 1 can travel to); 0 for a reference with no marker data. None: not known (refused).
    fn map_marker_flags(&self, _r: RefId) -> Option<u8> {
        None
    }
    /// The sky (`Sky` singleton, `FUN_1401876A0`) as GetIsCurrentWeather and IsPleasant read it. None: not known (refused).
    fn sky(&self) -> Option<SkyState> {
        None
    }
    /// An actor's `ActorValueOwner` (+0xB0) GetActorValue (vfunc +0x08) and GetPermanentActorValue (vfunc +0x10) of `av`. None: not
    /// known (refused).
    fn actor_value_and_permanent(&self, _actor: RefId, _av: u32) -> Option<(f32, f32)> {
        None
    }
    /// A race's DATA flags (TESRace +0x108; 0x80 Flies). None: not known.
    fn race_flags(&self, _race: FormId) -> Option<u32> {
        None
    }
    /// Can the player talk to this actor at all (the race's Allow PC Dialogue flag, or a script's AllowPCDialogue)? The server
    /// refuses a Talk with one that cannot (a chicken: mq-run round 127). None: not known (not refused).
    fn talks_to_player(&self, _r: RefId) -> Option<bool> {
        None
    }
    /// IsPlayerMovingIntoNewSpace (358): the player is between spaces (a load door or a cell load in progress). None: not known
    /// (refused). The server answers it for a player whose pose it has (one standing in a known space is not moving into a new one).
    fn player_moving_into_new_space(&self) -> Option<bool> {
        None
    }
    /// IsRidingMount (327) of the player being read: the player sits on a horse. None: not known (refused). The server answers it
    /// for a forced greet's candidate (forcegreet.rs: the party's rides are carts, no mounts).
    fn player_riding_mount(&self) -> Option<bool> {
        None
    }
}

/// What the condition functions read of the sky (`Sky`, `FUN_1401876A0`): the current weather (+0x48) and the last one (+0x50), each
/// with its DATA flags byte (`TESWeather` +0x66F: bit 0 Pleasant, 1 Cloudy, 2 Rainy, 3 Snow), and the current weather's share of the
/// transition (+0x1B8, 0..1). A weather of 0: none.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct SkyState {
    pub current: FormId,
    pub current_flags: u8,
    pub last: FormId,
    pub last_flags: u8,
    pub pct: f32,
}

/// Form types the functions test.
pub mod ftype {
    pub const GLOB: u8 = 0x09;
    pub const FACT: u8 = 0x0B;
    pub const RACE: u8 = 0x0E;
    pub const CELL: u8 = 0x3C;
    pub const ACHR: u8 = 0x3E;
    pub const WRLD: u8 = 0x47;
    pub const FLST: u8 = 0x5B;
    pub const NPC_: u8 = 0x2B;
    pub const PACK: u8 = 0x4F;
    pub const VTYP: u8 = 0x62;
    pub const WTHR: u8 = 0x36;
    /// References are 0x3D..=0x46.
    pub fn is_reference(t: u8) -> bool {
        t.wrapping_sub(0x3D) < 10
    }
}

/// The package an actor runs now, as the condition functions read it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct RunningPackage {
    pub form: FormId,
    /// PKDT interrupt flags (0x200: world interactions)
    pub interrupt_flags: u16,
    /// PKDT type (TESPackage +0x24): 18 a procedure tree, 21 Alarm, ...
    pub kind: u8,
    /// the package's template (PKCU), 0 none: GetIsCurrentPackage matches it too (`FUN_140447110`)
    pub template: FormId,
}

/// A function the engine has but this module does not run yet.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Unsupported {
    pub func: u16,
    pub run_on: u32,
    /// the record whose conditions held it (an INFO, a quest's dialogue conditions, a package), 0 when not known
    pub form: FormId,
}

impl Unsupported {
    /// The record whose condition list this is (kept when an inner list already named one).
    pub fn at(self, form: FormId) -> Unsupported {
        Unsupported { form: if self.form == 0 { form } else { self.form }, ..self }
    }
}

/// The functions implemented: (index, name, requires a subject (table +0x20), parameter types (table +0x28), the
/// condition function's address).
pub const FUNCTIONS: &[(u16, &str, bool, &[u32], u64)] = &[
    (1, "GetDistance", true, &[4], 0x1402E5C60),
    (14, "GetActorValue", true, &[5], 0x1402E6290),
    (248, "IsScenePlaying", false, &[67], 0x1402F0710),
    (550, "IsSceneActionComplete", false, &[67, 1], 0x1402F07D0),
    (289, "IsInCombat", true, &[1], 0x1402ECF50),
    (560, "HasKeyword", true, &[59], 0x1402EEF50),
    (629, "GetVMQuestVariable", false, &[14, 76], 0x1402E7700),
    (630, "GetVMScriptVariable", false, &[4, 76], 0x1402E7700),
    // (r851) the packages' remaining functions, docs/re/AI.md 9.7
    (5, "GetLocked", true, &[], 0x1402EB580),
    (6, "GetPos", true, &[8], 0x1402E5DA0),
    (203, "GetDestroyed", true, &[], 0x1402EBC20),
    (278, "IsOwner", true, &[35], 0x1402EC8C0),
    (353, "IsActor", true, &[], 0x1402ED730),
    (430, "GetHealthPercentage", true, &[], 0x1402EA830),
    (565, "GetIsEditorLocation", true, &[61], 0x1402EF340),
    (625, "IsLocationLoaded", false, &[61], 0x1402F0B50),
    (675, "GetGraphVariableInt", true, &[0], 0x1402F38B0),
    (722, "WornApparelHasKeywordCount", true, &[59], 0x1402E7090),
    (18, "GetCurrentTime", false, &[], 0x1402E6560),
    (35, "GetDisabled", true, &[], 0x1402E6790),
    (46, "GetDead", true, &[], 0x1402E6DD0),
    (56, "GetQuestRunning", false, &[14], 0x1402E7830),
    (58, "GetStage", false, &[14], 0x1402E7940),
    (59, "GetStageDone", false, &[14, 23], 0x1402E79C0),
    (62, "IsRaining", false, &[], 0x1402E7D60),
    (67, "GetInCell", true, &[9], 0x1402E8910),
    (69, "GetIsRace", true, &[15], 0x1402E8BC0),
    (71, "GetInFaction", true, &[17], 0x1402E8E20),
    (72, "GetIsID", true, &[21], 0x1402E8F90),
    (73, "GetFactionRank", true, &[17], 0x1402E93D0),
    (74, "GetGlobalValue", false, &[19], 0x1402E9470),
    (75, "IsSnowing", false, &[], 0x1402E7DE0),
    (77, "GetRandomPercent", false, &[], 0x1402E94F0),
    (136, "GetIsReference", true, &[4], 0x1402E9340),
    (170, "GetDayOfWeek", false, &[], 0x1402EB410),
    (300, "IsInInterior", true, &[], 0x1402ED030),
    (310, "GetInWorldspace", true, &[27], 0x1402E89B0),
    (325, "GetWithinPackageLocation", true, &[78], 0x1402F1E30),
    (327, "IsRidingMount", true, &[], 0x1402ED400),
    (358, "IsPlayerMovingIntoNewSpace", false, &[], 0x1402ED760),
    (359, "GetInCurrentLoc", true, &[61], 0x1402EF3D0),
    (362, "HasLinkedRef", true, &[59], 0x1402F3970),
    (543, "GetQuestCompleted", false, &[14], 0x1402E78C0),
    (566, "GetIsAliasRef", true, &[63], 0x1402EF630),
    // condition_functions.txt: no subject required, no parameters (MQ101Scene1 000BECD4 phase 0 "Put everyone in carts": the
    // player's, run on reference 00000014)
    (555, "HasLoaded3D", false, &[], 0x1402E6210),
    // condition_functions.txt: a subject, no parameters (MQ106IntroScene 00032927 phase 6: the inn room's door 000E3A79 shut)
    (157, "GetOpenState", true, &[], 0x1402EB290),
    (612, "GetNumericPackageData", true, &[72], 0x1402F1D40),
    (650, "IsLinkedTo", true, &[4, 59], 0x1402EFC40),
    (639, "GetWithinDistance", true, &[4, 2], 0x1402E5CF0),
    (32, "GetInSameCell", true, &[4], 0x1402E8A80),
    (47, "GetItemCount", true, &[53], 0x1402E6E60),
    (50, "GetTalkedToPC", true, &[], 0x1402E7670),
    (70, "GetIsSex", true, &[18], 0x1402E8CC0),
    (130, "GetPCIsRace", false, &[15], 0x1402E8F30),
    (131, "GetPCIsSex", false, &[18], 0x1402E8F50),
    (426, "GetIsVoiceType", true, &[49], 0x1402E9070),
    (700, "IsCommandedActor", true, &[], 0x1402EF050),
    (249, "IsInDialogueWithPlayer", true, &[], 0x1402F0ED0),
    (123, "IsGreetingPlayer", true, &[], 0x1402EE820),
    // docs/re/AI.md 9.5
    (403, "GetRelationshipRank", true, &[6], 0x1402F0670),
    (182, "GetEquipped", true, &[53], 0x1402EB730),
    (161, "GetIsCurrentPackage", true, &[29], 0x1402EB300),
    (654, "GetBribeSuccess", true, &[], 0x1402F3280),
    (606, "GetKeywordDataForLocation", false, &[61, 59], 0x1402EFD60),
    (84, "GetDeadCount", false, &[25], 0x1402E95E0),
    (80, "GetLevel", true, &[], 0x1402E9560),
    (145, "IsTrespassing", true, &[], 0x1402EAF60),
    (125, "IsGuard", true, &[], 0x1402EA730),
    (372, "IsInList", true, &[37], 0x1402EB930),
    (562, "LocationHasKeyword", true, &[59], 0x1402EF200),
    (453, "GetPlayerTeammate", true, &[], 0x1402EE4D0),
    (415, "GetGroupMemberCount", true, &[], 0x1402EE040),
    (459, "GetCrimeGold", true, &[17], 0x1402F1940),
    (288, "GetFriendHit", true, &[], 0x1402ECE80),
    (144, "GetTrespassWarningLevel", true, &[], 0x1402EAE90),
    (286, "IsSneaking", true, &[], 0x1402ECA30),
    (655, "GetIntimidateSuccess", true, &[], 0x1402F3350),
    (255, "GetOffersServicesNow", true, &[], 0x1402EC770),
    (264, "HasSpell", true, &[7], 0x1402F41A0),
    (277, "GetBaseActorValue", true, &[5], 0x1402E64A0),
    (635, "IsInFavorState", true, &[], 0x1402F2D40),
    (503, "GetAllowWorldInteractions", true, &[], 0x1402F48B0),
    (656, "GetArrestedState", true, &[], 0x1402F3420),
    (79, "GetQuestVariable", false, &[14, 22], 0x1402E76F0),
    (360, "GetInCurrentLocAlias", true, &[63], 0x1402EF580),
    (49, "GetSleeping", true, &[], 0x1402E72C0),
    (45, "GetDetected", true, &[6], 0x1402E6CF0),
    (101, "IsWeaponMagicOut", true, &[], 0x1402E9A70),
    (39, "GetDisease", true, &[], 0x1402E6850),
    (699, "HasMagicEffectKeyword", true, &[59], 0x1402EEFD0),
    (682, "WornHasKeyword", true, &[59], 0x1402EF0D0),
    (596, "SpellHasKeyword", true, &[68, 59], 0x1402EC390),
    (638, "IsInFriendStatewithPlayer", true, &[], 0x1402F4B50),
    (657, "GetArrestingActor", true, &[], 0x1402F34F0),
    (624, "GetInContainer", true, &[4], 0x1402F0AA0),
    // the dialogue's common gates (docs/re/AI.md 9.6)
    (48, "GetGold", true, &[], 0x1402E7200),
    (61, "GetAlarmed", true, &[], 0x1402E7B60),
    (497, "CanPayCrimeGold", true, &[17], 0x1402F1A00),
    (402, "IsBribedbyPlayer", true, &[], 0x1402F4C10),
    (214, "HasMagicEffect", true, &[31], 0x1402EBC90),
    (375, "GetCrimeGoldViolent", true, &[17], 0x1402F1AE0),
    (376, "GetCrimeGoldNonviolent", true, &[17], 0x1402F1BA0),
    (263, "IsWeaponOut", true, &[], 0x1402F40B0),
    (132, "GetPCInFaction", false, &[17], 0x1402E8F70),
    (499, "GetDaysInJail", true, &[], 0x1402F2AC0),
    (651, "GetKeywordDataForCurrentLocation", true, &[59], 0x1402EFCD0),
    (448, "HasPerk", true, &[39], 0x1402EE440),
    (605, "LocAliasIsLocation", false, &[63, 61], 0x1402EFBA0),
    (610, "LocAliasHasKeyword", false, &[63, 59], 0x1402EFE80),
    // the remaining main-quest gates (docs/re/AI.md 14.11)
    (491, "GetMapMarkerVisible", true, &[], 0x1402E56A0),
    (149, "GetIsCurrentWeather", false, &[33], 0x1402E7F50),
    (266, "IsPleasant", false, &[], 0x1402E7C00),
    (640, "GetActorValuePercent", true, &[5], 0x1402E6350),
    (698, "IsAllowedToFly", true, &[], 0x1402E8190),
    (594, "GetIsFlying", true, &[], 0x1402F1190),
    (633, "GetFlyingState", true, &[], 0x1402F1250),
    (250, "GetLocationCleared", false, &[61], 0x1402F0C50),
    (580, "IsBleedingOut", true, &[], 0x1402E8000),
    // mq-run round 147: MQ105BorriTeachScene 0002F7AF phase 26, Wulfgar.GetEquippedShout(WhirlwindSprint) after stage 125's EquipShout
    (579, "GetEquippedShout", true, &[64], 0x1402F03D0),
    // mq-run round 270: the hand's item type from the server's per-character hand state (the games' equip reports, playerin.rs)
    (597, "GetEquippedItemType", true, &[68], 0x1402F0550),
    // docs/re/IDLES.md: the eating idles' tree
    (247, "GetIsUsedItemType", false, &[32], 0x1402E92A0),
    (159, "GetSitting", true, &[], 0x1402E7380),
    // docs/design/mq-run.md "Round 95": MQ302CouncilSceneBegin's phase 2, Player.IsCurrentFurnitureRef(PlayerChair)
    (162, "IsCurrentFurnitureRef", true, &[4], 0x1402E7440),
];

/// Each form type's object type: what `IFormFactory` vfunc +0x28 returns for the factory registered for that type (the
/// factory table 0x141F88B40, indexed by the form type byte). Read from the `ConcreteObjectFormFactory<class, form type,
/// object type, category>` instantiations (RTTI), checked against the vfunc for ALCH (0x11) and INGR (5). A form type
/// with no factory has none.
pub const OBJECT_TYPES: &[(u8, u8)] = &[
    (0x04, 70), (0x05, 72), (0x06, 76), (0x07, 35), (0x08, 37), (0x09, 58), (0x0A, 49), (0x0B, 53), (0x0C, 52),
    (0x0D, 51), (0x0E, 50), (0x0F, 23), (0x10, 64), (0x12, 67), (0x13, 66), (0x14, 24), (0x15, 16), (0x16, 15),
    (0x17, 100), (0x18, 0), (0x19, 33), (0x1A, 1), (0x1B, 2), (0x1C, 3), (0x1D, 4), (0x1E, 5), (0x1F, 6), (0x20, 7),
    (0x21, 90), (0x22, 8), (0x23, 69), (0x24, 42), (0x25, 9), (0x26, 10), (0x27, 21), (0x28, 22), (0x29, 12),
    (0x2A, 20), (0x2B, 13), (0x2C, 14), (0x2D, 19), (0x2E, 17), (0x2F, 30), (0x30, 54), (0x31, 63), (0x32, 32),
    (0x33, 92), (0x34, 97), (0x35, 18), (0x36, 55), (0x37, 56), (0x38, 88), (0x39, 89), (0x4D, 46), (0x50, 25),
    (0x51, 26), (0x52, 27), (0x53, 28), (0x54, 29), (0x55, 31), (0x57, 34), (0x58, 36), (0x59, 59), (0x5A, 60),
    (0x5B, 38), (0x5C, 39), (0x5D, 40), (0x5E, 41), (0x60, 43), (0x62, 48), (0x63, 75), (0x64, 44), (0x65, 45),
    (0x66, 57), (0x67, 61), (0x68, 71), (0x69, 62), (0x6A, 65), (0x6C, 87), (0x6D, 68), (0x6E, 73), (0x6F, 74),
    (0x72, 93), (0x74, 77), (0x76, 78), (0x77, 79), (0x78, 81), (0x79, 80), (0x7B, 82), (0x7C, 83), (0x7D, 84),
    (0x7E, 85), (0x7F, 91), (0x80, 94), (0x81, 95), (0x82, 96), (0x83, 98), (0x84, 99), (0x85, 101), (0x86, 102),
    (0x87, 103), (0x89, 105),
];

/// A form type's object type (`OBJECT_TYPES`), None when the type has no object factory.
pub fn object_type(form_type: u8) -> Option<u8> {
    OBJECT_TYPES.iter().find(|e| e.0 == form_type).map(|e| e.1)
}

/// The game's condition function table (server-rs/sk-sim/src/ai/condition_functions.txt, read from the exe's script function table by
/// tools/re/condition_functions.py): one source for the index -> name mapping, shared with sk-papyrus and the tools.
pub const FUNCTION_TABLE: &str = include_str!("condition_functions.txt");

/// A condition function's name in the game's table (None past its end).
pub fn function_name(func: u16) -> Option<&'static str> {
    FUNCTION_TABLE.lines().find_map(|l| {
        let mut w = l.split(' ');
        (w.next()?.parse::<u16>().ok()? == func).then(|| w.next()).flatten()
    })
}

/// Whether the rules run condition function `func` (one that is not is refused, never guessed: `Unsupported`).
pub fn supported(func: u16) -> bool {
    entry(func).is_some()
}

fn entry(func: u16) -> Option<&'static (u16, &'static str, bool, &'static [u32], u64)> {
    FUNCTIONS.iter().find(|e| e.0 == func)
}

/// SE 29098: parameter k is a reference (types 4, 6, 24, 26: mask 0x5000050).
fn param_is_ref(types: &[u32], k: usize) -> bool {
    types.get(k).is_some_and(|&t| t < 0x1B && (0x500_0050u32 >> t) & 1 != 0)
}

fn package_numeric(v: Option<PackageValue>) -> u64 {
    match v {
        Some(PackageValue::Int(i)) => i as i64 as u64,
        Some(PackageValue::Float(f)) => f as i64 as u64,
        Some(PackageValue::Bool(b)) => b as u64,
        _ => 0,
    }
}

/// (r851) Not a function: an item of a live node whose answer the server fixed at the hand-over (parameter 1: 1 or 0; runner.rs `live_true`).
pub const FIXED: u16 = u16::MAX;

/// `TESConditionItem::IsTrue`.
pub fn item_true(it: &Item, sol: &Solution, env: &dyn CondEnv, rolls: &mut Rolls) -> Result<bool, Unsupported> {
    item_eval(it, sol, env, rolls).map(|e| e.result)
}

/// One condition item as it was judged: the subject it ran on, the parameters after alias/package resolution, the
/// function's value (None: the function returned false, or it needs a subject and had none), the value compared with.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct ItemEval {
    pub subject: RefId,
    pub p1: u64,
    pub p2: u64,
    pub seen: Option<f64>,
    pub needed: f32,
    pub result: bool,
}

/// `item_true` with what it saw (the same steps; `item_true` is this).
pub fn item_eval(it: &Item, sol: &Solution, env: &dyn CondEnv, rolls: &mut Rolls) -> Result<ItemEval, Unsupported> {
    env.note_function(it.func);
    let e = entry(it.func).ok_or(Unsupported { func: it.func, run_on: it.run_on, form: 0 })?;
    let (mut subject, mut target) = (sol.subject, sol.target);
    match it.run_on {
        0 => {}
        1 => std::mem::swap(&mut subject, &mut target),
        2 => subject = it.reference,
        3 => {
            target = sol.subject;
            subject = if env.form_type(sol.subject) == Some(ftype::ACHR) { env.combat_target(sol.subject) } else { 0 };
        }
        4 => {
            subject = if sol.subject != 0 { env.linked_ref(sol.subject) } else { 0 };
            target = 0;
        }
        5 => {
            subject = if sol.quest != 0 { env.alias_ref(sol.quest, it.p3 as u32) } else { env.package_alias_ref(sol.package, it.p3 as i32, it.func).unwrap_or(0) };
            target = 0;
        }
        6 => {
            subject = match (sol.package != 0 && sol.subject != 0).then(|| env.package_input_of(sol.package, it.p3 as u8, sol.subject)).flatten() {
                Some(PackageValue::Ref(r)) => r,
                _ => 0,
            };
            target = 0;
        }
        _ => return Err(Unsupported { func: it.func, run_on: it.run_on, form: 0 }),
    }
    if it.op_flags & flag::SWAP != 0 && subject != 0 && target != 0 {
        std::mem::swap(&mut subject, &mut target);
    }
    let types = e.3;
    let (mut p1, mut p2) = (it.p1 as u64, it.p2 as u64);
    if it.op_flags & flag::ALIASES != 0 {
        if sol.quest != 0 {
            if param_is_ref(types, 0) {
                p1 = env.alias_ref(sol.quest, it.p1) as u64;
            }
            if param_is_ref(types, 1) {
                p2 = env.alias_ref(sol.quest, it.p2) as u64;
            }
        }
    } else if it.op_flags & flag::PACKAGE_DATA != 0 {
        // a reference parameter is the input's reference; another, the input's number (SE 29097 types are not read here)
        let resolve = |id: u64, k: usize| -> u64 {
            // (r851) a keyword parameter (type 59) is not read from the package data: it is 0 (0x140456150's table 0x141E8CAC0, byte +5)
            if sol.package == 0 || types.get(k) == Some(&59) {
                return 0;
            }
            // (r861, `SK_PACKAGE_DATA_PARAMS`) a parameter the function does not have is not read from the package data: GetIsReference
            // (one parameter) flagged 0x08 read its unused p2 (0) as input 00, a Location, and was refused on it (WEDL03GroupMovement
            // 000B8145 node 8, leg 06)
            if k >= types.len() && crate::worlddata::package_data_params_on() {
                return 0;
            }
            let v = env.package_input_of(sol.package, id as u8, sol.subject);
            if param_is_ref(types, k) {
                if let Some(PackageValue::Ref(r)) = v { r as u64 } else { 0 }
            } else {
                package_numeric(v)
            }
        };
        p1 = resolve(p1, 0);
        p2 = resolve(p2, 1);
    } else if p1 == 0 && param_is_ref(types, 0) {
        p1 = target as u64;
    }
    let value = if it.op_flags & flag::GLOBAL != 0 && it.value_bits != 0 { env.global(it.value_bits).unwrap_or(0.0) } else { f32::from_bits(it.value_bits) };
    let mut out = ItemEval { subject, p1, p2, seen: None, needed: value, result: false };
    if e.2 && subject == 0 {
        return Ok(out);
    }
    let v = match env.answer(it.func, subject, p1, p2, sol) {
        Some(v) => v,
        None => match run(it.func, subject, p1, p2, &it.text, sol, env, rolls)? {
            Some(v) => v,
            None => return Ok(out),
        },
    };
    out.seen = Some(v);
    out.result = compare(it.op(), v as f32, value);
    Ok(out)
}

/// Every item of a condition list, one line each, with what it saw and whether it was true (`FALSE` marked), for a
/// line or package that came out false. All items are evaluated (no early exit), on a copy of `rolls` so a
/// GetRandomPercent here draws nothing from the live stream. The OR groups are shown by "OR" at an item's end.
pub fn explain(items: &[Item], sol: &Solution, env: &dyn CondEnv, rolls: &Rolls) -> Vec<String> {
    const OPS: [&str; 6] = ["==", "!=", ">", ">=", "<", "<="];
    const RUN_ON: [&str; 8] = ["subject", "target", "reference", "combat target", "linked ref", "quest alias", "package data", "event data"];
    let mut r = *rolls;
    items
        .iter()
        .map(|it| {
            let name = function_name(it.func).unwrap_or("?");
            let run_on = match it.run_on {
                2 => format!("ref {:08X}", it.reference),
                5 => format!("alias {}", it.p3),
                n => RUN_ON.get(n as usize).copied().unwrap_or("?").to_string(),
            };
            let op = OPS.get(it.op() as usize).copied().unwrap_or("?");
            let needed = if it.op_flags & flag::GLOBAL != 0 { format!("global {:08X}", it.value_bits) } else { format!("{}", f32::from_bits(it.value_bits)) };
            let text = if it.text.is_empty() { String::new() } else { format!(" \"{}\"", it.text.as_str()) };
            let or = if it.is_or() { " OR" } else { "" };
            match item_eval(it, sol, env, &mut r) {
                Ok(e) => format!(
                    "{} {name}({:08X}, {:08X}{text}) on {run_on}={:08X} {op} {needed}: seen {} needed {}{or}",
                    if e.result { "true " } else { "FALSE" },
                    e.p1,
                    e.p2,
                    e.subject,
                    e.seen.map_or("none".to_string(), |v| format!("{v}")),
                    e.needed
                ),
                Err(_) => format!("UNSERVED {name}({:08X}, {:08X}{text}) on {run_on} {op} {needed}{or}", it.p1, it.p2),
            }
        })
        .collect()
}

/// (r851) One condition function's value on resolved parameters (what `item_eval` compares): how the story's model answers for the
/// region sim and the schedule (`CondEnv::answer`). A function that returns false has no value: refused.
pub fn value_of(func: u16, s: RefId, p1: u64, p2: u64, sol: &Solution, env: &dyn CondEnv, rolls: &mut Rolls) -> Result<f64, Unsupported> {
    let no = Unsupported { func, run_on: 0, form: s };
    env.note_function(func);
    if entry(func).ok_or(no)?.2 && s == 0 {
        return Err(no);
    }
    run(func, s, p1, p2, &Text::default(), sol, env, rolls)?.ok_or(no)
}

/// The condition functions. None = the function returned false (the item is false).
#[allow(clippy::too_many_arguments)]
fn run(func: u16, s: RefId, p1: u64, p2: u64, text: &Text, sol: &Solution, env: &dyn CondEnv, rolls: &mut Rolls) -> Result<Option<f64>, Unsupported> {
    let is_actor = |r: RefId| r != 0 && env.form_type(r) == Some(ftype::ACHR);
    let is_ref = |r: u64| r != 0 && env.form_type(r as u32).is_some_and(ftype::is_reference);
    let b = |x: bool| if x { 1.0 } else { 0.0 };
    let p1f = p1 as u32;
    let is_race = |r: RefId, race: FormId| b(r != 0 && env.form_type(race) == Some(ftype::RACE) && env.race(r) != 0 && env.race(r) == race);
    let is_sex = |r: RefId, sex: i32| b(r != 0 && env.sex(r) == Some(sex));
    Ok(Some(match func {
        1 => {
            if s != 0 && p1 != 0 {
                env.distance(s, p1f) as f64
            } else {
                0.0
            }
        }
        14 => {
            if is_actor(s) {
                env.actor_value(s, p1f) as f64
            } else {
                0.0
            }
        }
        18 => env.game_hour() as f64,
        35 => b(env.is_disabled(s)),
        46 => b(is_actor(s) && env.is_dead(s)),
        56 => b(p1 != 0 && env.quest_running(p1f)),
        58 => {
            if p1 != 0 {
                env.quest_stage(p1f) as f64
            } else {
                0.0
            }
        }
        59 => b(p1 != 0 && env.quest_stage_done(p1f, p2 as u16)),
        62 => b(env.raining()),
        67 => {
            let who = if is_ref(p2) { p2 as u32 } else { s };
            let party = if who == env.player() { env.party_cells() } else { Vec::new() };
            b(who != 0 && env.form_type(p1f) == Some(ftype::CELL) && (if party.is_empty() { env.cell(who) == p1f } else { party.contains(&p1f) }))
        }
        69 => is_race(s, p1f),
        130 => is_race(env.player(), p1f),
        32 => {
            // both parent cells (+0x60), the parameter only if it is a reference
            // where the player is a party (the server's story), the player side holds when any of them is in the other's
            // cell (as GetInCell, 67): MQ203RiverwoodScene 00037BDF phase 0 ends on Player.GetInSameCell(Delphine / Esbern)
            // and sat 25 min at phase 0 while the party stood in the inn with them (mq-run round 18, leg 9)
            if s != 0 && is_ref(p1) && (s == env.player()) != (p1f == env.player()) {
                let party = env.party_cells();
                if !party.is_empty() {
                    let other = env.cell(if s == env.player() { p1f } else { s });
                    return Ok(Some(b(other != 0 && party.contains(&other))));
                }
            }
            let c = if is_ref(p1) { env.cell(p1f) } else { 0 };
            b(s != 0 && c != 0 && env.cell(s) == c)
        }
        47 => {
            // |count| (the i16 made positive); a FLST sums its loaded forms that are bound objects (SE 21332)
            if s == 0 || !env.has_inventory(s) {
                0.0
            } else if env.is_bound_object(p1f) {
                env.item_count(s, p1f).unsigned_abs() as f64
            } else if env.form_type(p1f) == Some(ftype::FLST) {
                env.list_forms(p1f).into_iter().filter(|&f| env.is_bound_object(f)).map(|f| env.item_count(s, f).unsigned_abs() as f64).sum()
            } else {
                0.0
            }
        }
        50 => b(is_actor(s) && env.talked_to_pc(s)),
        70 => is_sex(s, p1 as i32),
        131 => is_sex(env.player(), p1 as i32),
        426 => {
            // the voice type is cached per subject (0x142FC4FC8 / 0x142FC4FD0); a FLST: contains it; a VTYP: equal
            let v = env.voice_type(s);
            b(p1 != 0
                && match env.form_type(p1f) {
                    Some(ftype::FLST) => env.list_contains(p1f, v),
                    Some(ftype::VTYP) => v == p1f,
                    _ => false,
                })
        }
        700 => b(is_actor(s) && env.is_commanded(s)),
        // ---- docs/re/AI.md 9.5
        403 => {
            if is_actor(s) && p1 != 0 {
                env.relationship_rank(s, p1f) as f64
            } else {
                0.0
            }
        }
        182 => {
            // the actor has inventory changes; a FLST: any of its loaded bound objects worn (FUN_1402F5380); else a bound object worn
            if is_actor(s) && p1 != 0 && env.has_inventory(s) {
                if env.form_type(p1f) == Some(ftype::FLST) {
                    b(env.list_forms(p1f).into_iter().any(|f| env.is_bound_object(f) && env.is_worn(s, f)))
                } else {
                    b(env.is_bound_object(p1f) && env.is_worn(s, p1f))
                }
            } else {
                0.0
            }
        }
        // IsCurrentFurnitureRef (0x1402E7440): an actor (form type 0x3E; else 0) whose process' furniture handle resolves to the
        // parameter reference: 1, else 0. (The engine compares the resolved pointer with the parameter: no furniture and no
        // parameter is 1.)
        162 => {
            if !is_actor(s) {
                0.0
            } else {
                match env.is_current_furniture(s, p1f) {
                    Some(v) => b(v),
                    None => return Err(Unsupported { func: 162, run_on: 0, form: 0 }),
                }
            }
        }
        161 => {
            // the parameter must be a PACK (type byte 'O'); the actor's package or its template is it
            let (pk, tm) = env.current_package(s);
            b(is_actor(s) && p1 != 0 && env.form_type(p1f) == Some(ftype::PACK) && pk != 0 && (pk == p1f || tm == p1f))
        }
        654 => b(is_actor(s) && bribe_succeeds(s, env)),
        606 => {
            if p1 != 0 && p2 != 0 {
                env.location_keyword_data(p1f, p2 as u32) as f64
            } else {
                0.0
            }
        }
        84 => {
            if p1 != 0 {
                env.dead_count(p1f) as f64
            } else {
                0.0
            }
        }
        80 => {
            if is_actor(s) {
                env.level(s) as f64
            } else {
                0.0
            }
        }
        145 => b(is_actor(s) && env.trespassing(s)),
        277 => {
            // the handler reads the actor's value owner (+0xB0) and returns its base value; parameter 1 is the actor value
            if !is_actor(s) {
                0.0
            } else {
                match env.base_actor_value(s, p1 as u32) {
                    Some(v) => v as f64,
                    None => return Err(Unsupported { func: 277, run_on: 0, form: 0 }),
                }
            }
        }
        255 => b(is_actor(s) && offers_services(s, env, rolls)?),
        264 => b(is_actor(s) && p1 != 0 && env.has_spell(s, p1f)),
        635 => b(is_actor(s) && env.favor_state(s)),
        // GetAllowWorldInteractions (0x1402F48B0): 1, but 0 for an actor `Character::sub_1405D17C0(actor, 9)` (0x1405D9DA0) says
        // is held back: one doing a favor (`ActorProcess::IsDoingFavor`, the process's +0x459), or one whose running package
        // lacks interrupt flag bit 9 (0x200, "world interactions"). No process or no running package: allowed.
        // GetDetected (0x1402E6CF0): the subject's detection level of the parameter actor (RequestDetectionLevel, mode 3)
        // is above 0; either not an actor: 0
        45 => {
            if !is_actor(s) || !is_actor(p1f) {
                0.0
            } else {
                match env.detection_level(s, p1f) {
                    Some(l) => b(l > 0),
                    None => return Err(Unsupported { func: 45, run_on: 0, form: 0 }),
                }
            }
        }
        // HasLoaded3D (0x1402E6210): the subject's 3D is loaded (no subject: 0)
        157 => match env.open_state(s) {
            Some(v) => v as f64,
            None => return Err(Unsupported { func: 157, run_on: 0, form: 0 }),
        },
        555 => {
            if s == 0 {
                0.0
            } else {
                match env.loaded_3d(s) {
                    Some(v) => b(v),
                    None => return Err(Unsupported { func: 555, run_on: 0, form: 0 }),
                }
            }
        }
        // GetDisease (0x1402E6850): the reference's magic target (none for a non-actor: 0) has an active effect whose spell
        // is a disease (spell type 1) and that is not dispelled (flag 0x40000) (`MagicTarget::sub_140552F00` with
        // IsSpellTypeTargetFunctor)
        39 => {
            if !is_actor(s) {
                0.0
            } else {
                match env.has_disease(s) {
                    Some(d) => b(d),
                    None => return Err(Unsupported { func: 39, run_on: 0, form: 0 }),
                }
            }
        }
        // IsWeaponMagicOut (0x1402E9A70): the weapon state is 2 or more (drawing, drawn, sheathing)
        101 => {
            if !is_actor(s) {
                0.0
            } else {
                match env.weapon_state(s) {
                    Some(w) => b(w >= 2),
                    None => return Err(Unsupported { func: 101, run_on: 0, form: 0 }),
                }
            }
        }
        // HasMagicEffectKeyword (0x1402EEFD0 -> `TESObjectREFR::HasEffectKeyword` 0x14029DB70): the subject's magic target
        // (vfunc +0x2E8) has an active effect with the keyword; no subject or no keyword: 0
        699 => {
            if s == 0 || p1 == 0 {
                0.0
            } else {
                match env.has_effect_keyword(s, p1f) {
                    Some(h) => b(h),
                    None => return Err(Unsupported { func: 699, run_on: 0, form: 0 }),
                }
            }
        }
        // WornHasKeyword (0x1402EF0D0): the subject's container changes' worn items have the keyword; no subject, no
        // keyword or no container changes: 0
        682 => {
            if s == 0 || p1 == 0 {
                0.0
            } else {
                match env.worn_has_keyword(s, p1f) {
                    Some(h) => b(h),
                    None => return Err(Unsupported { func: 682, run_on: 0, form: 0 }),
                }
            }
        }
        // SpellHasKeyword (0x1402EC390, "CurrentSpellHasKeyword"): the subject is an actor (form type 0x3E) and a keyword is
        // given, the spell it has selected for casting source p1 (`Actor`+0x1C0 + p1 * 8) exists and has the keyword
        // (`MagicItem::HasKeyword`: its own, or an effect's base effect's): 1; otherwise 0. (A source past 3 reads past the
        // array in the engine: no data has one; 0 here.)
        596 => {
            if !is_actor(s) || p2 == 0 || p1 > 3 {
                0.0
            } else {
                match env.spell_has_keyword(s, p1f, p2 as u32) {
                    Some(h) => b(h),
                    None => return Err(Unsupported { func: 596, run_on: 0, form: 0 }),
                }
            }
        }
        // IsInFriendStatewithPlayer (0x1402F4B50): bribed or intimidated, or the player's relationship value with the actor
        // (`PlayerCharacter::sub_1406D4110`: a unique actor's relationship rank with the player, else 0) at least the
        // Friend level's (relationship level 3's value, 1)
        638 => {
            if !is_actor(s) {
                0.0
            } else {
                match env.bribed_or_intimidated(s) {
                    Some(true) => 1.0,
                    Some(false) => match env.is_unique(s) {
                        Some(true) => b(env.relationship_rank(env.player(), s) >= 1),
                        Some(false) => 0.0,
                        None => return Err(Unsupported { func: 638, run_on: 0, form: 0 }),
                    },
                    None => return Err(Unsupported { func: 638, run_on: 0, form: 0 }),
                }
            }
        }
        // GetQuestVariable (0x1402E76F0): the old script variables; the function only writes 0
        79 => 0.0,
        // GetArrestedState (0x1402F3420): an actor with a process whose arrested flag is set
        656 => {
            if !is_actor(s) {
                0.0
            } else {
                match env.arrested(s) {
                    Some(a) => b(a),
                    None => return Err(Unsupported { func: 656, run_on: 0, form: 0 }),
                }
            }
        }
        // GetArrestingActor (0x1402F34F0 -> `Character::sub_1405DFF50`): a guard (+0xE0 bit 30) running an Alarm package
        // (type 21) whose target is arrested. A guard on any other package, or none: 0. (An Alarm package's target is not
        // known here: refused.)
        657 => {
            if !is_actor(s) || !env.is_guard(s) {
                0.0
            } else {
                match env.running_package(s) {
                    Some(None) => 0.0,
                    Some(Some(p)) if p.kind != 21 => 0.0,
                    _ => return Err(Unsupported { func: 657, run_on: 0, form: 0 }),
                }
            }
        }
        503 => {
            if !is_actor(s) {
                1.0
            } else if env.favor_state(s) {
                0.0
            } else {
                match env.running_package(s) {
                    Some(Some(p)) => b(p.interrupt_flags & 0x200 != 0),
                    Some(None) => 1.0,
                    None => return Err(Unsupported { func: 503, run_on: 0, form: 0 }),
                }
            }
        }
        624 => b(s != 0 && p1 != 0 && env.in_container(s, p1f)),
        // GetGold (0x1402E7200): the subject's count of Gold001 (form 0xF) in its inventory (a container and inventory changes); else 0
        48 => {
            if s == 0 {
                0.0
            } else {
                match env.gold(s) {
                    Some(n) => n as f64,
                    None => return Err(Unsupported { func: 48, run_on: 0, form: 0 }),
                }
            }
        }
        // GetAlarmed (0x1402E7B60): an actor whose running package (`FUN_140604210`: the process's override package, middle-high
        // +0x60, else its current one +0x20) is of type 21 (Alarm); no process or no package: 0
        61 => {
            if !is_actor(s) {
                0.0
            } else {
                match env.running_package(s) {
                    Some(Some(p)) => b(p.kind == 21),
                    Some(None) => 0.0,
                    None => return Err(Unsupported { func: 61, run_on: 0, form: 0 }),
                }
            }
        }
        // CanPayCrimeGold (0x1402F1A00): an actor subject; the player's gold (`Actor::GetGoldAmount` 0x1405EFA10) is at least its
        // bounty (vfunc +0x5D0) with the parameter faction, else with the subject's crime faction (`FUN_1405E2CE0`); unsigned compare
        497 => {
            if !is_actor(s) {
                0.0
            } else {
                let f = if p1 != 0 { p1f } else { env.crime_faction(s) };
                match (env.gold(env.player()), env.player_crime_gold(f)) {
                    (Some(g), Some(c)) => b(c[0] <= g as u32),
                    _ => return Err(Unsupported { func: 497, run_on: 0, form: 0 }),
                }
            }
        }
        // GetCrimeGoldViolent / GetCrimeGoldNonviolent (0x1402F1AE0 / 0x1402F1BA0): an actor subject; the player's violent (vfunc
        // +0x968) / non-violent (+0x970) bounty with the parameter faction, else the subject's crime faction
        375 | 376 => {
            if !is_actor(s) {
                0.0
            } else {
                let f = if p1 != 0 { p1f } else { env.crime_faction(s) };
                match env.player_crime_gold(f) {
                    Some(c) => (if func == 375 { c[1] } else { c[2] }) as f64,
                    None => return Err(Unsupported { func, run_on: 0, form: 0 }),
                }
            }
        }
        // IsBribedbyPlayer (0x1402F4C10): an actor that `Actor::IsBribed` (0x1405DA470)
        402 => {
            if !is_actor(s) {
                0.0
            } else {
                match env.bribed(s) {
                    Some(v) => b(v),
                    None => return Err(Unsupported { func: 402, run_on: 0, form: 0 }),
                }
            }
        }
        // HasMagicEffect (0x1402EBC90): an actor subject and an effect; its magic target (vfunc +0x2E8) has an active effect of it
        214 => {
            if !is_actor(s) || p1 == 0 {
                0.0
            } else {
                match env.has_magic_effect(s, p1f) {
                    Some(v) => b(v),
                    None => return Err(Unsupported { func: 214, run_on: 0, form: 0 }),
                }
            }
        }
        // IsWeaponOut (0x1402F40B0): an actor whose weapon state is above 2 (drawn, wanting to sheathe, sheathing): 2 with a weapon in
        // either hand, else 1 with no spell selected in the left or right source (fists), else 0; any other: 0
        263 => {
            if !is_actor(s) {
                0.0
            } else {
                match env.weapon_state(s) {
                    Some(w) if w <= 2 => 0.0,
                    Some(_) => match env.hands(s) {
                        Some((true, _)) => 2.0,
                        Some((false, spell)) => b(!spell),
                        None => return Err(Unsupported { func: 263, run_on: 0, form: 0 }),
                    },
                    None => return Err(Unsupported { func: 263, run_on: 0, form: 0 }),
                }
            }
        }
        // GetPCInFaction (0x1402E8F70): GetInFaction (0x1402E8E20) run on the player
        132 => {
            let pc = env.player();
            b(is_actor(pc) && env.form_type(p1f) == Some(ftype::FACT) && env.in_faction(pc, p1f))
        }
        // GetDaysInJail (0x1402F2AC0): for an actor subject, the player's +0xD18
        499 => {
            if !is_actor(s) {
                0.0
            } else {
                match env.days_in_jail() {
                    Some(d) => d as f64,
                    None => return Err(Unsupported { func: 499, run_on: 0, form: 0 }),
                }
            }
        }
        // GetKeywordDataForCurrentLocation (0x1402EFCD0): the subject's current location's data for the keyword (`FUN_140254800`, as
        // GetKeywordDataForLocation); no location: 0
        651 => {
            if s == 0 {
                0.0
            } else {
                match env.current_location(s) {
                    Some(0) => 0.0,
                    Some(l) if p1 != 0 => env.location_keyword_data(l, p1f) as f64,
                    Some(_) => 0.0,
                    None => return Err(Unsupported { func: 651, run_on: 0, form: 0 }),
                }
            }
        }
        // HasPerk (0x1402EE440): an actor that `Actor::HasPerk` (0x1406025A0)
        448 => {
            if !is_actor(s) {
                0.0
            } else {
                match env.has_perk(s, p1f) {
                    Some(v) => b(v),
                    None => return Err(Unsupported { func: 448, run_on: 0, form: 0 }),
                }
            }
        }
        // LocAliasIsLocation (0x1402EFBA0): the evaluating quest's location alias p1 (`FUN_140388190`, as GetInCurrentLocAlias) is the
        // location p2 (no quest: none, which equals a p2 of none)
        605 => {
            let loc = if sol.quest != 0 { env.alias_ref(sol.quest, p1f) } else { 0 };
            b(loc as u64 == p2)
        }
        // LocAliasHasKeyword (0x1402EFE80): the evaluating quest's location alias p1 holds a location whose keyword form (+0x30,
        // HasKeyword vfunc +0x20) has keyword p2; no quest, no fill or no keyword: 0
        610 => {
            let loc = if sol.quest != 0 { env.alias_ref(sol.quest, p1f) } else { 0 };
            if loc == 0 || p2 == 0 {
                0.0
            } else {
                match env.form_has_keyword(loc, p2 as u32) {
                    Some(v) => b(v),
                    None => return Err(Unsupported { func: 610, run_on: 0, form: 0 }),
                }
            }
        }
        // GetMapMarkerVisible (0x1402E56A0): the subject reference's map marker data (`FUN_1402B89A0`: ExtraMapMarker 0x2C's
        // MapMarkerData): 1 when visible (flags bit 0, `FUN_140154020`), 2 when it can also be travelled to (bit 1, `FUN_140154050`);
        // no reference or no marker data: 0
        491 => {
            if s == 0 {
                0.0
            } else {
                match env.map_marker_flags(s) {
                    Some(f) if f & 1 != 0 => {
                        if f & 2 != 0 {
                            2.0
                        } else {
                            1.0
                        }
                    }
                    Some(_) => 0.0,
                    None => return Err(Unsupported { func: 491, run_on: 0, form: 0 }),
                }
            }
        }
        // GetIsCurrentWeather (0x1402E7F50): the sky's current weather (+0x48) is the parameter (a WTHR, 0x36), or is in it (a FLST,
        // 0x5B: `BGSListForm::GetItemIndex` 0x1402D6820 != -1); no parameter or no current weather: 0
        149 => match env.sky() {
            None => return Err(Unsupported { func: 149, run_on: 0, form: 0 }),
            Some(sky) => {
                if p1 == 0 || sky.current == 0 {
                    0.0
                } else {
                    match env.form_type(p1f) {
                        Some(ftype::WTHR) => b(p1f == sky.current),
                        Some(ftype::FLST) => b(env.list_contains(p1f, sky.current)),
                        _ => 0.0,
                    }
                }
            }
        },
        // IsPleasant (0x1402E7C00): the current weather's share (+0x1B8) when it is Pleasant (DATA flags bit 0) plus 1 - that share when
        // the last weather (+0x50) is, in doubles from the f32 share
        266 => match env.sky() {
            None => return Err(Unsupported { func: 266, run_on: 0, form: 0 }),
            Some(sky) => {
                let cur = if sky.current != 0 && sky.current_flags & 1 != 0 { sky.pct as f64 } else { 0.0 };
                let last = if sky.last != 0 && sky.last_flags & 1 != 0 { 1.0 - sky.pct as f64 } else { 0.0 };
                last + cur
            }
        },
        // GetActorValuePercent (0x1402E6350): an actor's `FUN_1405DEB30`: GetActorValue / GetPermanentActorValue in f32, 1 when the
        // permanent value is 0; not an actor: 0
        640 => {
            if !is_actor(s) {
                0.0
            } else {
                match env.actor_value_and_permanent(s, p1f) {
                    Some((_, perm)) if perm == 0.0 => 1.0,
                    Some((cur, perm)) => (cur / perm) as f64,
                    None => return Err(Unsupported { func: 640, run_on: 0, form: 0 }),
                }
            }
        }
        // IsAllowedToFly (0x1402E8190): an actor's `Actor::CanFly` (0x1405D90B0, SE 36238): its race (+0x1F0) has DATA flag 0x80 (Flies),
        // then the animation graph's bool variable (the string cache 0x141F82B40 + 0x3C0) is false, +0xC4 bit 12 set and bit 9 clear, and
        // Health (actor value 24) above 0. A race without the flag: 0 (the rest is not modelled: a flying race is refused)
        // GetIsFlying: what the environment knows (sk-papyrus model.rs `landing`: an actor a script grounded), else refused
        594 => match env.is_flying(s) {
            Some(v) => b(v),
            None => return Err(Unsupported { func: 594, run_on: 0, form: 0 }),
        },
        // (mq-run round 213) GetFlyingState: what the environment knows (sk-papyrus model.rs `flying`: the server's own flight of a story
        // dragon, the value its Papyrus GetFlyingState answers; `landing`: a dragon a script or Dragonrend grounded, 0), else refused.
        // MQ206 000C64F7-9 (MQ206PresentDayScene's looping phase-11 chatter) read it on Alduin.
        633 => match env.flying_state(s) {
            Some(v) => v as f64,
            None => return Err(Unsupported { func: 633, run_on: 0, form: 0 }),
        },
        // (mq-run round 213) GetLocationCleared(location): 1 when the location is known cleared (a script's SetCleared on the server);
        // otherwise refused, since the engine's own clearing (a boss's death) is not modelled, so "not cleared" is never known here.
        // MQ106 00103229 (Delphine's chatter, no fragment) reads it.
        250 => match env.location_cleared(p1f) {
            Some(v) => b(v),
            None => return Err(Unsupported { func: 250, run_on: 0, form: p1f }),
        },
        // IsBleedingOut: what the environment knows (sk-papyrus model.rs `bleeding`: a story actor the server's fight struck down and
        // kept), else refused (mq-run round 99: MQ206PresentDayScene 0004496D phase 11 on Alduin)
        580 => match env.is_bleeding_out(s) {
            Some(v) => b(v),
            None => return Err(Unsupported { func: 580, run_on: 0, form: 0 }),
        },
        // GetEquippedShout (0x1402F03D0): the actor's equipped shout (`Actor` +0x1D0 equippedShout) is the parameter. What the
        // environment knows (sk-papyrus model.rs `equipped_shouts`: a script's EquipShout on the server), else refused (mq-run round 147)
        // (mq-run round 270) GetEquippedItemType: the hand's item type (0 left, 1 right; another hand 0 as the engine's table)
        597 => match env.equipped_item_type(s, p1f as i32) {
            Some(v) => v as f64,
            None => return Err(Unsupported { func: 597, run_on: 0, form: 0 }),
        },
        579 => match env.equipped_shout(s) {
            Some(f) => b(s != 0 && p1 != 0 && f == p1f),
            None => return Err(Unsupported { func: 579, run_on: 0, form: 0 }),
        },
        698 => {
            if !is_actor(s) {
                0.0
            } else {
                match env.race_flags(env.race(s)) {
                    Some(f) if f & 0x80 == 0 => 0.0,
                    _ => return Err(Unsupported { func: 698, run_on: 0, form: 0 }),
                }
            }
        }
        125 => b(is_actor(s) && env.is_guard(s)),
        372 => b(s != 0 && p1 != 0 && env.list_contains(p1f, env.base_object(s))),
        // the subject's base object (+0x40) form type's object type (the factory's vfunc +0x28) equals the parameter;
        // no subject, no base or no factory: 0. (The engine reads +0x40 itself, not the leveled base `base_object`
        // gives: the same for an item reference, the case the idles use.)
        // an actor's sit state: want to sit or waiting for the animation 2, sitting 3, want to stand 4, else 0
        // GetSleeping (0x1402E72C0): the sit/sleep state's sleep half (5, 6 -> 2, 7 -> 3, 8 -> 4)
        49 => {
            if is_actor(s) {
                match env.sit_state(s) {
                    5 | 6 => 2.0,
                    7 => 3.0,
                    8 => 4.0,
                    _ => 0.0,
                }
            } else {
                0.0
            }
        }
        159 => {
            if is_actor(s) {
                match env.sit_state(s) {
                    1 | 2 => 2.0,
                    3 => 3.0,
                    4 => 4.0,
                    _ => 0.0,
                }
            } else {
                0.0
            }
        }
        247 => b(s != 0 && env.form_type(env.base_object(s)).and_then(object_type) == Some(p1 as u8) && p1 < 256),
        562 => b(s != 0 && p1 != 0 && env.location_has_keyword(s, p1f)),
        453 => b(is_actor(s) && env.player_teammate(s)),
        655 => {
            // the target's confidence is in the AI data of the export (NX lines); an export without it cannot answer
            if !is_actor(s) {
                0.0
            } else {
                match env.confidence(s) {
                    Some(c) => b(intimidate_succeeds(s, c, env)),
                    None => return Err(Unsupported { func: 655, run_on: 0, form: 0 }),
                }
            }
        }
        415 => {
            if is_actor(s) {
                env.group_member_count(s) as f64
            } else {
                0.0
            }
        }
        459 => {
            // the parameter faction, else the actor's crime faction
            if is_actor(s) {
                let f = if p1 != 0 { p1f } else { env.crime_faction(s) };
                env.crime_gold(f) as f64
            } else {
                0.0
            }
        }
        288 => {
            if is_actor(s) {
                env.friend_hit(s) as f64
            } else {
                0.0
            }
        }
        144 => {
            if is_actor(s) {
                env.trespass_warning_level(s) as f64
            } else {
                -1.0
            }
        }
        286 => b(is_actor(s) && env.sneaking(s)),
        249 => b(env.in_dialogue_with_player(s)),
        123 => b(is_actor(s) && env.greeting_player(s)),
        71 => b(is_actor(s) && env.form_type(p1f) == Some(ftype::FACT) && env.in_faction(s, p1f)),
        72 => b(s != 0 && p1 != 0 && env.base_object(s) == p1f),
        73 => {
            if is_actor(s) && env.form_type(p1f) == Some(ftype::FACT) {
                env.faction_rank(s, p1f) as f64
            } else {
                -1.0
            }
        }
        74 => {
            if env.form_type(p1f) == Some(ftype::GLOB) {
                env.global(p1f).unwrap_or(0.0) as f64
            } else {
                -1.0
            }
        }
        75 => b(env.snowing()),
        // (r851, docs/re/AI.md 9.7) the packages' remaining functions
        5 => b(s != 0 && env.is_locked(s).ok_or(Unsupported { func, run_on: 0, form: s })?),
        6 => {
            // the axis is a character: 'X' 'Y' 'Z'
            let p = env.position(s).ok_or(Unsupported { func, run_on: 0, form: s })?;
            (0x58..=0x5A).contains(&p1).then(|| p[p1 as usize - 0x58] as f64).unwrap_or(0.0)
        }
        203 => b(s != 0 && env.is_destroyed(s).ok_or(Unsupported { func, run_on: 0, form: s })?),
        278 => {
            // no parameter: the player's base; the owner is a form (an NPC or a faction), compared as it is
            let who = if p1 == 0 { env.base_object(env.player()) } else { p1f };
            b(s != 0 && who != 0 && env.owner(s).ok_or(Unsupported { func, run_on: 0, form: s })? == who)
        }
        353 => b(is_actor(s)),
        430 => {
            if is_actor(s) {
                let (now, max) = env.health(s).ok_or(Unsupported { func, run_on: 0, form: s })?;
                if max != 0.0 { (now / max) as f64 } else { 1.0 }
            } else {
                0.0
            }
        }
        565 => b(s != 0 && p1 != 0 && env.editor_in_location(p1f, s).ok_or(Unsupported { func, run_on: 0, form: s })?),
        625 => b(p1 != 0 && env.location_loaded(p1f).ok_or(Unsupported { func, run_on: 0, form: p1f })?),
        675 => env.graph_int(s, text.as_str()).ok_or(Unsupported { func, run_on: 0, form: s })? as f64,
        722 => env.worn_keyword_count(s, p1f).ok_or(Unsupported { func, run_on: 0, form: s })? as f64,
        77 => {
            // the game's MT, bounded: u32 % 100 (SE 67018)
            (((rolls.next_u64() >> 32) as u32) % 100) as f64
        }
        136 => b(s != 0 && is_ref(p1) && s == p1f),
        248 => b(p1 != 0 && env.scene_playing(p1f)),
        550 => {
            if p1 == 0 {
                0.0
            } else {
                match env.scene_action_complete(p1f, p2 as u32) {
                    Some(x) => b(x),
                    None => return Err(Unsupported { func: 550, run_on: 0, form: 0 }),
                }
            }
        }
        289 => b(is_actor(s) && env.in_combat(s) && !(p1 != 0 && env.ignoring_combat(s))),
        560 => b(s != 0 && p1 != 0 && env.has_keyword(s, p1f)),
        629 | 630 => {
            if p1 != 0 && !text.is_empty() {
                env.vm_variable(p1f, text.as_str()).unwrap_or(0.0) as f64
            } else {
                0.0
            }
        }
        170 => env.day_of_week() as f64,
        // (r669) on the player, where it is a party (`party_places`): any member (before: the cell a place was last set for, the last
        // member to cross a cell or a 4096-unit square: leg 14's MQ303FarengarOdahviingScene phase 1 read the members inside
        // Dragonsreach while one stood on the porch)
        300 if s != 0 && s == env.player() && !env.party_places().is_empty() => b(env.party_places().iter().any(|p| p.1)),
        300 => b(s != 0 && env.in_interior(s)),
        310 => {
            let who = if is_ref(p2) { p2 as u32 } else { s };
            let party = if who != 0 && who == env.player() { env.party_places() } else { Vec::new() };
            let wss: Vec<FormId> = if party.is_empty() { vec![env.worldspace(who)] } else { party.iter().filter(|p| !p.1).map(|p| p.0).collect() };
            b(wss.iter().any(|&ws| match env.form_type(p1f) {
                Some(ftype::WRLD) => ws != 0 && ws == p1f,
                Some(ftype::FLST) => ws != 0 && env.list_contains(p1f, ws),
                _ => false,
            }))
        }
        325 => b(sol.package != 0 && env.within_package_location(sol.package, p1 as u8, s)),
        // IsRidingMount, on the player only (the generic ForceGreet 0003C1C4 reads it run on the player: no greet from the saddle)
        327 if s == 0x14 => match env.player_riding_mount() {
            Some(x) => b(x),
            None => return Err(Unsupported { func: 327, run_on: 0, form: 0 }),
        },
        358 => match env.player_moving_into_new_space() {
            Some(x) => b(x),
            None => return Err(Unsupported { func: 358, run_on: 0, form: 0 }),
        },
        359 => b(p1 != 0 && s != 0 && env.in_location(p1f, s)),
        // GetInCurrentLocAlias (0x1402EF580): the evaluating quest's location alias p1 (`TESQuest::FindAliasData`) holds
        // the subject (`BGSLocation::IsInLocation`); no quest, no subject or no fill: 0
        360 => {
            let loc = if sol.quest != 0 { env.alias_ref(sol.quest, p1f) } else { 0 };
            b(s != 0 && loc != 0 && env.in_location(loc, s))
        }
        362 => b(s != 0 && env.linked_ref_by(s, p1f) != 0),
        543 => b(p1 != 0 && env.quest_completed(p1f)),
        566 => b(sol.quest != 0 && s != 0 && env.alias_ref(sol.quest, p1f) == s),
        612 => {
            if sol.package == 0 {
                0.0
            } else {
                match env.package_input(sol.package, p1 as u8) {
                    Some(PackageValue::Int(i)) => i as f64,
                    Some(PackageValue::Float(f)) => f as f64,
                    Some(PackageValue::Bool(x)) => b(x),
                    _ => 0.0,
                }
            }
        }
        // the subject's link by the keyword IS the parameter: the engine compares the pointers, so none and none is 1
        650 => b(s != 0 && env.linked_ref_by(s, p2 as FormId) == p1f),
        639 => {
            // the distance parameter is an integer converted to float
            let d = p2 as f32;
            b(s != 0 && p1 != 0 && env.distance_sq(s, p1f) < d * d)
        }
        _ => return Ok(None),
    }))
}

/// Actor values the bribe reads: Morality (3) of the target, Speechcraft (0x11) of both.
const AV_MORALITY: u32 = 3;
const AV_SPEECHCRAFT: u32 = 0x11;
/// The gold piece (Skyrim.esm 0x0000000F).
pub const GOLD: FormId = 0x0F;
/// Skyrim.esm's GMSTs (the exe's defaults where it has none): fBribeMoralityMult 1.0 (exe), fBribeNPCLevelMult 0.1 (exe),
/// fBribeSpeechcraftMult 0.1 (esm; exe 0.03), fBribeCostCurve 1.4 (esm; exe 1.5), fBribeScale 0.5 (esm; exe 1.0).
const BRIBE_MORALITY_MULT: f32 = 1.0;
const BRIBE_NPC_LEVEL_MULT: f32 = 0.1;
const BRIBE_SPEECHCRAFT_MULT: f32 = 0.1;
const BRIBE_COST_CURVE: f32 = 1.4;
const BRIBE_SCALE: f32 = 0.5;

/// `FUN_1405EC150`: what the actor asks to be bribed, truncated to an integer. (The perk entry point 0x2E that can modify it is
/// not run: no perks are tracked.) `FUN_1405EC0F0` (GetBribeSuccess): the player's gold is at least that.
pub fn bribe_cost(actor: RefId, env: &dyn CondEnv) -> u32 {
    let pc = env.player();
    let (tl, pl) = (env.level(actor) as f32, env.player_level() as f32);
    let (ps, ts) = (env.actor_value(pc, AV_SPEECHCRAFT), env.actor_value(actor, AV_SPEECHCRAFT));
    let base = (tl * BRIBE_NPC_LEVEL_MULT + pl) - ((ps - ts) - 100.0) * BRIBE_SPEECHCRAFT_MULT;
    let morality = env.actor_value(actor, AV_MORALITY);
    let cost = crate::dmath::pow(base, BRIBE_COST_CURVE) * BRIBE_SCALE * (morality * BRIBE_MORALITY_MULT + 1.0);
    // cvttss2si then the low 32 bits: NaN and out-of-range come out as 0
    if cost.is_finite() && cost >= 0.0 && cost < 4.0e9 { cost as u32 } else { 0 }
}

/// fIntimidateSpeechcraftCurve 1.5 and fIntimidateConfidenceMult<Cowardly..Foolhardy> 0, 0.5, 1.0, 1.5, 100 (the exe's values;
/// Skyrim.esm overrides none).
const INTIMIDATE_CURVE: f32 = 1.5;
const INTIMIDATE_CONFIDENCE_MULT: [f32; 5] = [0.0, 0.5, 1.0, 1.5, 100.0];

/// `FUN_1405EC2C0` (GetIntimidateSuccess): the player's level scaled by the speech gap (a hundredth per point, no lower than
/// -1, raised to the curve) against the target's level scaled by its confidence. (The perk entry point 0x2B that can modify
/// the player's side is not run: no perks are tracked.)
fn intimidate_succeeds(actor: RefId, confidence: u8, env: &dyn CondEnv) -> bool {
    let pc = env.player();
    let gap = (env.actor_value(pc, AV_SPEECHCRAFT) - env.actor_value(actor, AV_SPEECHCRAFT)) * 0.01;
    let gap = if gap >= -1.0 { gap } else { -1.0 };
    let mine = crate::dmath::pow(gap + 1.0, INTIMIDATE_CURVE) * env.player_level() as f32;
    let mut theirs = env.level(actor) as f32;
    if let Some(m) = INTIMIDATE_CONFIDENCE_MULT.get(confidence as usize) {
        theirs *= m;
    }
    theirs <= mine
}

fn bribe_succeeds(actor: RefId, env: &dyn CondEnv) -> bool {
    // the player's gold as its game reports it (Actor::GetGoldAmount) when it does, else the inventory the server has
    let gold = match env.gold(env.player()) {
        Some(g) => g.max(0) as u32,
        None if env.has_inventory(env.player()) => env.item_count(env.player(), GOLD).max(0) as u32,
        None => 0,
    };
    bribe_cost(actor, env) <= gold
}

/// `TESCondition::IsTrue`: OR binds an item to the next one; the groups are ANDed; an AND stops at its first false
/// group and an OR group at its first true item (so later items, e.g. GetRandomPercent, are not evaluated).
/// The engine's "unresolved" flag (ConditionCheckParams +0x28) is cleared by every item and set by none of the
/// functions here, so the early exits always apply.
pub fn list_true(items: &[Item], sol: &Solution, env: &dyn CondEnv, rolls: &mut Rolls) -> Result<bool, Unsupported> {
    list_true_with(items, &mut |it| item_true(it, sol, env, rolls))
}

/// (r716) `list_true`'s combination (the engine's `TESCondition::IsTrue`) with each item judged by `item`: the region's runner judges
/// the items it decides as it runs (GetWithinPackageLocation, from where the actor and the Location's reference are now) with it.
pub fn list_true_with(items: &[Item], item: &mut dyn FnMut(&Item) -> Result<bool, Unsupported>) -> Result<bool, Unsupported> {
    // The engine's list: each run of OR items closes with the next item into one group; the groups are ANDed, in order, and a
    // false group ends the list. A function not served here is unknown (three-valued): a later false group still makes the list
    // false, as the engine's would be whatever the unknown was; only a result that hangs on an unknown is refused.
    let mut unknown: Option<Unsupported> = None;
    // the open group: true, false, or unknown (with the first function it could not serve)
    let mut group: Result<bool, Unsupported> = Ok(false);
    let mut open = false;
    for it in items {
        open = true;
        if group != Ok(true) {
            match item(it) {
                Ok(true) => group = Ok(true),
                Ok(false) => {}
                Err(u) => {
                    if group == Ok(false) {
                        group = Err(u);
                    }
                }
            }
        }
        if it.is_or() {
            continue;
        }
        match std::mem::replace(&mut group, Ok(false)) {
            Ok(false) => return Ok(false),
            Ok(true) => {}
            Err(u) => {
                unknown.get_or_insert(u);
            }
        }
        open = false;
    }
    // a trailing OR run closes the list as its own group
    if open {
        match group {
            Ok(false) => return Ok(false),
            Ok(true) => {}
            Err(u) => {
                unknown.get_or_insert(u);
            }
        }
    }
    match unknown {
        Some(u) => Err(u),
        None => Ok(true),
    }
}

/// `GetOffersServicesNow` (0x1402EC770 -> `FUN_1405F5130` -> `FUN_1405E2EC0`): the first of the actor's factions whose vendor hours
/// bracket the game hour (start < hour < end, both as floats), whose vendor conditions hold for the actor, and whose vendor
/// location holds a location the actor is in (`FUN_140452610` with the faction's radius); true when that faction has a vendor
/// chest (+0xC8). The engine caches the choice for a short time; this reads it fresh.
///
/// The location's type decides (`FUN_140452610`): 0 a reference within the radius (squared distance <= radius x radius, the radius
/// u32 squared as a u32), 1 the actor's parent cell is the value, 12 anywhere. Type 3 (the actor's editor location, vfunc +0x1E8)
/// and the others are not ported: a faction that reaches them makes the condition refused, not guessed; a faction without a
/// location (no PLVD) does not qualify.
fn offers_services(actor: RefId, env: &dyn CondEnv, rolls: &mut Rolls) -> Result<bool, Unsupported> {
    let hour = env.game_hour();
    for f in env.factions_of(actor) {
        let Some(v) = env.vendor(f) else { continue };
        if !((v.start as f32) < hour && hour < v.end as f32) {
            continue;
        }
        if !v.conds.is_empty() {
            let sol = Solution { subject: actor, target: actor, quest: 0, package: 0 };
            if !list_true(&v.conds, &sol, env, rolls)? {
                continue;
            }
        }
        let inside = match v.loc_type {
            -1 => continue,
            0 => {
                let r = v.radius.wrapping_mul(v.radius) as f32;
                v.loc_value != 0 && env.distance_sq(actor, v.loc_value) <= r
            }
            1 => env.cell(actor) == v.loc_value,
            12 => true,
            _ => return Err(Unsupported { func: 255, run_on: 0, form: 0 }),
        };
        if inside {
            return Ok(v.chest != 0);
        }
    }
    Ok(false)
}
