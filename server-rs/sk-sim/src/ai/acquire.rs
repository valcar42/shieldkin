//! Acquire: `BGSProcedureAcquire` and its exec state (docs/re/AI.md 17.5), SkyrimVR.exe 1.4.15.
//!
//! Parameters (the Acquire template 0x19713's names): 0 the target (Find's results), 1 "Num to acquire" (1 without it),
//! 2 "AllowStealing", 3 "AllowPickpocketing", 4 "AllowKilling".
//! - Start (Func9 0x14040B800): the count (+0x08); 0 succeeds at once. Without a source yet, the target's candidates are
//!   tried in order (SE 27545) until one is accepted; none: fail.
//! - The source test (SE 27545): the target reports a kind for each candidate (vfunc +0x30). Kinds 0-2 are taken
//!   freely. Kind 3 needs AllowStealing; kind 4 AllowPickpocketing or AllowKilling; kind 5 AllowKilling. For kinds 3-5
//!   a source that is not a living actor is accepted when it has no owner, or when none of the acquirer's factions is an
//!   ally or a friend (reaction 2 or 3) of the owner (an NPC's factions, or a faction); a living actor is accepted when
//!   0x1405EFCD0 (acquirer, source, 0xFF) allows it.
//! - The update (0x14040BC00): seated or asleep in furniture, get up first; kind 0: take it (SE 27540); kind 3 with
//!   AllowStealing: take from it (SE 27539); kinds 4-5 on a living actor: AllowPickpocketing -> take from it (SE 27539),
//!   else AllowKilling -> attack it (`ActorProcess::unk_Assault`); otherwise go to it (SE 27538).
use super::sandbox::RefId;

#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Permissions {
    pub steal: bool,
    pub pickpocket: bool,
    pub kill: bool,
}

/// A candidate as the source test sees it.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Source {
    pub reference: RefId,
    /// the target's kind for it (vfunc +0x30)
    pub kind: u32,
    /// a living actor (not dead)
    pub living_actor: bool,
    /// no owner
    pub unowned: bool,
    /// some faction of the acquirer is an ally or a friend of the owner
    pub owner_friendly: bool,
    /// 0x1405EFCD0 for a living actor
    pub actor_allows: bool,
}

/// SE 27545.
pub fn accepts(s: &Source, p: &Permissions) -> bool {
    match s.kind {
        0..=2 => return true,
        3 if !p.steal => return false,
        4 if !(p.kill || p.pickpocket) => return false,
        5 if !p.kill => return false,
        3..=5 => {}
        _ => return false,
    }
    if s.living_actor {
        s.actor_allows
    } else {
        s.unowned || !s.owner_friendly
    }
}

/// Start: the first accepted candidate, in the target's order.
pub fn choose(candidates: &[Source], p: &Permissions) -> Option<Source> {
    candidates.iter().find(|s| accepts(s, p)).copied()
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AcquireStep {
    GetUp,
    /// kind 0: take the item (SE 27540)
    Take,
    /// take from a container or a living actor (SE 27539)
    TakeFrom,
    /// attack the living actor that holds it
    Attack,
    /// walk to the source (SE 27538)
    GoTo,
    Wait,
}

pub fn update(source: &Source, p: &Permissions, seated: bool) -> AcquireStep {
    if seated {
        return AcquireStep::GetUp;
    }
    match source.kind {
        0 => AcquireStep::Take,
        3 => {
            if p.steal {
                AcquireStep::TakeFrom
            } else {
                AcquireStep::Wait
            }
        }
        4 | 5 if source.living_actor => {
            if p.pickpocket {
                AcquireStep::TakeFrom
            } else if p.kill {
                AcquireStep::Attack
            } else {
                AcquireStep::Wait
            }
        }
        _ => AcquireStep::GoTo,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn src(kind: u32) -> Source {
        Source { reference: 1, kind, living_actor: false, unowned: true, owner_friendly: false, actor_allows: false }
    }

    #[test]
    fn permissions_and_owners() {
        let none = Permissions::default();
        let steal = Permissions { steal: true, ..none };
        assert!(accepts(&src(0), &none) && accepts(&src(2), &none));
        assert!(!accepts(&src(3), &none) && accepts(&src(3), &steal));
        assert!(!accepts(&Source { unowned: false, owner_friendly: true, ..src(3) }, &steal), "not from a friend");
        assert!(accepts(&Source { unowned: false, owner_friendly: false, ..src(3) }, &steal));
        assert!(!accepts(&src(4), &steal) && accepts(&src(4), &Permissions { pickpocket: true, ..none }) && accepts(&src(4), &Permissions { kill: true, ..none }));
        assert!(!accepts(&src(5), &Permissions { pickpocket: true, ..none }));
        assert!(!accepts(&Source { living_actor: true, ..src(5) }, &Permissions { kill: true, ..none }), "a living actor: 0x1405EFCD0 decides");
        assert_eq!(choose(&[src(3), Source { reference: 2, ..src(1) }], &none).map(|s| s.reference), Some(2));
        assert_eq!(update(&Source { living_actor: true, ..src(4) }, &Permissions { kill: true, ..none }, false), AcquireStep::Attack);
        assert_eq!(update(&src(0), &none, true), AcquireStep::GetUp);
    }
}
