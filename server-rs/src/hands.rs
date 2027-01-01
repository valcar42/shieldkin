//! (mq-run round 270) Which hand a player's item is in: per-character state the server holds from each game's equip report about its
//! own player (`shieldkin.player equip <form> <0|1> <L|R|B|N> [<biped slots hex>]`, client Sim.cpp EquipSink, `[Experimental]
//! EquipHands`). The story reads it: `Actor.GetEquippedItemType` and condition function 597 (natives.rs / sk-sim ai::conditions,
//! `Model::hand_items`), so MQ101PlayerScript.OnObjectEquipped's `GetEquippedItemType(0) > 0` (MQ101 256) is decided on the server.
//!
//! **The rule.** A report names the hand the engine put the item in: `L` the left, `R` the right, `B` both (a two-handed weapon, a bow, a
//! crossbow; or one form in both hands), `N` none (armour, ammunition, a shout: the biped slots it covers, for armour). The server checks
//! it against the form (`check`): a two-handed weapon (WEAP animation type 5, 6, 7, 9: loadout.txt `anim=`) only in both; a torch and
//! a shield only in the left; other armour, ammunition and shouts in none; a one-handed weapon, a spell, a scroll or a staff in either or
//! both. An unequip must name what this character has on (else refused: a duplicate or a modified client); an equip of what is already
//! there is a duplicate (taken, no event): so the story's OnObjectEquipped / OnObjectUnequipped runs **once** per real change.
//! What the player holds is the game's own inventory, which the server does not keep (OPEN), except the party's quest items: one of
//! those must be in the member's last census (questitems.rs), else refused.
//!
//! **Delivery.** The report is an event (one game's player's act); the state is a fact per character (keyed by the character's name,
//! not the session id), kept across a reconnect and, with a campaign directory, across a restart (`hands.txt`, append-only: the last
//! line per character wins). A game that reconnects re-reports nothing; the server keeps what it had.
//!
//! The switch `SK_EQUIP_HANDS` (default on; 0: the hand token is ignored, `hand_items` stays empty, the equip report runs the story's
//! events as before round 270).
use std::collections::BTreeMap;
use std::io::Write;
use std::path::PathBuf;

pub fn on() -> bool {
    std::env::var("SK_EQUIP_HANDS").map_or(true, |v| v != "0")
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Hand {
    Left,
    Right,
    Both,
    None,
}

impl Hand {
    pub fn parse(s: &str) -> Option<Hand> {
        match s {
            "L" | "l" => Some(Hand::Left),
            "R" | "r" => Some(Hand::Right),
            "B" | "b" => Some(Hand::Both),
            "N" | "n" => Some(Hand::None),
            _ => None,
        }
    }
}

/// The biped slot of a shield (slot 39: bit 9).
pub const SHIELD_SLOT: u32 = 0x200;
/// WEAP animation types held in both hands: TwoHandSword 5, TwoHandAxe 6, Bow 7, Crossbow 9.
pub fn two_handed(anim: u8) -> bool {
    matches!(anim, 5 | 6 | 7 | 9)
}

/// What the server knows of a form: its record type (world.txt), a weapon's animation type and an armour's biped slots (loadout.txt).
#[derive(Clone, Copy, Debug, Default)]
pub struct Kind<'a> {
    pub ty: &'a str,
    pub anim: Option<u8>,
    pub slots: Option<u32>,
}

/// Whether `hand` is where the engine can put a form of `kind` (`slots`: the report's, for armour whose slots the server lacks).
pub fn check(kind: Kind, hand: Hand, slots: u32) -> Result<(), String> {
    let ty = kind.ty.to_ascii_uppercase();
    let ok = match ty.as_str() {
        "WEAP" => match kind.anim {
            Some(a) if two_handed(a) => hand == Hand::Both,
            _ => hand != Hand::None,
        },
        "SPEL" | "SCRL" => hand != Hand::None,
        "LIGH" => hand == Hand::Left,
        "ARMO" => {
            let shield = kind.slots.unwrap_or(slots) & SHIELD_SLOT != 0;
            if shield { hand == Hand::Left } else { hand == Hand::None }
        }
        "AMMO" | "SHOU" | "BOOK" => hand == Hand::None,
        _ => false,
    };
    if ok { Ok(()) } else { Err(format!("a {ty} is not held in {hand:?}")) }
}

/// (r982, 12-23) SK_EQUIP_GEAR_SHOWN=0: a player's equip is recorded but not shown on its avatar in the others' games, as before (only a
/// loadout swap was).
pub fn gear_shown() -> bool {
    std::env::var("SK_EQUIP_GEAR_SHOWN").map_or(true, |v| v != "0")
}

/// One character's hands and worn armour (server form ids; 0 empty).
#[derive(Clone, Debug, Default, PartialEq)]
pub struct State {
    pub left: u32,
    pub right: u32,
    /// biped slots -> the armour covering them
    pub worn: BTreeMap<u32, u32>,
}

impl State {
    /// (r982) What the others' games put on its avatar: right, left (0 for the second hand of a two-handed weapon, `anim` its kind) and
    /// the armour. An ammo or shout report has no biped slots (key 0) and is no armour.
    pub fn shown(&self, anim: impl Fn(u32) -> Option<u8>) -> (u32, u32, Vec<u32>) {
        let two = self.left != 0 && self.left == self.right && anim(self.left).is_some_and(two_handed);
        let mut armour: Vec<u32> = self.worn.iter().filter(|(&s, _)| s != 0).map(|(_, &f)| f).collect();
        armour.sort_unstable();
        armour.dedup();
        (self.right, if two { 0 } else { self.left }, armour)
    }
    fn has(&self, form: u32) -> bool {
        self.left == form || self.right == form || self.worn.values().any(|&f| f == form)
    }
    fn line(&self, who: &str) -> String {
        let worn: Vec<String> = self.worn.iter().map(|(s, f)| format!("{s:X}:{f:08X}")).collect();
        format!("h {who} {:08X} {:08X} {}", self.left, self.right, if worn.is_empty() { "-".into() } else { worn.join(",") })
    }
}

#[derive(Default)]
pub struct Hands {
    pub by: BTreeMap<String, State>,
    file: Option<PathBuf>,
    pub taken: u64,
    pub refused: u64,
    pub duplicates: u64,
}

fn hex(s: &str) -> Option<u32> {
    u32::from_str_radix(s.trim_start_matches("0x"), 16).ok()
}

impl Hands {
    /// The ledger at `file` (None: in memory only); the last line per character is its state.
    pub fn open(file: Option<PathBuf>) -> Hands {
        let mut h = Hands { file, ..Hands::default() };
        if let Some(text) = h.file.as_ref().and_then(|p| std::fs::read_to_string(p).ok()) {
            for l in text.lines() {
                let t: Vec<&str> = l.split_whitespace().collect();
                let ["h", who, left, right, worn] = t[..] else { continue };
                let (Some(left), Some(right)) = (hex(left), hex(right)) else { continue };
                let worn = worn.split(',').filter_map(|e| e.split_once(':')).filter_map(|(s, f)| Some((hex(s)?, hex(f)?))).collect();
                h.by.insert(who.to_string(), State { left, right, worn });
            }
        }
        h
    }

    pub fn of(&self, who: &str) -> Option<&State> {
        self.by.get(who)
    }

    /// `who`'s report that `form` went on (`on`) or off in `hand` (already `check`ed against the form): Ok(true) a change (the story's
    /// event runs), Ok(false) a duplicate (nothing runs), Err a refusal (an unequip of what is not on).
    pub fn apply(&mut self, who: &str, form: u32, on: bool, hand: Hand, slots: u32) -> Result<bool, String> {
        let st = self.by.entry(who.to_string()).or_default();
        let before = st.clone();
        if on {
            match hand {
                Hand::Left => st.left = form,
                Hand::Right => st.right = form,
                Hand::Both => (st.left, st.right) = (form, form),
                Hand::None => {
                    // armour: what covered any of these slots comes off (the engine's swap)
                    if slots != 0 {
                        st.worn.retain(|&s, _| s & slots == 0);
                    }
                    st.worn.insert(slots, form);
                }
            }
        } else {
            if !st.has(form) {
                self.refused += 1;
                return Err(format!("{form:08X} is not on {who}"));
            }
            if st.left == form {
                st.left = 0;
            }
            if st.right == form {
                st.right = 0;
            }
            st.worn.retain(|_, f| *f != form);
        }
        if *st == before {
            self.duplicates += 1;
            return Ok(false);
        }
        self.taken += 1;
        let line = st.line(who);
        if let Some(p) = &self.file {
            if let Ok(mut f) = std::fs::OpenOptions::new().create(true).append(true).open(p) {
                let _ = writeln!(f, "{line}");
                let _ = f.sync_data();
            }
        }
        Ok(true)
    }
}

/// loadout.txt's weapons' animation types (`W <form> .. anim=<n>`) and armours' biped slots (`A <form> biped=<n>`), read once.
pub fn loadout_kinds() -> &'static (BTreeMap<u32, u8>, BTreeMap<u32, u32>) {
    static K: std::sync::OnceLock<(BTreeMap<u32, u8>, BTreeMap<u32, u32>)> = std::sync::OnceLock::new();
    K.get_or_init(|| {
        let text = crate::simhost::find_catalog("loadout.txt").and_then(|p| std::fs::read_to_string(p).ok()).unwrap_or_default();
        parse_kinds(&text)
    })
}

pub fn parse_kinds(text: &str) -> (BTreeMap<u32, u8>, BTreeMap<u32, u32>) {
    let (mut w, mut a) = (BTreeMap::new(), BTreeMap::new());
    for l in text.lines() {
        let mut it = l.split_whitespace();
        let (Some(k), Some(f)) = (it.next(), it.next().and_then(hex)) else { continue };
        let field = |name: &str| l.split_whitespace().find_map(|t| t.strip_prefix(name));
        match k {
            "W" => {
                if let Some(v) = field("anim=").and_then(|v| v.parse().ok()) {
                    w.insert(f, v);
                }
            }
            "A" => {
                if let Some(v) = field("biped=").and_then(|v| v.parse().ok()) {
                    a.insert(f, v);
                }
            }
            _ => {}
        }
    }
    (w, a)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn k(ty: &str, anim: Option<u8>) -> Kind<'_> {
        Kind { ty, anim, slots: None }
    }

    #[test]
    fn r270_the_hand_must_fit_the_form() {
        assert!(check(k("WEAP", Some(1)), Hand::Right, 0).is_ok(), "a sword in the right");
        assert!(check(k("WEAP", Some(1)), Hand::Left, 0).is_ok(), "or the left");
        assert!(check(k("WEAP", Some(5)), Hand::Right, 0).is_err(), "a greatsword only in both");
        assert!(check(k("WEAP", Some(7)), Hand::Both, 0).is_ok(), "a bow in both");
        assert!(check(k("WEAP", None), Hand::None, 0).is_err(), "a weapon is in a hand");
        assert!(check(k("LIGH", None), Hand::Right, 0).is_err(), "a torch only in the left");
        assert!(check(k("ARMO", None), Hand::None, 0x4).is_ok(), "a cuirass in no hand");
        assert!(check(k("ARMO", None), Hand::Left, 0x4).is_err());
        assert!(check(Kind { ty: "ARMO", anim: None, slots: Some(SHIELD_SLOT) }, Hand::Left, 0).is_ok(), "a shield in the left");
        assert!(check(Kind { ty: "ARMO", anim: None, slots: Some(SHIELD_SLOT) }, Hand::None, 0).is_err(), "the server's slots win");
        assert!(check(k("SPEL", None), Hand::Both, 0).is_ok());
        assert!(check(k("QUST", None), Hand::Left, 0).is_err(), "not a thing a player holds");
    }

    #[test]
    fn r270_once_per_change_refused_off_what_is_not_on() {
        let mut h = Hands::open(None);
        assert_eq!(h.apply("Bjorn", 0x13989, true, Hand::Right, 0), Ok(true));
        assert_eq!(h.apply("Bjorn", 0x13989, true, Hand::Right, 0), Ok(false), "a resend: a duplicate, no second event");
        assert!(h.apply("Bjorn", 0x12EB7, false, Hand::Left, 0).is_err(), "off what is not on: refused");
        assert!(h.apply("Freya", 0x13989, false, Hand::Right, 0).is_err(), "another character's hands are her own");
        assert_eq!(h.apply("Bjorn", 0x12E49, true, Hand::None, 0x4), Ok(true), "a cuirass");
        assert_eq!(h.apply("Bjorn", 0x13105, true, Hand::None, 0x4), Ok(true), "another cuirass replaces it");
        assert_eq!(h.of("Bjorn").unwrap().worn.values().copied().collect::<Vec<_>>(), vec![0x13105]);
        assert_eq!(h.apply("Bjorn", 0x13989, false, Hand::Right, 0), Ok(true));
        assert_eq!(h.of("Bjorn").unwrap().right, 0);
        assert_eq!((h.taken, h.duplicates, h.refused), (4, 1, 2));
    }

    #[test]
    fn r270_the_state_survives_a_restart() {
        let p = std::env::temp_dir().join(format!("sk-hands-{}.txt", std::process::id()));
        let _ = std::fs::remove_file(&p);
        {
            let mut h = Hands::open(Some(p.clone()));
            h.apply("Bjorn", 0x13989, true, Hand::Both, 0).unwrap();
            h.apply("Bjorn", 0x12E49, true, Hand::None, 0x4).unwrap();
        }
        let h = Hands::open(Some(p.clone()));
        let s = h.of("Bjorn").unwrap();
        assert_eq!((s.left, s.right, s.worn.get(&0x4).copied()), (0x13989, 0x13989, Some(0x12E49)));
        let _ = std::fs::remove_file(&p);
    }

    #[test]
    fn r982_a_two_handed_weapon_shows_in_one_hand_and_ammo_is_no_armour() {
        let st = State { left: 0x10, right: 0x10, worn: BTreeMap::from([(0, 0x99), (4, 0x20)]) };
        assert_eq!(st.shown(|_| Some(5)), (0x10, 0, vec![0x20]), "a greatsword");
        assert_eq!(st.shown(|_| Some(2)), (0x10, 0x10, vec![0x20]), "two daggers of one kind");
    }

    #[test]
    fn r270_loadout_kinds_parse() {
        let (w, a) = parse_kinds("# x\nW 0001359D class=3 anim=5 dmg=15\nA 00012E46 biped=8 rating=10 kind=H\n");
        assert_eq!((w.get(&0x1359D), a.get(&0x12E46)), (Some(&5), Some(&8)));
    }
}
