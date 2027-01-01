//! The Find procedure's result list (used by Sleep for the bed, and by Eat for food and the chair): docs/re/AI.md 2.2.
//!
//! SkyrimVR.exe 1.4.15: the candidate test 0x140416A20 (SE 27776) and the sorted insert 0x140400150 (SE 27038).
use super::sandbox::RefId;

/// What the candidate test reads of a reference within the Location's radius.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct FindRef {
    pub id: RefId,
    /// Not the actor itself, not flagged (0x4820), and the child test passed.
    pub usable: bool,
    /// The TargetSelector matched (object type: `TESBoundObject::sub_14043B280`; 0x1A = can sleep, 0x1B = can sit).
    pub matches: bool,
    /// Base is FURN.
    pub is_furniture: bool,
    /// FURN: the actor has its interaction keyword (0x140235830) and a marker is free ignoring reservations (0x1402B7080(.., 1) != -1).
    pub furniture_ok: bool,
    /// `IsAnOwner(actor, true, false)`.
    pub owner_ok: bool,
    /// `TESObjectREFR::GetDistance(actor, ref)` at the moment of the scan.
    pub distance: f32,
}

/// One entry of the ObjectList (0x30-byte items; the key is (class at +0x24, distance at +0x28)).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Found {
    pub id: RefId,
    /// 1 = the owner test passed, 3 = not (only non-furniture gets here unowned).
    pub class: u32,
    pub distance: f32,
}

/// The candidate test: Some(entry) when the reference goes into the list.
pub fn consider(r: &FindRef) -> Option<Found> {
    if !r.usable || !r.matches || (r.is_furniture && !r.furniture_ok) {
        return None;
    }
    if !r.owner_ok && r.is_furniture {
        return None;
    }
    Some(Found { id: r.id, class: if r.owner_ok { 1 } else { 3 }, distance: r.distance })
}

/// 0x140400150: binary search on (class, distance) ascending; an equal key is inserted before the existing one.
pub fn insert(list: &mut Vec<Found>, f: Found) {
    let mut lo: i32 = 0;
    let mut hi: i32 = list.len() as i32 - 1;
    let mut at: i32 = -1;
    while at == -1 && lo <= hi {
        let mid = ((hi - lo) >> 1) + lo;
        let e = list[mid as usize];
        let e_less = if f.class == e.class { e.distance < f.distance } else { e.class < f.class };
        if e_less {
            lo = mid + 1;
        } else {
            let f_less = if e.class == f.class { f.distance < e.distance } else { f.class < e.class };
            if f_less {
                hi = mid - 1;
            } else {
                at = mid;
            }
        }
    }
    let at = if at == -1 { lo } else { at };
    list.insert(at as usize, f);
}

/// The whole scan, in the order the references are visited.
pub fn find(refs: &[FindRef]) -> Vec<Found> {
    let mut list = Vec::new();
    for f in refs.iter().filter_map(consider) {
        insert(&mut list, f);
    }
    list
}

#[cfg(test)]
mod tests {
    use super::*;

    fn furn(id: RefId, owner_ok: bool, d: f32) -> FindRef {
        FindRef { id, usable: true, matches: true, is_furniture: true, furniture_ok: true, owner_ok, distance: d }
    }

    #[test]
    fn delphines_bed() {
        // AI.md 2.5: within 500 of the OrgnarKeepEyeonMarker only her bed 0x93BDC (owned by her) can sleep
        let l = find(&[furn(0x93BDC, true, 179.0)]);
        assert_eq!(l.iter().map(|f| f.id).collect::<Vec<_>>(), vec![0x93BDC]);
    }

    #[test]
    fn delphines_eat_chairs_sorted_by_distance() {
        // AI.md 3.3: Orgnar's lean marker is owned by him (rejected); benches and chairs by distance from Delphine
        let refs = [furn(0x9DCF9, true, 433.0), furn(0x6DEB4, false, 100.0), furn(0x26D7B, true, 337.0), furn(0x5ED9A, true, 202.0), furn(0x9DCE5, true, 311.0)];
        let l = find(&refs);
        assert_eq!(l.iter().map(|f| f.id).collect::<Vec<_>>(), vec![0x5ED9A, 0x9DCE5, 0x26D7B, 0x9DCF9]);
    }

    #[test]
    fn unowned_items_are_class_3_and_equal_keys_go_first() {
        let item = FindRef { id: 5, usable: true, matches: true, is_furniture: false, furniture_ok: false, owner_ok: false, distance: 10.0 };
        let l = find(&[furn(1, true, 50.0), item, furn(2, true, 50.0)]);
        assert_eq!(l.iter().map(|f| (f.id, f.class)).collect::<Vec<_>>(), vec![(2, 1), (1, 1), (5, 3)]);
    }
}
