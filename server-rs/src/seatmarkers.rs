//! (r1032, 25 Dec 2026) Which MARKER of a furniture an actor sits on: the server's word, one actor a marker (`SK_SEAT_MARKERS`).
//!
//! The engine's rule, decompiled (docs/re/FURNITURE.md 6): `FUN_1402BB3C0`, reached by the Sit / Sleep procedures' free-marker test
//! (0x1402B7080) and pick-and-reserve (0x1402B7230). Over the markers 0..24 whose bit is set in the base's MNAM, in order, stop at the first
//! that this actor holds or has reserved, or that is free and whose marker keyword (the FURN's `ENAM` <index> `FNMK` <keyword>) the actor
//! has; else the lowest free one with no marker keyword; else none (the procedure has no seat: the actor stands).
//!
//! `pick` is that rule. `Book` keeps who has which marker of each furniture. The story owns it (story.rs `seat_word`, r1028's one funnel of
//! the server's seats); main.rs writes it to the ledger as the fact `seatmk`, beside `furn`. No game picks a marker for a server's NPC.
use std::collections::{BTreeMap, BTreeSet};

/// The ledger's class: subject the actor, value `encode`d, 0 none. The server's word only.
pub const CLASS: &str = "seatmk";
/// The caps word: this server tells every seat's marker, so a game waits for the word and never picks one.
pub const CAP: &str = "seat_markers";

/// (r1032, 12-25) `SK_SEAT_MARKERS` (default on; 0: off): a furniture seats an actor on each of its markers. Off: one furniture, one actor
/// (r651), no marker told, and each game's engine picks one, as before.
pub fn on() -> bool {
    std::env::var("SK_SEAT_MARKERS").map_or(true, |v| v.trim() != "0") // (r1032, 12-25)
}

/// The fact's value: the furniture's reference (its low 24 bits) and the marker, together, so a game never puts one seat's marker on another.
pub fn encode(furniture: u32, marker: u8) -> i32 {
    (((furniture & 0x00FF_FFFF) << 5) | (marker as u32 & 0x1F)) as i32
}

/// The marker `value` names on `furniture`; None: another furniture's word, or none.
pub fn decode(value: i32, furniture: u32) -> Option<u8> {
    (value > 0 && (value as u32) >> 5 == furniture & 0x00FF_FFFF).then_some((value & 0x1F) as u8)
}

/// Each FURN base's enabled markers (MNAM bits 0..24) and marker keywords.
#[derive(Debug, Default, Clone)]
pub struct FurnMarkers {
    mnam: BTreeMap<u32, u32>,
    keyword: BTreeMap<(u32, u8), u32>,
    /// the file has the marker keywords (its `MKV` line)
    pub known: bool,
}

/// Helgen's block (ExecutionerChoppingBlock) and its two roles' keywords (HeadChopBlockHookupScript's executionerKeyword, executionGuardKeyword).
const BLOCK_BASE: u32 = 0x2E8EB;
const EXECUTIONER: u32 = 0x70C0A;
const GUARD: u32 = 0xEB60C;

impl FurnMarkers {
    /// furn_mnam.txt (tools/re/world_export.py --fm-only): `FM <base> <mnam>`, `MKV 1`, `MK <base> <marker> <keyword>`.
    ///
    /// A file made before r1032 has no `MK` lines. For the block alone a STAND-IN then gives the one the games showed: marker 2 asks for the
    /// guard's keyword. In r696's leg 00 the engine put the captain on 2 in all three games with 0 and 1 free (the headsman never entered
    /// there, the prisoner had been stood up again), which its pick does only by the keyword. The file's own lines replace it.
    pub fn parse(text: &str) -> FurnMarkers {
        let hex = |s: &str| u32::from_str_radix(s, 16).ok();
        let mut f = FurnMarkers::default();
        for l in text.lines() {
            let t: Vec<&str> = l.split_whitespace().collect();
            match t[..] {
                ["FM", b, m] => {
                    if let (Some(b), Ok(m)) = (hex(b), m.parse()) {
                        f.mnam.insert(b, m);
                    }
                }
                ["MKV", _] => f.known = true,
                ["MK", b, m, k] => {
                    if let (Some(b), Ok(m), Some(k)) = (hex(b), m.parse(), hex(k)) {
                        f.keyword.insert((b, m), k);
                    }
                }
                _ => {}
            }
        }
        if !f.known {
            f.mnam.entry(BLOCK_BASE).or_insert(0x4000_0007);
            f.keyword.insert((BLOCK_BASE, 2), GUARD);
        }
        f
    }

    /// furn_mnam.txt beside the activate-parents file (interiors.rs); no such file: every furniture is one seat, but the block.
    pub fn load() -> FurnMarkers {
        let f = FurnMarkers::parse(&crate::interiors::furn_mnam_path().and_then(|p| std::fs::read_to_string(p).ok()).unwrap_or_default());
        println!("seat markers: {} furniture, {} marker keywords{}", f.mnam.len(), f.keyword.len(), if f.known { "" } else { " (furn_mnam.txt has no MKV line, made before r1032: Helgen's block from the stand-in, any other marker taken as having none)" });
        f
    }

    /// The enabled markers of `base`, ascending. No MNAM known, or none enabled: the first alone (one seat, one actor, as r651 had it).
    pub fn enabled(&self, base: u32) -> Vec<u8> {
        let m: Vec<u8> = (0..=24).filter(|k| self.mnam.get(&base).is_some_and(|m| m >> k & 1 != 0)).collect();
        if m.is_empty() { vec![0] } else { m }
    }

    /// Whether an actor (`has`: its keywords) can enter `base` at `marker`. The engine finds out by the entry idle's conditions, after the
    /// pick: refused, the actor is stood up and picks the same marker again (docs/re/FURNITURE.md 3, 6). r696's prisoner and player body were
    /// (`entry started, not yet on the marker`), on marker 0, free for want of the headsman. The server knows the refusal before the pick, so it
    /// passes such a marker over. Known for the block only: its idles ask IsFurnitureEntryType (0x1402F0050) Behind of the executioner
    /// (0002E8E6) and of the guard (000F807A), Right of anybody else (00070C06); headchoppingblock.nif's markers are Behind, Right, Behind.
    pub fn enters(base: u32, marker: u8, has: impl Fn(u32) -> bool) -> bool {
        base != BLOCK_BASE || (marker == 1) != (has(EXECUTIONER) || has(GUARD))
    }

    pub fn keyword(&self, base: u32, marker: u8) -> Option<u32> {
        self.keyword.get(&(base, marker)).copied()
    }
}

/// `FUN_1402BB3C0` (the module's comment): `actor`'s marker among `enabled`. `user`: who holds or has reserved a marker.
pub fn pick(actor: u32, enabled: &[u8], keyword: impl Fn(u8) -> Option<u32>, user: impl Fn(u8) -> Option<u32>, has: impl Fn(u32) -> bool) -> Option<u8> {
    let mut plain = None;
    for &m in enabled {
        match user(m) {
            Some(u) if u == actor => return Some(m),
            Some(_) => {}
            None => match keyword(m) {
                Some(k) if has(k) => return Some(m),
                Some(_) => {}
                None => plain = plain.or(Some(m)),
            },
        }
    }
    plain
}

/// The story's seats (story.rs `seat_marker`).
#[derive(Debug, Clone)]
pub struct Seats {
    pub on: bool,
    /// read at the first seat
    pub data: Option<FurnMarkers>,
    pub book: Book,
    /// the seat each standing actor found no marker on, logged once
    pub refused: BTreeMap<u32, u32>,
    /// who was put in a furniture and found every marker taken: its arrival, and the script's OnActivate, are still to come
    pub unheard: BTreeSet<u32>,
}

impl Default for Seats {
    fn default() -> Seats {
        Seats { on: on(), data: None, book: Book::default(), refused: BTreeMap::new(), unheard: BTreeSet::new() }
    }
}

/// Who sits where: (furniture reference, marker) -> actor, one each way.
#[derive(Debug, Default, Clone)]
pub struct Book {
    at: BTreeMap<(u32, u8), u32>,
    of: BTreeMap<u32, (u32, u8)>,
}

impl Book {
    pub fn seat_of(&self, actor: u32) -> Option<(u32, u8)> {
        self.of.get(&actor).copied()
    }

    pub fn user(&self, furniture: u32, marker: u8) -> Option<u32> {
        self.at.get(&(furniture, marker)).copied()
    }

    pub fn leave(&mut self, actor: u32) {
        if let Some(s) = self.of.remove(&actor) {
            self.at.remove(&s);
        }
    }

    /// `actor` is on that marker (whoever had it is off it)
    pub fn put(&mut self, actor: u32, furniture: u32, marker: u8) {
        if let Some(o) = self.user(furniture, marker).filter(|&o| o != actor) {
            self.leave(o);
        }
        self.leave(actor);
        self.at.insert((furniture, marker), actor);
        self.of.insert(actor, (furniture, marker));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_engines_pick() {
        let kw = |m: u8| [None, Some(7), None, Some(9)][m as usize];
        let no = |_: u8| None;
        assert_eq!(pick(1, &[0, 1, 2, 3], kw, no, |k| k == 9), Some(3), "its keyword's marker, past the free plain ones");
        assert_eq!(pick(1, &[0, 1, 2, 3], kw, no, |_| false), Some(0), "the lowest plain one");
        assert_eq!(pick(1, &[0, 1, 2, 3], kw, |m| (m == 0).then_some(5), |_| false), Some(2), "never a keyworded one without the keyword");
        assert_eq!(pick(1, &[0, 1, 2, 3], kw, |m| (m == 2).then_some(1), |k| k == 9), Some(2), "the one it holds comes first");
        assert_eq!(pick(1, &[1, 3], kw, no, |_| false), None);
        assert_eq!(pick(1, &[2], kw, |_| Some(5), |_| true), None);
    }

    #[test]
    fn the_word_names_its_furniture() {
        for (f, m) in [(0xAA7CC, 0), (0xAA7CC, 2), (0x0500_0805, 24)] {
            assert_eq!(decode(encode(f, m), f), Some(m));
            assert_eq!(decode(encode(f, m), 0x6DEB4), None);
        }
        assert_eq!(decode(0, 0xAA7CC), None);
    }

    #[test]
    fn the_files_own_keywords_replace_the_stand_in() {
        let old = FurnMarkers::parse("FM 0002E8EB 1073741831\nFM 00000001 1073741830\n");
        assert_eq!((old.enabled(BLOCK_BASE), old.keyword(BLOCK_BASE, 2)), (vec![0, 1, 2], Some(GUARD)));
        assert_eq!((old.enabled(1), old.enabled(2)), (vec![1, 2], vec![0]), "the MNAM's own bits; unknown: one");
        let new = FurnMarkers::parse("FM 0002E8EB 1073741831\nMKV 1\nMK 0002E8EB 1 00070C0A\n");
        assert_eq!((new.keyword(BLOCK_BASE, 0), new.keyword(BLOCK_BASE, 1)), (None, Some(EXECUTIONER)));
        let who = |k: u32| move |x: u32| x == k;
        for (k, on) in [(EXECUTIONER, [true, false, true]), (GUARD, [true, false, true]), (0, [false, true, false])] {
            assert_eq!([0, 1, 2].map(|m| FurnMarkers::enters(BLOCK_BASE, m, who(k))), on);
        }
        assert!(FurnMarkers::enters(1, 0, who(0)), "every other furniture: not known to refuse");
    }
}
