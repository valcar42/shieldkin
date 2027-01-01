//! (mq-run round 392) The seat facts of MQ101's cart ride: who of the party sits in which seat of which cart, the server's word, the same
//! for every game, the host's included (no game seats its own player by its engine's `SetVehicle` and no game learns another player's
//! seat from that player's streamed root).
//!
//! Two parts, both the server's:
//! - a state fact per player, class `ride` (state class 20; statepipe.rs CLASSES, StatePipe.h kRide; the server's word only): subject
//!   `subject(session id)`, value the player's party slot (1-based: the host is 1) while it rides, 0 when it does not. Ledgered, told
//!   to every game, replayed to a late joiner like every other fact. It starts when the server's ride does (main.rs `tick_ride`: the
//!   `Ride` is made, MQ101 below 45 with `--server-carts`) and ends when the server ends its ride: once the story let the players out
//!   (MQ101 54; carts.rs `to_exit_on`, r1126; at 50 with SK_RIDE_TO_EXIT=0: "carts: MQ101 at {stage}: the ride is over (its bodies are
//!   their owners' again)"), where the hitch fact ends too.
//! - the ride's seat table, `shieldkin.ride seats` (a fact while the ride lasts, sent with `shieldkin.ride hitch` and emptied with it):
//!   `<slot> <cart> <x> <y> <z> <yaw>` per slot, the seat in the cart's frame (story.rs `ride_seat`: slot 1 the script's measured seat,
//!   each later slot a free spot of a bed beside its riders; never a rider's seat).
//! `SK_RIDE_SEATS=0` (default on): neither is sent, the ride is as before (slot 1 by its engine, slots 2+ by `ShieldKin.SeatOffset`).

use crate::statepipe::{Out, Pipe, CHARACTER};
use std::collections::BTreeMap;

pub const CLASS: &str = "ride";
/// Slots the seat table names (story.rs `seat` is incremental: a slot's seat does not depend on the party's size).
pub const MAX_SLOTS: usize = 8;

pub fn on() -> bool {
    std::env::var("SK_RIDE_SEATS").map_or(true, |v| v.trim() != "0")
}

/// The fact's subject for the player with this session id (the form a game names its own character's scope by: no reference's id).
pub fn subject(id: u16) -> u32 {
    CHARACTER | id as u32
}

/// The facts the ledger should hold: `slots` is the party in slot order (the host first, then by id: main.rs `story_outcome`'s order).
pub fn desired(on: bool, riding: bool, slots: &[u16]) -> BTreeMap<u32, i32> {
    if !on || !riding {
        return BTreeMap::new();
    }
    slots.iter().enumerate().map(|(k, &id)| (subject(id), k as i32 + 1)).collect()
}

/// Bring the ledger's `ride` facts to `want`: a new or changed seat is set, a fact of a player not in `want` (the ride over, the
/// player gone, a ledger restored from before a restart) goes to 0. Nothing when the ledger agrees.
pub fn reconcile(p: &mut Pipe, want: &BTreeMap<u32, i32>, now: f64) -> (Vec<Out>, Vec<String>) {
    let mut sets: Vec<(u32, i32)> = want.iter().map(|(&s, &v)| (s, v)).collect();
    sets.extend(p.facts_of(CLASS).into_iter().filter(|(s, v)| *v != 0 && !want.contains_key(s)).map(|(s, _)| (s, 0)));
    let (mut out, mut lines) = (Vec::new(), Vec::new());
    for (s, v) in sets {
        let (o, l) = p.set_authority(CLASS, s, v, now, 0, 0);
        out.extend(o);
        if !l.is_empty() {
            lines.push(l);
        }
    }
    (out, lines)
}

/// `shieldkin.ride seats`' payload for the ride whose script seats the player on `vehicle` (None: the switch is off or no such ride).
pub fn table(on: bool, vehicle: u32) -> Option<String> {
    if !on {
        return None;
    }
    let rows: Option<Vec<String>> = (1..=MAX_SLOTS)
        .map(|slot| {
            // (r858, owncarts.rs) with the private carts every slot sits in the conversation cart
            let seat = if crate::owncarts::on() { crate::story::ride_seat_one_cart(vehicle, slot) } else { crate::story::ride_seat(vehicle, slot) };
            seat.map(|(cart, s)| format!("{slot} {cart:08X} {:.2} {:.2} {:.2} {:.2}", s[0], s[1], s[2], s[3]))
        })
        .collect();
    rows.map(|r| r.join(";"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::statepipe::{class_index, AUTHORITY_ONLY};
    use crate::story::{ride_riders, ride_seat};

    const CART: u32 = 0x000B_B970;

    fn pipe() -> Pipe {
        let mut p = Pipe::open(None, 1);
        p.permissive = false;
        p
    }

    fn sets(o: &[Out]) -> Vec<String> {
        o.iter().filter(|o| o.name == "set").map(|o| o.payload.clone()).collect()
    }

    #[test]
    fn three_players_in_the_ride_get_three_distinct_seat_facts_the_host_included() {
        let mut p = pipe();
        // (the host is #2 here: slot 1 is the host's whatever its id)
        let want = desired(true, true, &[2, 1, 3]);
        assert_eq!(want.len(), 3);
        assert_eq!(want.get(&subject(2)), Some(&1), "the host has a seat fact: slot 1");
        let (o, lines) = reconcile(&mut p, &want, 1.0);
        assert_eq!(sets(&o).len(), 3, "{lines:?}");
        assert!(o.iter().all(|o| o.to.is_none()), "told to every game");
        let mut v: Vec<i32> = p.facts_of(CLASS).iter().map(|f| f.1).collect();
        v.sort();
        assert_eq!(v, vec![1, 2, 3]);
        // each slot's seat: its own place, beside the riders (never a rider's seat)
        let seats: Vec<(u32, [f32; 4])> = (1..=3).map(|s| ride_seat(CART, s).unwrap()).collect();
        assert_eq!(seats[0], (CART, [-15.0, -68.0, 173.0, 90.0]), "slot 1: the script's measured seat, facing across the bed");
        for (i, a) in seats.iter().enumerate() {
            for b in &seats[i + 1..] {
                assert!(a.0 != b.0 || (a.1[0] - b.1[0]).hypot(a.1[1] - b.1[1]) >= 25.0, "{a:?} {b:?}");
            }
            for r in ride_riders(a.0) {
                assert!((a.1[0] - r[0]).hypot(a.1[1] - r[1]) >= 25.0, "slot {} at {a:?} is on a rider's seat {r:?}", i + 1);
            }
        }
        // nothing more while nothing changes
        let (o, _) = reconcile(&mut p, &want, 2.0);
        assert!(o.is_empty());
        assert_eq!(class_index(CLASS), Some(20), "state class 20 (StatePipe.h kRide)");
    }

    #[test]
    fn a_late_joiner_is_told_every_seat_and_gets_its_own() {
        let mut p = pipe();
        reconcile(&mut p, &desired(true, true, &[1, 2]), 1.0);
        let r = p.replay();
        let told: Vec<String> = sets(&r).into_iter().filter(|s| s.starts_with("ride ")).collect();
        assert_eq!(told.len(), 2, "{told:?}");
        assert!(told.iter().any(|s| s.starts_with(&format!("ride {:08X} 1 a ", subject(1)))), "{told:?}");
        let (o, _) = reconcile(&mut p, &desired(true, true, &[1, 2, 3]), 2.0);
        assert_eq!(sets(&o).len(), 1, "only the joiner's seat is new");
        assert!(sets(&o)[0].starts_with(&format!("ride {:08X} 3 a ", subject(3))), "{o:?}");
    }

    #[test]
    fn the_facts_end_with_the_ride_and_for_a_player_who_left() {
        let mut p = pipe();
        reconcile(&mut p, &desired(true, true, &[1, 2, 3]), 1.0);
        // #2 leaves: its fact goes to 0, #3 moves up to slot 2 (the slot order is the party's)
        let (o, _) = reconcile(&mut p, &desired(true, true, &[1, 3]), 2.0);
        assert_eq!(sets(&o).len(), 2, "{o:?}");
        assert_eq!(p.fact(CLASS, subject(2)).map(|f| f.0), Some(0));
        assert_eq!(p.fact(CLASS, subject(3)).map(|f| f.0), Some(2));
        // the placing stage: nobody rides
        let (o, _) = reconcile(&mut p, &desired(true, false, &[1, 3]), 3.0);
        assert_eq!(sets(&o).len(), 2);
        assert!(p.facts_of(CLASS).iter().all(|f| f.1 == 0), "{:?}", p.facts_of(CLASS));
        assert!(sets(&p.replay()).iter().filter(|s| s.starts_with("ride ")).all(|s| s.split(' ').nth(2) == Some("0")), "a joiner after the ride is told nobody sits");
        let (o, _) = reconcile(&mut p, &desired(true, false, &[1, 3]), 4.0);
        assert!(o.is_empty());
    }

    #[test]
    fn with_the_switch_off_there_is_no_seat_fact_and_no_table() {
        let mut p = pipe();
        let want = desired(false, true, &[1, 2, 3]);
        assert!(want.is_empty());
        let (o, _) = reconcile(&mut p, &want, 1.0);
        assert!(o.is_empty() && p.facts_of(CLASS).is_empty());
        assert_eq!(table(false, CART), None);
    }

    #[test]
    fn the_seat_table_names_every_slot_once_the_host_first() {
        let t = table(true, CART).expect("MQ101's ride");
        let rows: Vec<Vec<&str>> = t.split(';').map(|r| r.split(' ').collect()).collect();
        assert_eq!(rows.len(), MAX_SLOTS);
        assert_eq!(rows[0], ["1", "000BB970", "-15.00", "-68.00", "173.00", "90.00"]);
        assert!(rows.iter().enumerate().all(|(i, r)| r.len() == 6 && r[0] == (i + 1).to_string()));
        assert_eq!(table(true, 0x1234), None, "no ride there");
    }

    /// (r858, owncarts.rs) With the private carts the whole party sits in the conversation cart: three seats there, apart from each other
    /// and from the riders; slot 1 the script's seat.
    #[test]
    fn with_own_carts_every_slot_sits_in_the_conversation_cart() {
        let seats: Vec<(u32, [f32; 4])> = (1..=3).map(|s| crate::story::ride_seat_one_cart(CART, s).unwrap()).collect();
        assert_eq!(seats[0], (CART, [-15.0, -68.0, 173.0, 90.0]));
        for (i, a) in seats.iter().enumerate() {
            assert_eq!(a.0, CART, "slot {} in the conversation cart", i + 1);
            for b in &seats[i + 1..] {
                assert!((a.1[0] - b.1[0]).hypot(a.1[1] - b.1[1]) >= 25.0, "{a:?} {b:?}");
            }
            for r in ride_riders(a.0) {
                assert!((a.1[0] - r[0]).hypot(a.1[1] - r[1]) >= 25.0, "slot {} at {a:?} is on a rider's seat {r:?}", i + 1);
            }
        }
    }

    #[test]
    fn only_the_server_sets_a_seat() {
        let mut p = pipe();
        assert!(AUTHORITY_ONLY.contains(&CLASS));
        let (o, l) = p.on_change(2, &format!("ride {:08X} 1 p 00000014 0000003C 00000000 1", subject(2)), 1.0, Default::default());
        assert!(l.contains("only the server"), "{l}");
        assert!(o.iter().all(|o| o.name != "set") && p.fact(CLASS, subject(2)).is_none());
    }
}
