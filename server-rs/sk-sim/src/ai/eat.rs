//! Eat: `BGSProcedureEat` and its exec state (docs/re/AI.md 15.2), SkyrimVR.exe 1.4.15.
//!
//! - Func12 0x1404126C0 (SE 27689): on the first update the food comes from parameter 0 (a target: a reference's base,
//!   an object, an object type, the linked reference's base, an alias's base, or the actor's ... per the target type),
//!   with none the leaf fails; parameter 1 ("fake food", true when absent) goes to +0x15; then the on-foot update.
//! - The exec state's update 0x140412DD0 (SE 27700): the decision below. Eating itself is the eat idle (action 0x40,
//!   `AIProcess::SetupSpecialIdle` through SE 38289) with the food as its object; the leaf never succeeds on its own
//!   (the package's tree ends it).
use super::engine_rng::mt_below;
use crate::rng::Rolls;

/// What the food is (the exec state's +0x08 object or +0x10 object type).
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Food {
    Object(u32),
    /// a PTDA object type (TESBoundObject::sub_14043B280 decides what matches it)
    Type(u32),
}

pub trait EatEnv {
    /// sitSleepState
    fn sit_state(&self) -> u8;
    fn pathing(&self) -> bool;
    /// The process' "eating" flag (SE 38854): the eat idle is playing.
    fn eating(&self) -> bool;
    /// The first inventory entry that is `food` (in the inventory's order): the object, or the first whose object
    /// matches the type (0x140412B80).
    fn inventory_food(&self, food: Food) -> Option<u32>;
    /// The default object's fake food list (BGSDefaultObjectManager +0xB0, when set): its forms in order.
    fn fake_food_list(&self) -> Vec<u32>;
    /// An ALCH or an INGR (form types 0x2E, 0x1E).
    fn is_food_form(&self, form: u32) -> bool;
}

#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct EatState {
    /// +0x08: the food object chosen (or given)
    pub food: Option<u32>,
    /// +0x14: a real food item was taken from the inventory
    pub taken: bool,
    /// +0x15: fake food
    pub fake: bool,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum EatStep {
    /// Keep going (the idle plays, or the actor is still walking or getting seated).
    Wait,
    /// The eat idle is playing but the actor walks (not seated): stop the idle and clear the eating flag.
    StopIdle,
    Fail,
    /// Take `food` from the inventory (SE 37937 equips it into the hand) and play the eat idle with it.
    TakeAndEat(u32),
    /// Play the eat idle with `food` (fake: nothing leaves the inventory).
    Eat(u32),
}

/// Func12's start: `object` = parameter 0's food (Object or Type; None = nothing: the leaf fails), `fake` = parameter 1.
pub fn start(object: Option<Food>, fake: Option<bool>) -> (EatState, Option<Food>) {
    let st = EatState { food: match object { Some(Food::Object(o)) => Some(o), _ => None }, taken: false, fake: fake.unwrap_or(true) };
    (st, object)
}

/// 0x140412DD0. `wanted` = what Func12 resolved from parameter 0.
pub fn update(st: &mut EatState, wanted: Option<Food>, env: &dyn EatEnv, rolls: &mut Rolls) -> EatStep {
    if env.eating() {
        // keep eating while standing still or seated (sit state 3); walking stops it
        return if !env.pathing() || env.sit_state() == 3 { EatStep::Wait } else { EatStep::StopIdle };
    }
    let s = env.sit_state();
    if s != 3 && (s != 0 || env.pathing()) {
        return EatStep::Wait;
    }
    if !st.fake && !st.taken {
        let found = wanted.and_then(|f| env.inventory_food(f));
        st.food = found;
        return match found {
            None => EatStep::Fail,
            Some(f) => {
                st.taken = true;
                EatStep::TakeAndEat(f)
            }
        };
    }
    if st.taken {
        return st.food.map_or(EatStep::Fail, EatStep::Eat);
    }
    // fake food: the given object, else a random form of the default list (MT % count), kept only if ALCH or INGR
    let mut food = st.food;
    if food.is_none() {
        let list = env.fake_food_list();
        if !list.is_empty() {
            food = Some(list[mt_below(rolls, list.len() as u32) as usize]);
        }
    }
    let food = food.filter(|&f| env.is_food_form(f));
    st.food = food;
    food.map_or(EatStep::Fail, EatStep::Eat)
}

#[cfg(test)]
mod tests {
    use super::*;

    struct Env {
        state: u8,
        pathing: bool,
        eating: bool,
        inv: Vec<u32>,
        list: Vec<u32>,
    }
    impl EatEnv for Env {
        fn sit_state(&self) -> u8 {
            self.state
        }
        fn pathing(&self) -> bool {
            self.pathing
        }
        fn eating(&self) -> bool {
            self.eating
        }
        fn inventory_food(&self, f: Food) -> Option<u32> {
            match f {
                Food::Object(o) => self.inv.contains(&o).then_some(o),
                Food::Type(_) => self.inv.first().copied(),
            }
        }
        fn fake_food_list(&self) -> Vec<u32> {
            self.list.clone()
        }
        fn is_food_form(&self, f: u32) -> bool {
            f != 0xBAD
        }
    }

    fn rolls() -> Rolls {
        Rolls { seed: 3, entity: 1, stream: crate::rng::stream::AI, tick: 0, n: 0 }
    }

    #[test]
    fn orgnar_eats_fake_food_on_his_lean_marker() {
        // the Eat template's Simultaneous[ Eat(p=01,17), Sit ]: parameter 1 (fake food) absent -> true; no object -> the
        // default fake food list
        let (mut st, wanted) = start(None, None);
        assert!(st.fake);
        let mut e = Env { state: 0, pathing: true, eating: false, inv: vec![], list: vec![0x64B31, 0x64B32, 0x64B33] };
        assert_eq!(update(&mut st, wanted, &e, &mut rolls()), EatStep::Wait, "walking to the bar");
        e.state = 3;
        let mut r = rolls();
        let step = update(&mut st, wanted, &e, &mut r);
        assert!(matches!(step, EatStep::Eat(f) if e.list.contains(&f)), "{step:?}");
        assert_eq!(r.n, 1, "one MT draw for the pick");
        e.eating = true;
        assert_eq!(update(&mut st, wanted, &e, &mut rolls()), EatStep::Wait, "seated and eating: keep going");
        e.state = 0;
        assert_eq!(update(&mut st, wanted, &e, &mut rolls()), EatStep::StopIdle, "walking away stops the idle");
    }

    #[test]
    fn real_food_comes_from_the_inventory_or_fails() {
        let (mut st, wanted) = start(Some(Food::Object(0x64B31)), Some(false));
        let e = Env { state: 0, pathing: false, eating: false, inv: vec![], list: vec![] };
        assert_eq!(update(&mut st, wanted, &e, &mut rolls()), EatStep::Fail);
        let e = Env { inv: vec![0x64B31], ..e };
        let (mut st, wanted) = start(Some(Food::Object(0x64B31)), Some(false));
        assert_eq!(update(&mut st, wanted, &e, &mut rolls()), EatStep::TakeAndEat(0x64B31));
        assert_eq!(update(&mut st, wanted, &e, &mut rolls()), EatStep::Eat(0x64B31), "taken once");
        let (mut st, wanted) = start(Some(Food::Object(0xBAD)), None);
        assert_eq!(update(&mut st, wanted, &e, &mut rolls()), EatStep::Fail, "fake food must be an ALCH or INGR");
    }
}
