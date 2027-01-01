//! (r912, 12-21) THE SEAT IS THE SERVER'S. Which furniture an NPC is in is decided by the server from its own data, for every NPC, before
//! any game can say anything about it; a game's word on an NPC's seat (`chg furn`, a batch's furniture field) is never authority.
//! Before: deference row `main::on_state::seat-owners-word` took any game's seat report on an NPC no server driver ran (build 457: 63
//! adoptions in 8 probe runs, Bleak Falls' draugr among them, each for the ~3 s before its region took it).
//!
//! Where each NPC class's seat comes from:
//! 1. An NPC a server driver runs (a region's sim, the fights, a scene, a story package's held seat: forcegreet.rs): the driver's own
//!    `furn` fact (`Pipe::set_authority`), as before.
//! 2. An NPC no driver runs, at the server's FIRST LOOK at it (a game's first report of it, or the first claim about its seat; main.rs
//!    `first_look_seat`): the server's own ledger `furn` fact if its campaign holds one (the server's save, never a game's), else the
//!    data: the package the engine's selection picks for it now (sk-sim packages.rs `select_engine_alias`: its alias stack, then its own
//!    lists, the schedule window at the server's game hour, the conditions on the story's facts) and that package's Sit / Sleep leaf's
//!    target (`package_seat`): a named reference (PackageTarget type 0: a townsperson's chair or bed) or the actor's linked reference by
//!    the leaf's keyword (type 3: a draugr's sarcophagus, an ambush's furniture). The engine has such an actor IN that furniture when
//!    its cell loads: an actor with no 3D is caught up to its package's place (docs/re/AI.md 22.1, the low-process catch-up), and a
//!    Sit / Sleep entered at the marker seats with no walk (AI.md 4.3.2, the procedure's vtable slot 11).
//!    Where the selection reads something the server does not know, or the leaf's target is not one reference the data places as an
//!    enabled furniture in the actor's space, nothing is guessed: the NPC has no seat (it stands), said once with the reason.
//! 3. A game's save that has the NPC in another furniture is one more claim: answered with the server's seat once per load
//!    (savetruth.rs `Kind::NpcSeat`), never adopted.
//!
//! `SK_SERVER_SEATS` (default on; 0: off) turns the first look's seating from the data off: an undriven NPC then has no seat of the
//! server's. It never brings a game's word back: the refusal of a game's seat claim has no off-switch (docs/design/deference-rows.md).
use sk_sim::packages::Packages;
use std::collections::BTreeSet;

/// `SK_SERVER_SEATS` (default on; 0: off). (r912, 12-21)
pub fn on() -> bool {
    std::env::var("SK_SERVER_SEATS").map_or(true, |v| v.trim() != "0") // (r912, 12-21)
}

/// What in the data names the furniture.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Source {
    /// the package's Sit / Sleep target is a named reference (PackageTarget type 0)
    PackageTarget,
    /// the package's Sit / Sleep target is the actor's linked reference by a keyword (type 3; keyword 0: the plain link)
    LinkedFurniture,
}

impl Source {
    pub fn words(self) -> &'static str {
        match self {
            Source::PackageTarget => "its package's furniture target",
            Source::LinkedFurniture => "its placed reference's linked furniture, its package's target",
        }
    }
}

/// The one reference package `pkg`'s tree sits or lays its actor in: its first Sit / Sleep leaf whose target (the leaf's first
/// parameter) is a SingleRef input naming one reference, as the engine resolves it for this actor (simhost.rs `seat_refusal`'s reading
/// of the same data: 0 a reference, 3 its linked reference by keyword through `linked`). None: no such leaf, another target kind (an
/// object id, an object type, a Find's list: not one reference), or a link the data does not have.
pub fn package_seat(pk: &Packages, pkg: u32, linked: &dyn Fn(u32) -> Option<u32>) -> Option<(u32, Source)> {
    use sk_sim::ai::tree::Node;
    let p = pk.by_form.get(&pkg)?;
    let tree = pk.tree(pkg)?;
    for n in &tree.nodes {
        let Node::Procedure { name, params, .. } = n else { continue };
        if name != "Sit" && name != "Sleep" {
            continue;
        }
        let Some(&id) = params.first() else { continue };
        let Some((_, _, val)) = p.inputs.iter().find(|(i, ty, _)| *i == id && ty == "SingleRef") else { continue };
        let v: Vec<&str> = val.trim_start_matches("tgt=").split(',').collect();
        let (Some(Ok(k)), Some(Ok(x))) = (v.first().map(|k| k.parse::<i32>()), v.get(1).map(|x| u32::from_str_radix(x, 16))) else { continue };
        return match k {
            0 => Some(x).filter(|&r| r != 0).map(|r| (r, Source::PackageTarget)),
            3 => linked(x).filter(|&r| r != 0).map(|r| (r, Source::LinkedFurniture)),
            _ => None,
        };
    }
    None
}

/// The package the engine's selection picks for `form` (base `base`, its alias stack `alias`) at `hour` (None: the server has no
/// clock yet, so a scheduled package cannot be decided), on `env`'s facts. Err: why nothing is decided.
pub fn pick(pk: &Packages, base: u32, alias: &[u32], form: u32, hour: Option<f64>, env: &dyn sk_sim::ai::conditions::CondEnv) -> Result<u32, String> {
    let (cal, known) = crate::simhost::calendar_now(hour.unwrap_or(0.0) as f32);
    let mut rolls = sk_sim::rng::Rolls { seed: 0x5ea7_da7a, entity: form, stream: sk_sim::rng::stream::AI, tick: 0, n: 0 };
    let sol = sk_sim::ai::conditions::Solution { subject: form, ..Default::default() };
    pk.select_engine_alias(base, alias, &cal, known && hour.is_some(), env, &sol, &mut rolls)?.ok_or_else(|| "no package of its lists is valid now".to_string())
}

/// The packages the first look reads: each base's lists and their packages, parsed from packages.txt when first asked.
#[derive(Default)]
pub struct SeatData {
    text: Option<std::rc::Rc<String>>,
    pub packages: Packages,
    bases: BTreeSet<u32>,
    extra: BTreeSet<u32>,
}

impl SeatData {
    pub fn new(text: Option<String>) -> SeatData {
        SeatData { text: text.map(std::rc::Rc::new), ..Default::default() }
    }

    /// Whether there is a packages.txt at all (none: no seat is decided from the data).
    pub fn active(&self) -> bool {
        self.text.is_some()
    }

    /// `base`'s lists and their packages, and the packages `alias` (its alias stack), are in `packages` after this.
    pub fn ensure(&mut self, base: u32, alias: &[u32]) {
        let new_alias: Vec<u32> = alias.iter().copied().filter(|p| !self.extra.contains(p)).collect();
        if self.bases.contains(&base) && new_alias.is_empty() {
            return;
        }
        let Some(text) = self.text.as_ref() else { return };
        if crate::interiors::background_builds_on() && sk_sim::nav::store::ready_off_tick_on() {
            // (r948, SK_READY_OFF_TICK) from packages.txt's one parse (made on a thread at the start, r763), the same packages: a pass of
            // the 3.6 MB text for every base was ~300 ms of one tick at Helgen's first sight (a dozen seated actors)
            sk_sim::packages::parsed(text).add_to(&mut self.packages, &[base], &new_alias);
        } else {
            self.packages.merge(Packages::parse_with(text, &[base], &new_alias));
        }
        self.bases.insert(base);
        self.extra.extend(new_alias);
    }
}

/// The first look's log line (the gym's "never left to a game" check reads `seat:` lines).
pub fn seated_line(form: u32, name: &str, seat: u32, pkg: u32, src: Source) -> String {
    format!("seat: {form:08X} {name}: seated by the server in {seat:08X} from its data ({}; package {pkg:08X}), before any game's word (SK_SERVER_SEATS)", src.words())
}

#[cfg(test)]
mod tests {
    use super::*;

    // The draugr's ambush (Skyrim.esm ambushSleepPackage 0009448B as the catalogue exports it, cut to its tree): a template-less package
    // whose Sleep leaf's target is input 16, a SingleRef "linked reference, no keyword"; and a townsman's SitTarget-style package whose
    // Sit names the chair 0008B825. A third package travels: no seat.
    const PACKAGES: &str = "N 0004A59A 0009448B 0000F003\n\
P 0009448B ambushSleepPackage type=18 flags=0 template=00000000 sched=-1,-1,0,-1,-1,0 loc=- target=3,0,0 iflags=0\n\
I 0009448B 16 SingleRef tgt=3,0,0\n\
T 0009448B 0 -1 Procedure Sleep 0 p=16\n\
N 000000B0 0000F001 0000F003\n\
P 0000F001 TownSitChair type=18 flags=0 template=00000000 sched=-1,-1,0,8,-1,240 loc=- target=0,8B825,0 iflags=0\n\
I 0000F001 00 SingleRef tgt=0,8B825,0\n\
T 0000F001 0 -1 Procedure Sit 0 p=00\n\
P 0000F003 TownTravel type=18 flags=0 template=00000000 sched=-1,-1,0,-1,-1,0 loc=- target=-\n\
T 0000F003 0 -1 Procedure Travel 0 p=00\n";

    fn data() -> SeatData {
        let mut d = SeatData::new(Some(PACKAGES.to_string()));
        d.ensure(0x0004_A59A, &[]);
        d.ensure(0xB0, &[]);
        d
    }

    #[test]
    fn r912_a_draugrs_seat_is_its_linked_furniture_and_a_townsmans_its_packages_chair() {
        let d = data();
        assert!(d.active());
        assert!(d.packages.tree(0x0009_448B).is_some(), "the template-less package's own tree (SK_PACKAGE_OWN_TREE)");
        let coffin = |kw: u32| (kw == 0).then_some(0x0003_809A);
        assert_eq!(package_seat(&d.packages, 0x0009_448B, &coffin), Some((0x0003_809A, Source::LinkedFurniture)));
        assert_eq!(package_seat(&d.packages, 0x0009_448B, &|_| None), None, "no link in the data: no seat, nothing guessed");
        assert_eq!(package_seat(&d.packages, 0xF001, &|_| None), Some((0x0008_B825, Source::PackageTarget)));
        assert_eq!(package_seat(&d.packages, 0xF003, &coffin), None, "a package that seats nobody");
    }

    #[test]
    fn r912_the_switch_is_on_by_default() {
        assert!(on() || std::env::var("SK_SERVER_SEATS").is_ok_and(|v| v.trim() == "0"));
        assert!(!SeatData::new(None).active(), "no packages.txt: no seat is decided from the data");
    }
}
