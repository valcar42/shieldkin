//! (r955, 12-22, `SK_RACK_TRIGGERS`) The weapon racks' trigger boxes, on the server (docs/design/object-scripts.md section 5).
//!
//! A rack is two references at one place: the trigger (WeaponRackTriggerSCRIPT) and the activator (WeaponRackActivateSCRIPT), linked to
//! each other. The trigger's OnLoad enables the activator; the activator's OnCellAttach moves its starting weapon onto the rack
//! (HandleStartingWeapon: `MoveToNode(trigger, "SwordPivot01")`); the trigger's onTriggerEnter, of ANY body, disables the activator, and
//! its OnTriggerLeave enables it again once the box is empty (GetTriggerObjectCount 0). The server ran the first two and never the last
//! two: the box is no placed primitive but the mesh's own phantom, which world.txt does not have, and no item was a body. So its value
//! was "enabled" for a rack with its weapon on it, and each game's engine decided the rest from its own bodies (build 458,
//! probe-r880-rack-enable-hold: 000A0D79, 000A0D7E, 000A0DB2 with a starting weapon each; 000A0D73 and 000A0D6A, which have none, by the
//! players walking up to them; the desync detector: "every game shows 0, the server's ledger 1: the server's model is wrong").
//!
//! Here: the mesh's box per base form (`box_of`), so the players' and NPCs' poses are tested against it as against any trigger volume
//! (storytrig.rs), and an item is a body in it from the server's own MoveToNode until it is taken, disabled, deleted or moved.
//!
//! Not here (docs/design/object-scripts.md section 5): the plaques of a left, right or shield place (their phantom is a compiled mesh: each
//! game's own still), and a player's own weapon laid on a rack (the placing menu runs in that player's game).

use crate::net::CmdArg;
use crate::story::Call;
use std::collections::BTreeSet;

pub const TRIGGER_SCRIPT: &str = "weaponracktriggerscript";
pub const ACTIVATOR_SCRIPT: &str = "weaponrackactivatescript";
/// the activator's variable naming the weapon it laid on the rack (its starting one, or a player's)
pub const LAID_VAR: &str = "::playersdroppedweapon_var";
/// The `whole` message (sk/net/StatePipe.h `kTrigWhole`, the `hold` list's wire): the volumes whose EVERY body is the server's.
pub const WHOLE_NAME: &str = "whole";

/// (r955, 12-22) default on; 0: off, the racks' triggers stay each game's.
pub fn on() -> bool {
    std::env::var("SK_RACK_TRIGGERS").map_or(true, |v| v.trim() != "0") // (r955, 12-22)
}

/// The trigger phantom of a rack's mesh, in the reference's own space: (centre, half extents). Measured from the meshes' phantoms (layer
/// 12, the trigger layer; out/reports/r955/rack_phantom_pc.py); zones.rs `overlaps` adds the convex radius.
pub fn box_of(base: u32) -> Option<([f32; 3], [f32; 3])> {
    let (lo, hi) = match base {
        0x0008_AF5B | 0x0006_A4A3 => ([-10.0, 2.0, 24.0], [10.0, 9.39, 132.0]), // WRSingle01
        0x000D_B2A3 | 0x0008_4CF2 => ([-43.67, 2.0, -20.17], [43.67, 9.39, 20.17]), // WRPlaque01
        0x000D_505B => ([-28.6, -7.26, 3.04], [28.59, 6.47, 10.8]), // WRDaggerCase01
        0x000E_946E => ([-57.28, -27.09, 49.27], [57.12, 21.83, 73.99]), // WRDisplayCase01
        _ => return None,
    };
    let of = |f: fn(f32, f32) -> f32| [f(lo[0], hi[0]), f(lo[1], hi[1]), f(lo[2], hi[2])];
    Some((of(|a, b| (a + b) / 2.0), of(|a, b| (b - a) / 2.0)))
}

/// The box's centre in the world for a rack placed at `pos` with `rot`.
pub fn centre(pos: [f32; 3], rot: [f32; 3], local: [f32; 3]) -> [f32; 3] {
    let v = |a: [f32; 3]| sk_sim::Vec3::new(a[0], a[1], a[2]);
    let c = v(pos).add(sk_sim::zones::rotate(v(rot), v(local)));
    [c.x, c.y, c.z]
}

/// What a script outcome does to the items on racks, in its order: (item, the rack trigger it is laid in; None: it is off any rack).
pub fn moves(calls: &[Call], is_rack: impl Fn(u32) -> bool, laid: &BTreeSet<u32>) -> Vec<(u32, Option<u32>)> {
    let mut out: Vec<(u32, Option<u32>)> = Vec::new();
    for c in calls.iter().filter(|c| c.alias < 0) {
        let n = c.native.to_ascii_lowercase();
        let Some(m) = n.strip_prefix("objectreference.") else { continue };
        let to = match (m, c.args.first()) {
            ("movetonode", Some(CmdArg::Form(t, _))) if is_rack(*t) => Some(*t),
            ("movetonode" | "moveto" | "movetomyeditorlocation" | "setposition" | "disable" | "disablenowait" | "delete", _) => None,
            _ => continue,
        };
        if to.is_some() || laid.contains(&c.target) || out.iter().any(|o| o.0 == c.target) {
            out.push((c.target, to));
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::story::Route;

    fn call(native: &str, target: u32, to: u32) -> Call {
        Call { native: native.into(), target, alias: -1, args: vec![CmdArg::Form(to, "ObjectReference".into())], route: Route::Everyone, root: Default::default() }
    }

    #[test]
    fn a_weapon_moved_to_a_racks_node_is_in_its_box_and_out_of_it_when_moved_or_disabled() {
        let rack = |v| v == 0xA0D84;
        let calls = [call("ObjectReference.MoveToNode", 0xA0D77, 0xA0D84), call("ObjectReference.MoveToNode", 0x99, 0x77), call("ObjectReference.Disable", 0x88, 0)];
        assert_eq!(moves(&calls, rack, &BTreeSet::new()), vec![(0xA0D77, Some(0xA0D84))], "another reference's node is no rack, another's Disable no leave");
        let laid = BTreeSet::from([0xA0D77]);
        assert_eq!(moves(&[call("ObjectReference.Disable", 0xA0D77, 0)], rack, &laid), vec![(0xA0D77, None)]);
        assert_eq!(moves(&[call("ObjectReference.MoveTo", 0xA0D77, 0x14)], rack, &laid), vec![(0xA0D77, None)]);
    }

    #[test]
    fn the_box_is_the_meshs_at_the_racks_place() {
        let (c, h) = box_of(0x8AF5B).unwrap();
        assert!((c[2] - 78.0).abs() < 0.01 && (h[2] - 54.0).abs() < 0.01 && (h[0] - 10.0).abs() < 0.01);
        let w = centre([207.8, 467.0, -216.8], [0.0, 0.0, 0.0175], c);
        assert!((w[1] - 472.7).abs() < 0.2 && (w[2] + 138.8).abs() < 0.2, "{w:?}");
        assert!(box_of(0xE49C8).is_none(), "a compiled mesh phantom: not measured, each game's own");
    }
}
