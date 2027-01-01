//! (r855) The predators' hunt. The engine has no "Seek" or "Hunt" procedure (no such class in SkyrimVR.exe): DefaultPredatorPackage
//! 0006C989 is template PatrolAndHunt 00095F46, whose parts are ordinary procedures (docs/re/AI.md 17.3b): Find the prey; beside it, while
//! nothing is found, a Follow, a Patrol or a Sandbox; then a Travel whose Location is the Find's list (input 12); then a Sandbox at the prey.
//! Two Guards run beside the Find and the Travel; a Guard's update (0x140421220) confronts the first actor its selector matches inside its
//! area that it would attack by aggression (0x1405EFCD0 -> `hostile_on_sight` 0x1405EFD30). `SK_HUNT` (default on; 0: off, as before).
use super::*;

/// (r855, 12-19) `SK_HUNT` (default on; 0: off, as before).
pub fn hunt_on() -> bool {
    std::env::var("SK_HUNT").map_or(true, |v| v != "0")
}

/// The actors and references form `f` names for a Guard (0x1403F4EA0): a faction's members, a base's references, a form list's entries'
/// (recursive). None: the server cannot tell (a Find has no case for a form list, 0x140416A20; a Guard has).
pub(super) fn named(region: &Region, f: u32, depth: u8) -> Option<std::collections::BTreeSet<RefId>> {
    if let Some(s) = region.of_id.get(&f) {
        return Some(s.clone());
    }
    let list = crate::packages::form_lists().get(&f).filter(|_| depth < 8)?;
    let mut all = std::collections::BTreeSet::new();
    for &x in list {
        all.extend(named(region, x, depth + 1)?);
    }
    Some(all)
}

impl Ctx<'_> {
    /// A procedure's Location that is an ObjectList a Find filled: its first object, where it is now. (Within no radius of its own: the
    /// travel location's floor; how the engine turns the list into a Location is not decompiled.)
    pub(super) fn listed_location(&self, id: u8) -> Option<(RefId, Location)> {
        let r = self.run.lists.get(&id)?.first().copied().filter(|_| hunt_on())?;
        let (centre, _) = self.ref_pos(r)?;
        Some((r, Location { reference: r, centre, space: self.region.space, radius: 0.0, is_point: true }))
    }

    /// Who this Guard's selector (its parameter 1) matches: None: not a form the server can resolve (it stays undecided, as before).
    pub(super) fn guard_targets(&self, selector: u8) -> Option<std::collections::BTreeSet<RefId>> {
        let &(kind, value) = self.run.spec.selectors.get(&selector).filter(|_| hunt_on())?;
        if kind != 1 {
            return None;
        }
        named(self.region, value, 0)
    }
}
