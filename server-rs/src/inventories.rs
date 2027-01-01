//! (mq-run round 252) Starting inventories: what a container or an actor holds when it first loads, from the game's data
//! (server-rs/data/inventories.txt, tools/re/inventory_export.py: the CNTO entries of every CONT and NPC_ record, an NPC_'s default
//! outfit and death item, its template when it uses the template's inventory, and the quest aliases' items).
//!
//! A placed reference's starting inventory is its base record's; a quest alias's items are added to the reference that fills it
//! (MQ101's Alias_BarracksRoomSoldier01, alias 173: the keep door key 000B5178). A leveled item list stays a reference (`L` lines):
//! OPEN, the server does not roll a container's leveled entries yet (sk-sim combat/loadout.rs `expand` is the rule the fights use;
//! the story has no loadout catalogue), so a take of an item a leveled entry could give is the game's roll, said in the log.
//! The outfit and the death item are kept, not yet in what a body gives (OPEN, the same reason).
//!
//! The switch `SK_INVENTORIES` (default on; 0: the server keeps no inventories and a container take of an item it did not create
//! runs nothing on the server, as before this round).

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::sync::OnceLock;

pub const DATA: &str = include_str!("../data/inventories.txt");

pub fn on() -> bool {
    std::env::var("SK_INVENTORIES").map_or(true, |v| v != "0")
}

#[derive(Debug, Clone, Default, PartialEq)]
pub struct Inv {
    pub items: Vec<(u32, i32)>,
    pub outfit: Option<u32>,
    pub death: Option<u32>,
    /// the template whose inventory this NPC_ uses ("Use Inventory")
    pub template: Option<u32>,
}

#[derive(Debug, Default)]
pub struct Inventories {
    pub bases: HashMap<u32, Inv>,
    pub aliases: BTreeMap<(u32, i32), Vec<(u32, i32)>>,
    pub leveled: BTreeSet<u32>,
}

fn hex(s: &str) -> Option<u32> {
    u32::from_str_radix(s, 16).ok()
}

fn items(s: &str) -> Vec<(u32, i32)> {
    s.split(',').filter_map(|w| w.split_once(':')).filter_map(|(f, n)| Some((hex(f)?, n.parse().ok()?))).collect()
}

impl Inventories {
    pub fn parse(text: &str) -> Inventories {
        let mut inv = Inventories::default();
        for l in text.lines().filter(|l| !l.starts_with('#')) {
            let t: Vec<&str> = l.split_whitespace().collect();
            match t.as_slice() {
                ["L", f, ..] => {
                    inv.leveled.extend(hex(f));
                }
                ["A", q, a, list, ..] => {
                    if let (Some(q), Ok(a)) = (hex(q), a.parse()) {
                        inv.aliases.insert((q, a), items(list));
                    }
                }
                [k @ ("C" | "N"), b, list, rest @ ..] => {
                    let Some(b) = hex(b) else { continue };
                    let mut e = Inv { items: items(list), ..Default::default() };
                    for kv in rest {
                        let v = kv.get(2..).and_then(hex);
                        match &kv[..kv.len().min(2)] {
                            "o=" => e.outfit = v,
                            "d=" => e.death = v,
                            "t=" if *k == "N" => e.template = v,
                            _ => {}
                        }
                    }
                    inv.bases.insert(b, e);
                }
                _ => {}
            }
        }
        inv
    }

    /// The committed data, parsed once.
    pub fn global() -> &'static Inventories {
        static G: OnceLock<Inventories> = OnceLock::new();
        G.get_or_init(|| Inventories::parse(DATA))
    }

    /// A base record's starting items (an NPC_ that uses its template's inventory: the template's, followed up to 8 deep).
    pub fn of_base(&self, base: u32) -> Vec<(u32, i32)> {
        let mut b = base;
        for _ in 0..8 {
            match self.bases.get(&b) {
                Some(Inv { template: Some(t), .. }) => b = *t,
                Some(e) => return e.items.clone(),
                None => return Vec::new(),
            }
        }
        Vec::new()
    }

    pub fn alias_items(&self, quest: u32, alias: i32) -> &[(u32, i32)] {
        self.aliases.get(&(quest, alias)).map_or(&[], |v| v.as_slice())
    }

    /// Whether a quest alias's items name `item` (a quest's own item: the party carries it together, questitems.rs).
    pub fn is_alias_item(&self, item: u32) -> bool {
        self.aliases.values().any(|v| v.iter().any(|e| e.0 == item))
    }

    /// The base records whose starting items hold `item` directly.
    pub fn bases_holding(&self, item: u32) -> Vec<u32> {
        // order-insensitive: sorted on the next line
        let mut v: Vec<u32> = self.bases.iter().filter(|(_, e)| e.items.iter().any(|x| x.0 == item && x.1 > 0)).map(|(&b, _)| b).collect();
        v.sort_unstable();
        v
    }
}

/// What a holder gives for a take of `item`, given its starting items and what was already taken out of it.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Take {
    /// the data holds it and some is left: the server's take
    Held,
    /// not in the data's direct items, but a leveled entry could have given it: the game's roll (OPEN)
    Leveled,
    /// none there, or all of it already taken
    Gone,
}

pub fn judge(start: &[(u32, i32)], leveled: &BTreeSet<u32>, taken: i32, item: u32) -> Take {
    let have: i32 = start.iter().filter(|e| e.0 == item).map(|e| e.1.max(0)).sum();
    if have > 0 {
        return if taken < have { Take::Held } else { Take::Gone };
    }
    if start.iter().any(|e| leveled.contains(&e.0)) {
        Take::Leveled
    } else {
        Take::Gone
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn round252_the_committed_data_holds_the_keep_door_key() {
        let inv = Inventories::global();
        assert!(inv.bases.len() > 5000, "{}", inv.bases.len());
        // the keep's container 000B622E's base, and MQ101's Alias_BarracksRoomSoldier01
        assert!(inv.of_base(0xB622D).contains(&(0xB5178, 1)));
        assert_eq!(inv.alias_items(0x3372B, 173), &[(0xB5178, 1)]);
        assert!(inv.is_alias_item(0xB5178));
        assert!(inv.bases_holding(0xB5178).contains(&0xB622D));
    }

    #[test]
    fn round252_parse_template_and_leveled() {
        let inv = Inventories::parse("# x\nC 00000100 00000200:2,00000300:1\nN 00000400 - t=00000500\nN 00000500 00000600:1 o=00000700\nL 00000300\n");
        assert_eq!(inv.of_base(0x400), vec![(0x600, 1)]);
        assert_eq!(inv.bases[&0x500].outfit, Some(0x700));
        let s = inv.of_base(0x100);
        assert_eq!(judge(&s, &inv.leveled, 0, 0x200), Take::Held);
        assert_eq!(judge(&s, &inv.leveled, 2, 0x200), Take::Gone);
        assert_eq!(judge(&s, &inv.leveled, 0, 0x999), Take::Leveled);
        assert_eq!(judge(&[(0x200, 1)], &inv.leveled, 0, 0x999), Take::Gone);
    }
}
