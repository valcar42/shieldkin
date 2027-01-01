//! (r970, 12-23, `SK_SERVER_GATES`) The gates of the server's own regions that are no doors: portcullises and raising bridges (two-state
//! activators, worked by a lever or a script) and whatever a script disabled. regiondoors.rs has the doors.
//!
//! The regions' collision is the bank's: every reference as its model's bind pose has it (a portcullis down, a bridge lowered), with what is
//! off when the game starts left out. A server-run character therefore stopped at a gate the story had raised, or at one it had taken away
//! (Helgen Keep's MQ101KeepGate2 000B35AF after 268's pull, its end gate 000AF671 which MQ101 10 disables), and walked over a bridge that
//! was still up. The fights' arenas and the created foes' sight had the answer already (createdfoes.rs `held_open`, r489): the regions take
//! the same one, so there is one reading of "does it stand in the way".
//!
//! **Who works a gate** is not decided here: the story's own activation (storyact.rs: a stage's lever, a script's Activate on the server's
//! VM, a player's use) flips it and the `act2` fact tells every game. This is only the server's characters' side of that fact.
//! **Not covered:** a spider's web has its collision on a layer sk-sim builds for nothing (DEBRIS_LARGE), so a whole one stops nobody; a reference that starts disabled and is enabled later has no collision in the bank's start phase, so it stops nobody.
use crate::simhost::Region;
use sk_sim::cellbank::CellData;

pub use crate::papyrus::host::OPEN_HOLDS_NOTHING_BASES;

static ON: std::sync::atomic::AtomicU8 = std::sync::atomic::AtomicU8::new(0);

/// `SK_SERVER_GATES` (default on; 0: a region's gates stand as the bank has them, and a gate placed open blocks the arenas, as before).
pub fn server_gates_on() -> bool {
    match ON.load(std::sync::atomic::Ordering::Relaxed) {
        1 => false,
        2 => true,
        // (r970, 12-23) default on; `0`: server-run characters stop at a gate the story has raised or taken away
        _ => std::env::var("SK_SERVER_GATES").map_or(true, |v| v != "0"),
    }
}

/// (tests) force `server_gates_on` (None: the environment's).
pub fn set_server_gates(v: Option<bool>) {
    ON.store(match v { None => 0, Some(false) => 1, Some(true) => 2 }, std::sync::atomic::Ordering::Relaxed);
}

/// The placed references of `cells` with collision, ascending, once each.
pub fn placed_in<'a>(cells: impl IntoIterator<Item = &'a CellData>) -> Vec<u32> {
    let mut v: Vec<u32> = cells.into_iter().flat_map(|c| c.placed.iter().filter(|p| p.model.is_some() || p.prim.is_some()).map(|p| p.form)).collect();
    v.sort_unstable();
    v.dedup();
    v
}

/// `placed_in` of an interior's cell in the bank (none: no bank, or no such cell).
pub fn interior_placed(cell: u32) -> Vec<u32> {
    let bank = sk_sim::cellbank::find_bank().and_then(|dir| std::fs::read(sk_sim::cellbank::Bank::path_of(&dir, &sk_sim::cellbank::CellKey::interior(cell))).ok());
    bank.and_then(|b| CellData::decode(&b).ok()).map_or(Vec::new(), |c| placed_in([&c]))
}

/// A Hall of Stories door that is solved: its keyhole (the subject of the server's `solved` fact) sinks with every part of the door, all
/// placed at the keyhole's own place (Bleak Falls Sanctum: 0004E2B8..BC at (128, -320, -256)); the room's own pieces at that place are statics and stay. Of `placed`, those parts.
pub fn sunk_doors(m: &crate::papyrus::model::Model, placed: &[u32], solved: &[(u32, i32)]) -> Vec<(u32, bool)> {
    if !server_gates_on() {
        return Vec::new();
    }
    let holes: Vec<_> = solved.iter().filter(|s| s.1 != 0).filter_map(|s| m.world.refs.get(&s.0)).filter(|r| m.world.scripts.get(&r.base).is_some_and(|v| v.iter().any(|x| x.eq_ignore_ascii_case("HallofStoriesKeyholeScript")))).collect();
    if holes.is_empty() {
        return Vec::new();
    }
    placed.iter().copied().filter(|f| m.world.refs.get(f).is_some_and(|r| m.world.types.get(&r.base).is_some_and(|t| t == "ACTI") && holes.iter().any(|h| h.cell == r.cell && (0..3).all(|i| (h.pos[i] - r.pos[i]).abs() < 2.0)))).map(|f| (f, true)).collect()
}

/// A region's gates: what its collision holds, and what stands out of the way of it now.
#[derive(Default)]
pub struct Gates {
    placed: Vec<u32>,
    held: Vec<(u32, bool)>,
}

impl Region {
    /// The region's collision holds these references now (its cells came or went).
    pub fn seat_gates(&mut self, placed: Vec<u32>) {
        if server_gates_on() {
            self.gates.placed = placed;
        }
    }

    /// The story's word on them (`held_open`: createdfoes.rs), once a second and after each rebuild of the collision. Returns what changed.
    pub fn hand_gates(&mut self, held_open: &dyn Fn(&[u32]) -> Vec<(u32, bool)>) -> Option<String> {
        if !server_gates_on() || self.gates.placed.is_empty() {
            return None;
        }
        let held = held_open(&self.gates.placed);
        if held == self.gates.held {
            return None;
        }
        self.gates.held = held;
        self.apply_gates();
        let h = &self.gates.held;
        Some(format!("regions: {:08X}: {} references stand out of the way of the server's characters: {:X?}", self.cell, h.len(), h.iter().take(8).map(|x| x.0).collect::<Vec<_>>()))
    }

    /// The region's collision is a new one (`set_world`): what stood out of the way still does.
    pub(crate) fn apply_gates(&mut self) {
        if server_gates_on() {
            self.world.set_held_open(&self.gates.held);
        }
    }
}

#[cfg(test)]
mod tests {
    /// Each base of the list is placed somewhere in the bank with one of the verified models, and no model but those.
    #[test]
    fn every_listed_base_has_a_verified_model() {
        let Some(dir) = sk_sim::cellbank::find_bank() else { return };
        let Some(wt) = crate::simhost::find_catalog("world.txt").and_then(|p| std::fs::read_to_string(p).ok()) else { return };
        // two cells with a placed one of each base would do; the Act 1 ones are read here: Helgen's keep and Bleak Falls Barrow
        let mut base = std::collections::BTreeMap::new();
        for l in wt.lines().filter(|l| l.starts_with("R ")) {
            let mut w = l.split_whitespace().skip(1).map(|x| u32::from_str_radix(x, 16).unwrap_or(0));
            if let (Some(r), Some(b), Some(c)) = (w.next(), w.next(), w.next()) {
                if [0x5DE24, 0x371DE, 0x1527F].contains(&c) {
                    base.insert(r, b);
                }
            }
        }
        // (the list is the sim game's, a module of its own binary: read from its source)
        let src = include_str!("simgame/world.rs");
        let verified: Vec<&str> = src.split_once("OPEN_HOLDS_NOTHING: [&str; 5] = [").expect("the list").1.split(']').next().unwrap().split('"').filter(|s| s.ends_with(".nif")).collect();
        assert_eq!(verified.len(), 5);
        let mut seen = std::collections::BTreeSet::new();
        for cell in [0x5DE24, 0x371DE, 0x1527F] {
            let Ok(b) = std::fs::read(sk_sim::cellbank::Bank::path_of(&dir, &sk_sim::cellbank::CellKey::interior(cell))) else { continue };
            let c = sk_sim::cellbank::CellData::decode(&b).expect("the bank's cell");
            for p in &c.placed {
                let Some(m) = p.model.and_then(|i| c.models.get(i as usize)) else { continue };
                let (listed, verified) = (base.get(&p.form).is_some_and(|b| super::OPEN_HOLDS_NOTHING_BASES.contains(b)), verified.contains(&m.key.as_str()));
                assert_eq!(listed, verified, "{:08X} base {:08X?} model {}", p.form, base.get(&p.form), m.key);
                if listed {
                    seen.insert(base[&p.form]);
                }
            }
        }
        println!("bases seen: {seen:X?}");
        assert!(seen.len() >= 5, "{seen:X?}");
    }
}
