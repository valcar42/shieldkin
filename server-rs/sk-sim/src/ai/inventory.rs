//! CombatInventory: which of its usable items (weapons, spells, shouts, staves, ...) a combatant picks to equip,
//! decompiled from SkyrimVR.exe 1.4.15 (docs/re/AI.md 13.3): the update `0x1407A43F0` (SE 43666) with its sorted
//! per-category queues (SE 43694, SE 43742), the range test, the resource budgets (SE 43675, SE 43681) and the equip
//! set (SE 43611).
//!
//! Each item copy is one `Item` (a spell for "either hand" is registered once per hand, SE 43650, each copy with that
//! hand's slot bit). The inventory keeps per-category lists (index = item vfunc +0x58; weapons and magic are 0), each
//! sorted by `list_order` (SE 43676). An update fills two equip sets the same way, differing in the score used, the
//! resource multiplier and the minimum-range threshold (`SetParams`).

/// fCombatInventoryEquipmentMinScoreMult (exe; Skyrim.esm does not override it).
pub const EQUIPMENT_MIN_SCORE_MULT: f32 = 0.1;
/// fCombatInventoryEquippedScoreBonus.
pub const EQUIPPED_SCORE_BONUS: f32 = 0.1;
/// fCombatMaximumRange: a set's ranges start here.
pub const MAXIMUM_RANGE: f32 = 4096.0;
/// fCombatInventoryResourceRegenTime, fCombatInventoryResourceDesiredRequiredMult (set 1), ...CurrentRequiredMult (set 2).
pub const RESOURCE_REGEN_TIME: f32 = 3.0;
pub const RESOURCE_DESIRED_MULT: f32 = 2.0;
pub const RESOURCE_CURRENT_MULT: f32 = 1.0;
/// fCombatInventoryMaxRangeEquippedBonus 384, fCombatInventoryMinRangeUnequippedBonus 256,
/// fCombatInventoryMaxRangeScoreMult 0.1, fCombatInventoryMinRangeScoreMult 0.1.
pub const MAX_RANGE_EQUIPPED_BONUS: f32 = 384.0;
pub const MIN_RANGE_UNEQUIPPED_BONUS: f32 = 256.0;
pub const MAX_RANGE_SCORE_MULT: f32 = 0.1;
pub const MIN_RANGE_SCORE_MULT: f32 = 0.1;
/// fCombatInventoryRangedScoreMult 2 above fCombatRangedDistance 1024 (SE 43866).
pub const RANGED_SCORE_MULT: f32 = 2.0;
pub const RANGED_DISTANCE: f32 = 1024.0;
/// fCombatInventoryOptimalRangePercent.
pub const OPTIMAL_RANGE_PERCENT: f32 = 0.75;

/// The categories in the order the update visits them (0x141EB16F8, 8 entries) and whether the category may equip
/// more than one item at that step (0x141EB1718): category 0 (weapons and magic) twice, the second time for the
/// other hand.
pub const ORDER: [(usize, bool); 8] = [(1, false), (2, false), (4, false), (0, false), (3, false), (5, false), (0, true), (6, true)];
pub const CATEGORIES: usize = 7;

/// One item copy (`CombatInventoryItem`).
#[derive(Clone, Debug, PartialEq)]
pub struct Item {
    /// The item form (+0x10) and its slot form (+0x20), for the list order and the copy counts.
    pub form: u32,
    pub slot_form: u32,
    /// +0x18: its score (a magic item: its effects' summed score x `magic_score_mult`).
    pub score: f32,
    /// vfunc +0x58: its category list (0 for weapons and magic).
    pub category: usize,
    /// +0x28: the slot bits it occupies (1 << the slot's index in the inventory's slot list, SE 43644).
    pub slots: u32,
    /// +0x30 / +0x34: its minimum and maximum range (a magic item's; max <= 0 = unlimited).
    pub min_range: f32,
    pub max_range: f32,
    /// vfunc +0x78: the caster's CheckShouldEquip (the item's own rules; for spells the casters' checks, ai/magic.rs).
    pub should_equip: bool,
    /// vfunc +0x80: the resource it needs (actor value, amount), e.g. a spell's magicka cost.
    pub cost: Option<(u32, f32)>,
    /// SE 43671 (`usable`).
    pub usable: bool,
    /// In the inventory's equipped list (+0x178).
    pub equipped: bool,
}

impl Item {
    /// vfunc +0x38 (SE 43861): min + (max - min) x fCombatInventoryOptimalRangePercent.
    pub fn optimal_range(&self) -> f32 {
        (self.max_range - self.min_range) * OPTIMAL_RANGE_PERCENT + self.min_range
    }
}

/// SE 43866: a magic item's score multiplier: the combat style's magic (type 4), shout (5) or staff (6) score mult
/// (CSTY general data +0x10 / +0x18 / +0x20), times fCombatInventoryRangedScoreMult when its maximum range is beyond
/// fCombatRangedDistance.
pub fn magic_score_mult(style_mult: f32, max_range: f32) -> f32 {
    if RANGED_DISTANCE < max_range {
        style_mult * RANGED_SCORE_MULT
    } else {
        style_mult
    }
}

/// SE 43665: a magic item joins the inventory only if it has no cost, no cost actor value, or the cost is within the
/// actor's permanent value of it (ActorValueOwner vfunc +0x10).
pub fn magic_item_allowed(cost: f32, cost_av: Option<u32>, permanent: f32) -> bool {
    match cost_av {
        None => true,
        Some(av) => cost <= 0.0 || av == 0x40 || av == 0x52 || cost <= permanent,
    }
}

/// SE 43676 (the sorted insert of SE 43650 puts an item after the one it compares 1 against): higher score first; equal
/// scores: the higher form id first; the same form: the higher slot form id first.
pub fn list_order(a: &Item, b: &Item) -> std::cmp::Ordering {
    use std::cmp::Ordering::*;
    if a.score < b.score {
        return Greater;
    }
    if b.score < a.score {
        return Less;
    }
    if a.form == b.form {
        if a.slot_form < b.slot_form {
            Greater
        } else {
            Less
        }
    } else if a.form < b.form {
        Greater
    } else {
        Less
    }
}

/// What the inventory knows for SE 43671 and SE 43633 (CombatInventory +0x1A8.. as the update sets them).
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Ranges {
    /// +0x1A8 (SE 46015 of attacker and target: the combined radii).
    pub radii: f32,
    /// +0x1AC (SE 46016).
    pub reach: f32,
    /// +0x1B0 / +0x1B4 (SE 49759).
    pub desired_max: f32,
    pub desired_min: f32,
    /// +0x1C0: max(SE 49758(attacker), reach).
    pub required: f32,
    /// +0x190: categories (bit = item vfunc +0x48) not allowed.
    pub disallowed: u32,
}

/// SE 43671 for an item of kind `kind` (vfunc +0x48).
pub fn usable(r: &Ranges, kind: u32, it: &Item) -> bool {
    if r.disallowed != 0 && r.disallowed & (1 << (kind & 31)) != 0 {
        return false;
    }
    let opt = it.optimal_range() + r.radii;
    if r.radii < opt && opt <= r.required {
        let far = (it.max_range + r.radii).min(r.reach);
        return r.required <= far;
    }
    true
}

/// The equipped bonus both scores add: EquippedScoreBonus for an equipped item, or for every item when nothing is
/// equipped.
fn bonus(it: &Item, any_equipped: bool) -> f32 {
    if !any_equipped || it.equipped {
        EQUIPPED_SCORE_BONUS
    } else {
        0.0
    }
}

/// SE 43632 (set 1's queue key before the position term): -1 for an unusable or worthless item.
pub fn plain_score(it: &Item, any_equipped: bool) -> f32 {
    if it.score <= 0.0 || !it.usable {
        return -1.0;
    }
    it.score + bonus(it, any_equipped)
}

/// SE 43633 (set 2's key): the score scaled down when the item's maximum range (+ radii, + MaxRangeEquippedBonus if
/// equipped) falls short of the desired maximum, or its minimum range (+ radii, + MinRangeUnequippedBonus if not
/// equipped) is beyond the desired minimum; plus the equipped bonus.
pub fn range_score(it: &Item, any_equipped: bool, r: &Ranges) -> f32 {
    if it.score <= 0.0 || !it.usable {
        return -1.0;
    }
    let eq = !any_equipped || it.equipped;
    let mut s = it.score;
    let maxr = (if it.max_range <= 0.0 { f32::MAX } else { it.max_range }) + r.radii;
    if r.desired_max <= (if eq { MAX_RANGE_EQUIPPED_BONUS } else { 0.0 }) + maxr {
        if 0.0 < it.min_range {
            let minr = (if eq { 0.0 } else { MIN_RANGE_UNEQUIPPED_BONUS }) + r.radii + it.min_range;
            if r.desired_min < minr {
                s *= MIN_RANGE_SCORE_MULT;
            }
        }
    } else {
        s *= MAX_RANGE_SCORE_MULT * maxr / r.desired_max;
    }
    s + if eq { EQUIPPED_SCORE_BONUS } else { 0.0 }
}

/// A sorted queue (SE 43742): key = score - position x 0.0001, inserted by binary search before equal keys, taken
/// from the end (the highest key).
#[derive(Clone, Debug, Default)]
pub struct Queue {
    entries: Vec<(f32, usize)>,
}

impl Queue {
    pub fn push(&mut self, item: usize, position: u32, score: f32) {
        let key = score - position as f32 * 0.0001;
        let (mut lo, mut hi) = (0i32, self.entries.len() as i32 - 1);
        while lo <= hi {
            let mid = ((hi - lo) >> 1) + lo;
            if self.entries[mid as usize].0 < key {
                lo = mid + 1;
            } else {
                hi = mid - 1;
            }
        }
        self.entries.insert(lo as usize, (key, item));
    }
    pub fn pop(&mut self) -> Option<usize> {
        self.entries.pop().map(|e| e.1)
    }
}

/// A resource budget (SE 43681): the actor value, its value at the update (max and what is left) and its regeneration
/// per second (`Character::sub_140620A10`, SE 37515).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Budget {
    pub av: u32,
    pub max: f32,
    pub available: f32,
    pub regen: f32,
}

/// SE 37515 for magicka (0x19) or stamina (0x1A): rate AV (MagickaRate 0x1C / StaminaRate 0x1D) % of the permanent
/// value, x fCombatMagickaRegenRateMult (0.33 Skyrim.esm; exe 0.75) / fCombatStaminaRegenRateMult (0.75) in combat, x the
/// rate-mult AV (0x9C / 0x9D) %. (Health's branch, with bleedout and the essential bonus, is not ported.)
pub fn regen(rate_av: f32, permanent: f32, in_combat: bool, combat_mult: f32, rate_mult_av: f32) -> f32 {
    let mut r = 0.0;
    if 0.0 < rate_av * 0.01 {
        r = permanent * rate_av * 0.01;
    }
    if 0.0 < r {
        if in_combat {
            r *= combat_mult;
        }
        r = r * rate_mult_av * 0.01;
    }
    r
}

/// One equip set (CombatInventory +0x118 / +0x148): the chosen items, their slots, the summed score of the main ones,
/// the smallest maximum range and the smallest optimal range among them, and the minimum-range threshold.
#[derive(Clone, Debug, PartialEq)]
pub struct EquipSet {
    pub items: Vec<usize>,
    pub slots: u32,
    pub score: f32,
    pub min_max_range: f32,
    pub min_optimal_range: f32,
    pub threshold: f32,
}

impl EquipSet {
    pub fn new(threshold: f32) -> EquipSet {
        EquipSet { items: Vec::new(), slots: 0, score: 0.0, min_max_range: MAXIMUM_RANGE, min_optimal_range: MAXIMUM_RANGE, threshold }
    }

    /// SE 43611.
    pub fn add(&mut self, idx: usize, it: &Item) -> bool {
        if it.slots & self.slots != 0 {
            return false;
        }
        self.slots |= it.slots;
        self.items.push(idx);
        if it.category == 0 && EQUIPMENT_MIN_SCORE_MULT * self.score < it.score {
            let r = it.max_range;
            if self.threshold <= r {
                self.score += it.score;
                if 0.0 < r {
                    self.min_max_range = self.min_max_range.min(r);
                    self.min_optimal_range = self.min_optimal_range.min(it.optimal_range());
                }
            }
        }
        true
    }

    /// The update's range test: unlimited, or nothing chosen yet, or it reaches the set's smallest optimal range, or
    /// (a main item) it reaches the threshold and scores at least EquipmentMinScoreMult of the set.
    fn range_ok(&self, it: &Item) -> bool {
        let v = it.max_range;
        v <= 0.0 || self.score <= 0.0 || self.min_optimal_range <= v || (self.threshold <= v && it.category == 0 && EQUIPMENT_MIN_SCORE_MULT * self.score <= it.score)
    }
}

/// How a set is filled.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct SetParams {
    /// fCombatInventoryResourceDesiredRequiredMult (set 1) or ...CurrentRequiredMult (set 2).
    pub required_mult: f32,
    pub regen_time: f32,
    /// Set 1: 0. Set 2: SE 46072(target, attacker) + fmodifiedTargetAttackRange 512, or 0 when that is beyond SE 49759's
    /// first range.
    pub threshold: f32,
}

/// Fill one set (SE 43666's three passes): `queues[c]` are the category queues (`Queue::push` of each usable item
/// with its key), `counts` how many copies of a form are left (absent = unlimited; SE 43728 takes one per equip),
/// `budgets` the resources (created on first use with `new_budget`).
pub fn fill_set(items: &[Item], queues: &mut [Queue; CATEGORIES], p: &SetParams, counts: &mut std::collections::BTreeMap<u32, i32>, budgets: &mut Vec<Budget>, new_budget: &dyn Fn(u32) -> Budget) -> EquipSet {
    let mut set = EquipSet::new(p.threshold);
    let mut deferred: Vec<usize> = Vec::new();
    let mut short: Vec<usize> = Vec::new();
    let allowed = |counts: &std::collections::BTreeMap<u32, i32>, it: &Item| counts.get(&it.form).copied().unwrap_or(-1) != 0;
    // Spend the item's resource: false when it must wait (left over <= cost x mult and regen time x regen <= cost).
    let spend = |budgets: &mut Vec<Budget>, it: &Item, mult: f32| -> bool {
        let Some((av, cost)) = it.cost else { return true };
        let b = match budgets.iter().position(|b| b.av == av) {
            Some(k) => &mut budgets[k],
            None => {
                budgets.push(new_budget(av));
                budgets.last_mut().unwrap()
            }
        };
        if b.available <= cost * mult && p.regen_time * b.regen <= cost {
            return false;
        }
        b.available -= cost;
        true
    };
    let take = |counts: &mut std::collections::BTreeMap<u32, i32>, it: &Item| {
        if let Some(c) = counts.get_mut(&it.form) {
            *c -= 1;
        }
    };
    for &(cat, multi) in ORDER.iter() {
        while let Some(i) = queues[cat].pop() {
            let it = &items[i];
            if it.slots & set.slots != 0 || !allowed(counts, it) {
                continue;
            }
            if !set.range_ok(it) {
                deferred.push(i);
                continue;
            }
            if !it.should_equip {
                continue;
            }
            if !spend(budgets, it, p.required_mult) {
                short.push(i);
                continue;
            }
            set.add(i, it);
            take(counts, it);
            if !multi {
                break;
            }
        }
    }
    for i in deferred {
        let it = &items[i];
        if it.slots & set.slots != 0 || !allowed(counts, it) || !it.should_equip {
            continue;
        }
        if !spend(budgets, it, p.required_mult) {
            short.push(i);
            continue;
        }
        set.add(i, it);
        take(counts, it);
    }
    for i in short {
        let it = &items[i];
        if it.slots & set.slots != 0 || !allowed(counts, it) {
            continue;
        }
        if let Some((av, cost)) = it.cost {
            if !budgets.iter().any(|b| b.av == av) {
                budgets.push(new_budget(av));
            }
            let b = budgets.iter_mut().find(|b| b.av == av).unwrap();
            if b.available != b.max {
                continue;
            }
            b.available -= cost;
        }
        set.add(i, it);
        take(counts, it);
    }
    set
}
