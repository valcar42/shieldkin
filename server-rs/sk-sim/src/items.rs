//! Items: the loose items of the world, the players' inventories and what they wear, as deterministic sim state. A player sends the
//! *intent* (Take this item, Equip that one); the server grants it, in the order it receives the intents, exactly once; every game
//! shows the result (docs/design/interaction-arbitration.md: the `take` class, "first grant wins", pessimistic and one-shot).
//!
//! - **Take.** A loose item is a `Kind::Prop` entity (its `form` the item's base form, its stack in `Items::stacks`, 1 if none). The
//!   first Take that reaches it (within reach, not disabled) removes the entity and puts the stack in the taker's bag; the others find it
//!   gone (`Why::NoSuchEntity`, "<name> got it" in their game). One of a kind, as the rule table's `take`/`quest` classes say; personal
//!   loot (a copy per character) is the host's choice of *whom to grant*, not this module's.
//! - **Inventory.** A bag per entity: base form -> count. It is the server's record; the games show it.
//! - **Equip.** Wearing a form from the bag; unwearing one worn. Idempotent (wearing what is worn changes nothing and says nothing). The
//!   slot conflicts (a second helmet replaces the first) need the armour slot masks, which the world export does not carry yet: not
//!   modelled, so two items of one slot can both be worn here. Said, not guessed.
//! - **Events.** `ItemAdded { entity, form, count, from }` (the script event OnItemAdded(akBaseItem, aiItemCount, akItemReference,
//!   akSourceContainer): `from` is the loose reference, 0 if none) and `Equipped { entity, form, on }` (OnObjectEquipped /
//!   OnObjectUnequipped). The host (sk-papyrus host.rs) sends them to the player's scripts.
//!
//! Not here: containers (a chest's contents and the `cont` lease), drops and trade (the economy's escrow), the engine's weight limit,
//! AddItem/RemoveItem from scripts (the host turns a script's AddItem into a server grant when it lands).
//! The input and event numbers (25 Take, 26 Equip; 18 ItemAdded, 19 Equipped; state section 8) are PROVISIONAL until the coordinator confirms them.

use crate::codec::{DecodeError, R, W};
use crate::state::EntityId;
use std::collections::{BTreeMap, BTreeSet};

#[derive(Clone, PartialEq, Debug, Default)]
pub struct Items {
    /// entity -> (base form -> count)
    pub bags: BTreeMap<EntityId, BTreeMap<u32, u32>>,
    /// entity -> the forms it wears
    pub worn: BTreeMap<EntityId, BTreeSet<u32>>,
    /// loose item entity -> stack size (absent: 1)
    pub stacks: BTreeMap<EntityId, u32>,
    /// door entity -> the base form of the key that unlocks it (the lock's key, ExtraLock: INTERACTION.md section 5, `lock.key`)
    pub keys: BTreeMap<EntityId, u32>,
}

impl Items {
    pub fn is_empty(&self) -> bool {
        self.bags.is_empty() && self.worn.is_empty() && self.stacks.is_empty() && self.keys.is_empty()
    }

    pub fn count(&self, e: EntityId, form: u32) -> u32 {
        self.bags.get(&e).and_then(|b| b.get(&form)).copied().unwrap_or(0)
    }

    pub fn wears(&self, e: EntityId, form: u32) -> bool {
        self.worn.get(&e).is_some_and(|w| w.contains(&form))
    }

    pub fn add(&mut self, e: EntityId, form: u32, n: u32) {
        *self.bags.entry(e).or_default().entry(form).or_insert(0) += n;
    }

    /// A body leaves the world: its bag and what it wears go with it (a leaver's items are the host's to keep: the economy).
    pub fn forget(&mut self, e: EntityId) {
        self.bags.remove(&e);
        self.worn.remove(&e);
        self.stacks.remove(&e);
    }

    pub fn encode(&self, w: &mut W) {
        w.u32(self.bags.len() as u32);
        for (e, b) in &self.bags {
            w.u32(*e);
            w.u32(b.len() as u32);
            for (f, n) in b {
                w.u32(*f);
                w.u32(*n);
            }
        }
        w.u32(self.worn.len() as u32);
        for (e, s) in &self.worn {
            w.u32(*e);
            w.u32(s.len() as u32);
            for f in s {
                w.u32(*f);
            }
        }
        w.u32(self.stacks.len() as u32);
        for (e, n) in &self.stacks {
            w.u32(*e);
            w.u32(*n);
        }
        w.u32(self.keys.len() as u32);
        for (e, k) in &self.keys {
            w.u32(*e);
            w.u32(*k);
        }
    }

    pub fn decode(r: &mut R) -> Result<Items, DecodeError> {
        let mut i = Items::default();
        for _ in 0..r.u32()? {
            let e = r.u32()?;
            let mut b = BTreeMap::new();
            for _ in 0..r.u32()? {
                b.insert(r.u32()?, r.u32()?);
            }
            i.bags.insert(e, b);
        }
        for _ in 0..r.u32()? {
            let e = r.u32()?;
            let mut s = BTreeSet::new();
            for _ in 0..r.u32()? {
                s.insert(r.u32()?);
            }
            i.worn.insert(e, s);
        }
        for _ in 0..r.u32()? {
            i.stacks.insert(r.u32()?, r.u32()?);
        }
        for _ in 0..r.u32()? {
            i.keys.insert(r.u32()?, r.u32()?);
        }
        Ok(i)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bags_count_and_round_trip() {
        let mut i = Items::default();
        i.add(7, 0xF, 2);
        i.add(7, 0xF, 3);
        i.worn.entry(7).or_default().insert(0xF);
        i.stacks.insert(99, 12);
        assert_eq!(i.count(7, 0xF), 5);
        assert!(i.wears(7, 0xF) && !i.wears(7, 0x10));
        let mut w = W::default();
        i.encode(&mut w);
        assert_eq!(Items::decode(&mut R::new(&w.b)).unwrap(), i);
        i.forget(7);
        assert_eq!(i.count(7, 0xF), 0);
    }
}
