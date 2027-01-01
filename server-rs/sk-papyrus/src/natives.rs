//! The natives the server implements (port of Model::BindNatives): quest state, aliases, globals,
//! references and actors the server owns, static world data from the export, and engine-side effects
//! that become *commands* for the game simulating that actor. Bound in the C++ order, so where a name
//! is bound twice the later binding wins there as here.

use super::model::{AnimWatch, Flag, IdleEnd, LosWatch, Model, Relationship, StoryEvent, Timer, PLAYER_REF};
use super::vm::{Handle, NativeCall, NativeResult, Value, Vm};
use super::{hex, lower};
use std::collections::BTreeMap;

/// (mq-run round 132) How long an animated object's graph takes to send "Done" after a script registers for it (natives.rs
/// `RegisterForAnimationEvent`, host.rs `anim_tick`): a stated stand-in (the objects' graphs are not exported).
pub const GRAPH_DONE_SECS: f64 = 2.0;

/// (r1082, 12-27) `ObjectReference.GetLength` of a placed thing: its base's bounds (the record's OBND) along y. Only the bases a script the
/// server runs alone asks it of, read from Skyrim.esm (tools/re/gym_static_export.py, bases.tsv: 0006CF46 -560 -538 -193 617 595 808); no
/// reference of it is scaled. Any other base stays unbound (counted, 0), as before.
pub const LENGTHS: [(u32, f32); 1] = [(0x0006_CF46, 1133.0)]; // DragonTowerHole01, Helgen's tower wall (dragonTowerWallScript)

pub fn length_of(base: u32) -> Option<f32> {
    LENGTHS.iter().find(|x| x.0 == base).map(|x| x.1)
}

/// (mq-run round 248) `TESForm::GetEquippedItemTypeId` 0x140196C20 (SE 0x140186EF0; the condition function GetEquippedItemType 597,
/// 0x1402F0550, and Papyrus Actor.GetEquippedItemType both return it): an object with an equip slot (TESBoundObject 0x140196A90:
/// ARMO, INGR, LIGH, WEAP, ALCH, SHOU or a magic item), else 0. A shield (ARMO 0x1A) 10, a torch (LIGH 0x1F) 11, a weapon its
/// animation type (0 hand to hand, 1 sword, 2 dagger, 3 axe, 4 mace, 5 greatsword, 6 battleaxe/warhammer, 7 bow, 8 staff; 9 and
/// above + 3: a crossbow 12), any other magic item (TESBoundObject 0x1401A5920: spells, scrolls, and whatever else the engine counts) 9,
/// anything else 0.
pub fn equipped_item_type(i: &crate::model::HandItem) -> i32 {
    match i.form_type {
        0x1A => 10,
        0x1F => 11,
        0x29 if i.weapon_anim < 9 => i.weapon_anim as i32,
        0x29 => i.weapon_anim as i32 + 3,
        _ if i.magic => 9,
        _ => 0,
    }
}

/// (mq-run round 302) StartCombat resumes the ground fight of a story dragon the server flies (`Flight::fight`); `SK_STORY_FIGHT_RESUME=0` off.
/// The default of `Model::fight_resume_on` (read once per model, round 308).
pub fn story_fight_resume_on() -> bool {
    std::env::var("SK_STORY_FIGHT_RESUME").map_or(true, |v| v != "0")
}

/// (r633) The player's senses in the story's scripts answered from the server's own state for the party (Actor.HasLOS on the
/// player, ObjectReference.GetDistance): default on; SK_SCRIPT_PARTY_SENSES=0: the old fixed answers (false, 0.0).
pub fn party_senses_on() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var("SK_SCRIPT_PARTY_SENSES").map_or(true, |v| v != "0"))
}

fn self_of(c: &NativeCall) -> u32 {
    c.self_.h.form
}
fn arg_i(c: &NativeCall, k: usize, d: i32) -> i32 {
    c.args.get(k).map_or(d, |a| a.as_int())
}
fn arg_f(c: &NativeCall, k: usize, d: f32) -> f32 {
    c.args.get(k).map_or(d, |a| a.as_float())
}
fn arg_b(c: &NativeCall, k: usize, d: bool) -> bool {
    c.args.get(k).map_or(d, |a| a.truthy())
}
fn arg_ref(c: &NativeCall, k: usize) -> u32 {
    c.args.get(k).filter(|a| a.t == super::vm::T::Object).map_or(0, |a| a.h.form)
}

fn ret(v: Value) -> NativeResult {
    NativeResult::ret(v)
}
fn none() -> NativeResult {
    NativeResult::none()
}

/// An engine-side effect: a command for the game simulating that actor/object, with its arguments.
fn command(name: &str) -> impl Fn(&mut Model, &mut Vm, &mut NativeCall) -> NativeResult + Clone + 'static {
    let n = name.to_string();
    move |m: &mut Model, _: &mut Vm, c: &mut NativeCall| {
        let mut e = format!("cmd {n} {}", hex(self_of(c)));
        for a in &c.args {
            e.push(' ');
            e.push_str(&a.to_text());
        }
        m.events.push(e);
        m.record(c);
        none()
    }
}

/// A player move asked for while a script's fade to black is still going: the seconds until it is fully black (the move waits
/// that long, then runs), or None (no fade going: the move runs now).
pub(crate) fn held_move(fade_black_at: f64, now: f64) -> Option<f64> {
    (fade_black_at > now + 1e-6).then(|| (fade_black_at - now).min(FADE_HOLD_MAX))
}

/// The longest a script's fade to black holds a player move (the engine's own fades are seconds; a script asking for more, or a
/// clock that jumps, must never hold a player for good). Applied when the fade is started and again on every wait.
pub(crate) const FADE_HOLD_MAX: f64 = 10.0;

/// An object value typed by its record (the fallback when the export doesn't know the form).
fn obj(m: &Model, form: u32, fallback: &str) -> Value {
    if form == 0 {
        return Value::none();
    }
    let cls = m.class_of(form);
    Value::obj(Handle::form(form), if cls.is_empty() { fallback } else { &cls })
}

/// A placed reference's base object; the player's is the Player NPC (until the server tracks each
/// player's own race and looks, the plugin's defaults stand in).
fn base_of_ref(m: &Model, r: u32) -> u32 {
    if r == PLAYER_REF || m.world.refs.contains_key(&r) || m.created.contains_key(&r) {
        m.base_of(r)
    } else {
        0
    }
}

fn has_keyword(m: &Model, f: u32, kw: u32) -> bool {
    m.world.keywords.get(&f).is_some_and(|k| k.contains(&kw))
}

/// 0.1 real seconds, in game days at the world clock's timescale (the shortest repeating timer).
fn vm_scale_days(vm: &Vm) -> f64 {
    vm.game_clock().get().scale / 86400.0
}

impl Model {
    pub fn bind_natives(&mut self, vm: &mut Vm) {
        self.bound = true;
        self.clock = Some(vm.clock());
        self.game = Some(vm.game_clock());
        let m = self;

        // ---- Quest: authoritative state lives here ----
        m.bind("Quest.SetStage", |m, vm, c| ret(Value::boolean(m.script_set_stage(vm, self_of(c), arg_i(c, 0, 0)))));
        m.bind("Quest.SetCurrentStageID", |m, vm, c| ret(Value::boolean(m.script_set_stage(vm, self_of(c), arg_i(c, 0, 0)))));
        m.bind("Quest.SetActive", |m, vm, c| {
            if arg_b(c, 0, true) && !m.quests.entry(self_of(c)).or_default().running {
                m.start(vm, self_of(c)); // (making a quest that isn't running active starts it: its start-up stage sets)
            }
            let e = format!("active {}{}", m.name(self_of(c)), if arg_b(c, 0, true) { " on" } else { " off" });
            m.events.push(e);
            none()
        });
        m.bind("Quest.GetStage", |m, _, c| ret(Value::int(m.quests.entry(self_of(c)).or_default().stage)));
        m.bind("Quest.GetCurrentStageID", |m, _, c| ret(Value::int(m.quests.entry(self_of(c)).or_default().stage)));
        m.bind("Quest.GetStageDone", |m, _, c| ret(Value::boolean(m.quests.entry(self_of(c)).or_default().done.contains(&arg_i(c, 0, 0)))));
        m.bind("Quest.IsStageDone", |m, _, c| ret(Value::boolean(m.quests.entry(self_of(c)).or_default().done.contains(&arg_i(c, 0, 0)))));
        m.bind("Quest.IsRunning", |m, _, c| ret(Value::boolean(m.quests.entry(self_of(c)).or_default().running)));
        m.bind("Quest.IsActive", |m, _, c| ret(Value::boolean(m.quests.entry(self_of(c)).or_default().running)));
        m.bind("Quest.IsCompleted", |m, _, c| ret(Value::boolean(m.quests.entry(self_of(c)).or_default().completed)));
        m.bind("Quest.IsStopped", |m, _, c| ret(Value::boolean(!m.quests.entry(self_of(c)).or_default().running)));
        m.bind("Quest.IsStopping", |_, _, _| ret(Value::boolean(false)));
        m.bind("Quest.IsStarting", |_, _, _| ret(Value::boolean(false)));
        m.bind("Quest.Start", |m, vm, c| ret(Value::boolean(m.start(vm, self_of(c)))));
        m.bind("Quest.Stop", |m, vm, c| {
            if !m.stop_quest(vm, self_of(c)) {
                m.quests.entry(self_of(c)).or_default().running = false;
                let e = format!("stop {}", m.name(self_of(c)));
                m.events.push(e);
            }
            m.record(c);
            none()
        });
        m.bind("Quest.Reset", |m, _, c| {
            m.quests.insert(self_of(c), Default::default());
            let e = format!("reset {}", m.name(self_of(c)));
            m.events.push(e);
            none()
        });
        m.bind("Quest.CompleteQuest", |m, _, c| {
            m.quests.entry(self_of(c)).or_default().completed = true;
            let e = format!("complete {}", m.name(self_of(c)));
            m.events.push(e);
            none()
        });
        let objective = |state: &'static str| {
            move |m: &mut Model, _: &mut Vm, c: &mut NativeCall| {
                let i = arg_i(c, 0, 0);
                if arg_b(c, 1, true) {
                    m.quests.entry(self_of(c)).or_default().objectives.insert(i, state.to_string());
                    let e = format!("objective {} {i} {state}", m.name(self_of(c)));
                    m.events.push(e);
                    m.record(c);
                }
                none()
            }
        };
        m.bind("Quest.SetObjectiveDisplayed", objective("displayed"));
        m.bind("Quest.SetObjectiveCompleted", objective("completed"));
        m.bind("Quest.SetObjectiveFailed", objective("failed"));
        let is_objective = |state: &'static str| {
            move |m: &mut Model, _: &mut Vm, c: &mut NativeCall| {
                let o = &m.quests.entry(self_of(c)).or_default().objectives;
                let it = o.get(&arg_i(c, 0, 0));
                ret(Value::boolean(it.is_some_and(|s| s == state || state == "displayed")))
            }
        };
        m.bind("Quest.IsObjectiveDisplayed", is_objective("displayed"));
        m.bind("Quest.IsObjectiveCompleted", is_objective("completed"));
        m.bind("Quest.IsObjectiveFailed", is_objective("failed"));
        for (n, state) in [("Quest.CompleteAllObjectives", "completed"), ("Quest.FailAllObjectives", "failed")] {
            m.bind(n, move |m, _, c| {
                for s in m.quests.entry(self_of(c)).or_default().objectives.values_mut() {
                    if s == "displayed" {
                        *s = state.to_string();
                    }
                }
                let e = format!("objectives {} all {state}", m.name(self_of(c)));
                m.events.push(e);
                m.record(c);
                none()
            });
        }
        m.bind("Quest.GetAlias", |_, _, c| ret(Value::obj(Handle { form: self_of(c), alias: arg_i(c, 0, 0) }, "alias")));
        // ModObjectiveGlobal(float mod, GlobalVariable global, int objective = -1, float target = -1,
        //                    bool countingUp = true, bool completeObjective = true, bool redisplay = true)
        m.bind("Quest.ModObjectiveGlobal", |m, _, c| {
            let g = arg_ref(c, 1);
            *m.globals.entry(g).or_insert(0.0) += arg_f(c, 0, 0.0);
            let obj = arg_i(c, 2, -1);
            let target = arg_f(c, 3, -1.0);
            let v = *m.globals.entry(g).or_insert(0.0);
            let reached = target >= 0.0 && if arg_b(c, 4, true) { v >= target } else { v <= target };
            if reached && obj >= 0 && arg_b(c, 5, true) {
                m.quests.entry(self_of(c)).or_default().objectives.insert(obj, "completed".into());
                let e = format!("objective {} {obj} completed", m.name(self_of(c)));
                m.events.push(e);
                m.record(c);
            }
            ret(Value::boolean(reached))
        });
        m.bind("Quest.UpdateCurrentInstanceGlobal", |_, _, _| ret(Value::boolean(true)));

        // ---- Aliases ----
        m.bind("Alias.GetOwningQuest", |_, _, c| ret(Value::obj(Handle::form(self_of(c)), "quest")));
        m.bind("Alias.GetID", |_, _, c| ret(Value::int(c.self_.h.alias)));
        let get_ref = |ty: &'static str| {
            move |m: &mut Model, _: &mut Vm, c: &mut NativeCall| {
                let r = m.fill(self_of(c), c.self_.h.alias);
                ret(if r != 0 { Value::obj(Handle::form(r), ty) } else { Value::none() })
            }
        };
        m.bind("ReferenceAlias.GetReference", get_ref("objectreference"));
        m.bind("ReferenceAlias.GetRef", get_ref("objectreference"));
        m.bind("ReferenceAlias.GetActorReference", get_ref("actor"));
        m.bind("ReferenceAlias.GetActorRef", get_ref("actor"));
        m.bind("LocationAlias.GetLocation", get_ref("location"));
        m.bind("ReferenceAlias.ForceRefTo", |m, _, c| {
            m.quests.entry(self_of(c)).or_default().fills.insert(c.self_.h.alias, arg_ref(c, 0));
            let e = format!("alias {} {} = {}", m.name(self_of(c)), c.self_.h.alias, hex(arg_ref(c, 0)));
            m.events.push(e);
            none()
        });
        m.bind("LocationAlias.ForceLocationTo", |m, _, c| {
            m.quests.entry(self_of(c)).or_default().fills.insert(c.self_.h.alias, arg_ref(c, 0));
            none()
        });
        let clear = |m: &mut Model, _: &mut Vm, c: &mut NativeCall| {
            m.quests.entry(self_of(c)).or_default().fills.remove(&c.self_.h.alias);
            none()
        };
        m.bind("ReferenceAlias.Clear", clear);
        m.bind("LocationAlias.Clear", clear);
        m.bind("ReferenceAlias.TryToClear", clear);

        // ---- Game / Utility / Debug ----
        m.bind("Game.GetPlayer", |_, _, _| ret(Value::obj(Handle::form(PLAYER_REF), "actor")));
        m.bind("Game.GetForm", |_, _, c| ret(if c.args.is_empty() { Value::none() } else { Value::obj(Handle::form(arg_i(c, 0, 0) as u32), "form") }));
        m.bind("Utility.Wait", |_, _, c| NativeResult { ret: Value::none(), wait: arg_f(c, 0, 0.0) as f64 });
        m.bind("Utility.WaitMenuMode", |_, _, c| NativeResult { ret: Value::none(), wait: arg_f(c, 0, 0.0) as f64 });
        m.bind("Utility.WaitGameTime", |_, vm, c| {
            // the wait is in game time on the world clock: it ends when the shared clock reaches it, even if the clock jumps (a rest)
            vm.game_wait = Some((arg_f(c, 0, 0.0).max(0.0) / 24.0) as f64);
            NativeResult { ret: Value::none(), wait: 0.0 }
        });
        m.bind("Utility.RandomInt", |m, _, c| {
            let (lo, hi) = (arg_i(c, 0, 0), arg_i(c, 1, 100));
            ret(Value::int(if hi > lo { m.rng_int.uniform_int(lo, hi) } else { lo }))
        });
        m.bind("Utility.RandomFloat", |m, _, c| {
            let (lo, hi) = (arg_f(c, 0, 0.0), arg_f(c, 1, 1.0));
            ret(Value::float(if hi > lo { m.rng_float.uniform_float(lo, hi) } else { lo }))
        });
        m.bind("Utility.GetCurrentGameTime", |_, vm, _| ret(Value::float(vm.game_days() as f32)));
        m.bind("Utility.GetCurrentRealTime", |_, vm, _| ret(Value::float(vm.now() as f32)));
        m.bind("Utility.IsInMenuMode", |_, _, _| ret(Value::boolean(false)));
        m.bind("Debug.Trace", |_, _, _| none());
        m.bind("Debug.TraceAndBox", |_, _, _| none());
        m.bind("Debug.Notification", |m, _, c| {
            let e = format!("notify {}", c.args.first().map_or(String::new(), |a| a.to_text()));
            m.events.push(e);
            none()
        });
        m.bind("Debug.MessageBox", |m, _, c| {
            let e = format!("messagebox {}", c.args.first().map_or(String::new(), |a| a.to_text()));
            m.events.push(e);
            none()
        });

        // ---- Globals ----
        m.bind("GlobalVariable.GetValue", |m, _, c| ret(Value::float(m.global_value(self_of(c)).unwrap_or(0.0))));
        m.bind("GlobalVariable.GetValueInt", |m, _, c| ret(Value::int(m.global_value(self_of(c)).unwrap_or(0.0) as i32)));
        m.bind("GlobalVariable.SetValue", |m, _, c| {
            m.globals.insert(self_of(c), arg_f(c, 0, 0.0));
            none()
        });
        m.bind("GlobalVariable.SetValueInt", |m, _, c| {
            m.globals.insert(self_of(c), arg_i(c, 0, 0) as f32);
            none()
        });
        m.bind("GlobalVariable.Mod", |m, _, c| {
            let g = m.globals.entry(self_of(c)).or_insert(0.0);
            *g += arg_f(c, 0, 0.0);
            ret(Value::float(*g))
        });

        // ---- References: state the server owns ----
        for (n, on) in [("ObjectReference.Enable", true), ("ObjectReference.EnableNoWait", true), ("ObjectReference.Disable", false), ("ObjectReference.DisableNoWait", false)] {
            m.bind(n, move |m, _, c| {
                // (mq-run round 152, SK_ENABLE_LOADS) a reference turned on near the party loads: its OnLoad (Model::enable_loads)
                let r = self_of(c);
                if m.refuse_enable(r, on) {
                    return none(); // (r1051, SK_ENABLE_PARENT_REFUSES)
                }
                if on && !m.is_enabled(r) && m.enable_loads.is_some() {
                    if m.party_near(r) {
                        m.enable_loads.get_or_insert_with(Vec::new).push(r);
                    } else if !m.enable_far.contains(&r) {
                        // (mq-run round 153) nobody near: its 3D loads when the party comes (host.rs anim_tick)
                        m.enable_far.push(r);
                    }
                } else if !on {
                    m.enable_far.retain(|&x| x != r);
                }
                let s = m.refs.entry(self_of(c)).or_default();
                (s.enabled, s.switched) = (on, true);
                m.events.push(format!("{}{}", if on { "enable " } else { "disable " }, hex(self_of(c))));
                m.record(c);
                // (its enable children follow, as the engine's do: mq-run round 100, MQ303SetStage160's disable enables Nahkriin)
                m.follow_enable_parent(self_of(c), on, true);
                none()
            });
        }
        m.bind("ObjectReference.IsDisabled", |m, _, c| ret(Value::boolean(!m.refs.entry(self_of(c)).or_default().enabled)));
        m.bind("ObjectReference.IsEnabled", |m, _, c| ret(Value::boolean(m.refs.entry(self_of(c)).or_default().enabled)));
        m.bind("ObjectReference.AddItem", |m, _, c| {
            let n = arg_i(c, 1, 1);
            let have = m.refs.entry(self_of(c)).or_default().items.entry(arg_ref(c, 0)).or_insert(0);
            *have = have.wrapping_add(n);
            m.events.push(format!("additem {} {} x{n}", hex(self_of(c)), hex(arg_ref(c, 0))));
            m.record(c);
            none()
        });
        m.bind("ObjectReference.RemoveItem", |m, _, c| {
            let n = arg_i(c, 1, 1);
            let have = m.refs.entry(self_of(c)).or_default().items.entry(arg_ref(c, 0)).or_insert(0);
            let moved = (*have).min(n);
            *have = have.wrapping_sub(moved);
            let to = arg_ref(c, 3);
            if to != 0 {
                let t = m.refs.entry(to).or_default().items.entry(arg_ref(c, 0)).or_insert(0);
                *t = t.wrapping_add(moved);
            }
            m.events.push(format!("removeitem {} {} x{n}", hex(self_of(c)), hex(arg_ref(c, 0))));
            // (mq-run round 132) from the player: the story takes from the party, a call the server reads (story.rs routes it
            // nowhere; main.rs `story_quest_items` spends a quest item once). MQ303 240's OpenPortal takes the staff 0004DE5B.
            if self_of(c) == PLAYER_REF {
                m.record(c);
            }
            none()
        });
        m.bind("ObjectReference.RemoveAllItems", |m, _, c| {
            let from = std::mem::take(&mut m.refs.entry(self_of(c)).or_default().items);
            let to = arg_ref(c, 0);
            if to != 0 {
                for (&i, &n) in &from {
                    let t = m.refs.entry(to).or_default().items.entry(i).or_insert(0);
                    *t = t.wrapping_add(n);
                }
            }
            m.events.push(format!("removeallitems {}", hex(self_of(c))));
            m.record(c);
            m.refs.entry(self_of(c)).or_default().items.clear();
            none()
        });
        m.bind("ObjectReference.GetItemCount", |m, _, c| ret(Value::int(*m.refs.entry(self_of(c)).or_default().items.entry(arg_ref(c, 0)).or_insert(0))));
        // Actor.GetGoldAmount: the actor's Gold001 (form 0xF) count (Actor::GetGoldAmount 0x1405EFA10 counts the items whose form id is
        // 0xF, `FUN_14019FB10`), from the same inventory GetItemCount reads
        m.bind("Actor.GetGoldAmount", |m, _, c| ret(Value::int(m.refs.get(&self_of(c)).and_then(|r| r.items.get(&0xF)).copied().unwrap_or(0))));
        m.bind("ObjectReference.Lock", |m, _, c| {
            m.refs.entry(self_of(c)).or_default().locked = arg_b(c, 0, true);
            none()
        });
        m.bind("ObjectReference.IsLocked", |m, _, c| ret(Value::boolean(m.refs.entry(self_of(c)).or_default().locked)));
        m.bind("ObjectReference.PlaceAtMe", |m, _, c| {
            let r = m.next_ref;
            m.next_ref = m.next_ref.wrapping_add(1);
            m.created.insert(r, super::model::Created { base: arg_ref(c, 0), at: self_of(c), quest: 0, at_alias: -1 });
            m.refs.entry(r).or_default().enabled = !arg_b(c, 3, false);
            m.events.push(format!("placeatme {} at {} -> {}", hex(arg_ref(c, 0)), hex(self_of(c)), hex(r)));
            // (r975) placed by a script no game runs (`place_told`): an explosion or a hazard, gone by itself, is every game's to show
            if m.place_told.contains(&m.native_root.form) && matches!(m.world.types.get(&arg_ref(c, 0)).map(String::as_str), Some("EXPL" | "HAZD")) {
                m.record(c);
            }
            let cls = m.class_of(r);
            ret(Value::obj(Handle::form(r), &cls))
        });
        m.bind("ObjectReference.Delete", |m, _, c| {
            // (what scripts set on it is gone, and it stays off: a deleted reference is no longer in the world. Removing the record
            // let it read as the plugin places it, enabled where the catalogue has no initially-disabled lines: MQ206 240's
            // Disable + Delete of Alduin 0004424B read back enabled on the game PC's catalogue, mq-run round 76)
            m.refs.insert(self_of(c), crate::model::RefState { enabled: false, switched: true, ..Default::default() });
            m.touch_live();
            // (r1017) of a character a quest made: the server's word to every game (storyfacts.rs `fact_of`)
            if m.is_created(self_of(c)) {
                m.record(c);
            }
            none()
        });
        // (r633) the server's own answer where it knows both places (`Model::script_distance`: the player is the party, its nearest
        // member); before (and with SK_SCRIPT_PARTY_SENSES=0, or a place the server lacks) 0.0. WordWallTriggerScript.StartFX teaches
        // the word only within 200 of its look target (leg 03: Bleak Falls Sanctum's wall 000709D2 wakes the boss 0009BCD6).
        // Scoped as HasLOS below: the player and a target that is no actor (leg 13b's replay: with every distance answered, MQ301's
        // trap leg lost 3 server stages and its NPC census rose; not yet traced which script, so the other distances keep 0.0).
        m.bind("ObjectReference.GetDistance", |m, _, c| {
            let (a, b) = (self_of(c), arg_ref(c, 0));
            let other = if a == PLAYER_REF { b } else { a };
            let actor = |r: u32| r == PLAYER_REF || m.world.types.get(&r).is_some_and(|t| t == "ACHR") || m.world.types.get(&m.base_of(r)).is_some_and(|t| t == "NPC_");
            let scoped = (a == PLAYER_REF) != (b == PLAYER_REF) && !actor(other);
            let d = if party_senses_on() && scoped { m.script_distance(a, b) } else { None };
            ret(Value::float(d.unwrap_or(0.0)))
        });
        // (r1122, SK_MOVE_IF_UNLOADED) MoveToIfUnloaded (objectreference.pex: `if !Is3DLoaded() MoveTo(...)`) is the one caller answered by the
        // party's loaded cells (`Model::move_if_unloaded`); every other script still hears true
        m.bind("ObjectReference.Is3DLoaded", |m, vm, c| {
            let asked = m.move_if_unloaded && !m.party.is_empty() && vm.native_caller().is_some_and(|f| f.to_lowercase().ends_with(".movetoifunloaded"));
            let loaded = !asked || m.body_loaded_3d(self_of(c)).unwrap_or(true);
            if asked {
                m.events.push(format!("MoveToIfUnloaded {}: {}", hex(self_of(c)), if loaded { "a player's game has it loaded: it stays" } else { "no player's game has it loaded: it moves" }));
            }
            ret(Value::boolean(loaded))
        });
        // (r1082) asked only of a base in LENGTHS (model.rs `native`)
        m.bind("ObjectReference.GetLength", |m, _, c| ret(Value::float(length_of(m.base_of(self_of(c))).unwrap_or(0.0))));
        m.bind("Form.GetFormID", |_, _, c| ret(Value::int(self_of(c) as i32)));

        // ---- Actors: state the server owns ----
        m.bind("Actor.IsDead", |m, _, c| ret(Value::boolean(m.refs.entry(self_of(c)).or_default().dead)));
        for n in ["Actor.Kill", "Actor.KillEssential"] {
            m.bind(n, |m, _, c| {
                m.refs.entry(self_of(c)).or_default().dead = true;
                m.events.push(format!("kill {}", hex(self_of(c))));
                none()
            });
        }
        m.bind("Actor.Resurrect", |m, _, c| {
            m.refs.entry(self_of(c)).or_default().dead = false;
            m.fell.remove(&self_of(c)); // (r1181) alive: it walks again
            m.events.push(format!("resurrect {}", hex(self_of(c))));
            none()
        });
        m.bind("Actor.AddToFaction", |m, _, c| {
            m.refs.entry(self_of(c)).or_default().factions.insert(arg_ref(c, 0), 0);
            m.touch_live();
            none()
        });
        // (rank -1: out of it, the engine's own removal (a faction change with rank -1, 0x14019B540), so a faction from the plugin's list
        // is left out too: the phantom's RemoveFromFaction dunPlayerAllyFaction, SF_dunShroudHearthBarrow_Phan_00072210)
        m.bind("Actor.RemoveFromFaction", |m, _, c| {
            m.refs.entry(self_of(c)).or_default().factions.insert(arg_ref(c, 0), -1);
            m.touch_live();
            none()
        });
        m.bind("Actor.SetFactionRank", |m, _, c| {
            m.refs.entry(self_of(c)).or_default().factions.insert(arg_ref(c, 0), arg_i(c, 1, 0));
            m.touch_live();
            none()
        });
        m.bind("Actor.GetFactionRank", |m, _, c| ret(Value::int(m.refs.entry(self_of(c)).or_default().factions.get(&arg_ref(c, 0)).copied().unwrap_or(-2))));
        m.bind("Actor.IsInFaction", |m, _, c| ret(Value::boolean(m.refs.entry(self_of(c)).or_default().factions.get(&arg_ref(c, 0)).is_some_and(|&r| r >= 0))));

        // ---- Update timers (Form, Alias and ActiveMagicEffect all have them) ----
        let timer = |event: &'static str, repeat: bool, game: bool| {
            move |m: &mut Model, vm: &mut Vm, c: &mut NativeCall| {
                let x = arg_f(c, 0, 0.0);
                // std::max(0.0f, x): NaN gives 0. Game-time timers count in game days on the world clock (x is in game hours).
                let secs = (if 0.0 < x { x } else { 0.0 }) as f64 * if game { 1.0 / 24.0 } else { 1.0 };
                // One registration per object, not per script: a quest's stage fragment script (QF_*, which the CK generates and which
                // holds no events) registers, and the OnUpdate is its other script's (MQ202: QF_MQ202's Fragment_2, MQ202QuestScript's
                // OnUpdate; every one of the 80 fragment scripts in Skyrim.esm that registers itself has no OnUpdate). Model::tick sends it
                // to every script on the object.
                let script = c.self_.ty.clone();
                let h = c.self_.h;
                m.timers.retain(|t| !(t.h == h && t.event == event));
                let min = if game { 0.1 * vm_scale_days(vm) } else { 0.1 };
                let interval = if repeat { if secs < min { min } else { secs } } else { 0.0 };
                let base = if game { vm.game_days() } else { vm.now() };
                m.timers.push(Timer { h, script, event: event.to_string(), due: base + secs, interval, game });
                none()
            }
        };
        let untimer = |event: &'static str| {
            move |m: &mut Model, _: &mut Vm, c: &mut NativeCall| {
                let h = c.self_.h;
                m.timers.retain(|t| !(t.h == h && t.event == event));
                none()
            }
        };
        for cls in ["Form", "Alias", "ActiveMagicEffect"] {
            m.bind(&format!("{cls}.RegisterForUpdate"), timer("OnUpdate", true, false));
            m.bind(&format!("{cls}.RegisterForSingleUpdate"), timer("OnUpdate", false, false));
            m.bind(&format!("{cls}.RegisterForUpdateGameTime"), timer("OnUpdateGameTime", true, true));
            m.bind(&format!("{cls}.RegisterForSingleUpdateGameTime"), timer("OnUpdateGameTime", false, true));
            m.bind(&format!("{cls}.UnregisterForUpdate"), untimer("OnUpdate"));
            m.bind(&format!("{cls}.UnregisterForUpdateGameTime"), untimer("OnUpdateGameTime"));
        }

        // ---- Actor values, relationships, essential flags: state the server owns ----
        let av_name = |c: &NativeCall| c.args.first().map_or(String::new(), |a| lower(&a.to_text()));
        for n in ["Actor.GetAV", "Actor.GetActorValue", "Actor.GetBaseAV", "Actor.GetBaseActorValue"] {
            m.bind(n, move |m, _, c| {
                let name = av_name(c);
                let base = if name == "health" || name == "magicka" || name == "stamina" { 100.0 } else { 0.0 };
                ret(Value::float(m.refs.entry(self_of(c)).or_default().av.get(&name).copied().unwrap_or(base)))
            });
        }
        // (mq-run round 92) an actor's health percentage is the server's fight's (Model::health_fraction, fed by main.rs from fights.rs):
        // MQ304TsunScript.OnUpdate sets MQ304 150 below 0.5 and read 1.0 for good. Any other value, or an actor nobody fights: whole.
        for n in ["Actor.GetActorValuePercentage", "Actor.GetAVPercentage"] {
            m.bind(n, move |m, _, c| {
                let f = if av_name(c) == "health" { m.health_fraction.get(&self_of(c)).copied().unwrap_or(1.0) } else { 1.0 };
                ret(Value::float(f))
            });
        }
        let av_set = move |add: bool, sign: f32| {
            move |m: &mut Model, _: &mut Vm, c: &mut NativeCall| {
                let x = arg_f(c, 1, 0.0);
                let v = m.refs.entry(self_of(c)).or_default().av.entry(av_name(c)).or_insert(0.0);
                *v = if add { sign.mul_add(x, *v) } else { x };
                m.touch_live();
                none()
            }
        };
        for n in ["Actor.SetAV", "Actor.SetActorValue", "Actor.ForceAV", "Actor.ForceActorValue"] {
            m.bind(n, av_set(false, 1.0));
        }
        for n in ["Actor.ModAV", "Actor.ModActorValue", "Actor.RestoreAV", "Actor.RestoreActorValue"] {
            m.bind(n, av_set(true, 1.0));
        }
        for n in ["Actor.DamageAV", "Actor.DamageActorValue"] {
            m.bind(n, av_set(true, -1.0));
        }
        m.bind("Actor.SetRelationshipRank", |m, _, c| {
            m.refs.entry(self_of(c)).or_default().relationships.insert(arg_ref(c, 0), arg_i(c, 1, 0));
            none()
        });
        m.bind("Actor.GetRelationshipRank", |m, _, c| ret(Value::int(m.relationship_rank(self_of(c), arg_ref(c, 0)))));
        // Actor.GetBribeAmount: the native 0x140992260 is `FUN_1405EC150` on the actor, the cost GetBribeSuccess compares the gold with
        // (sk-sim conditions.rs `bribe_cost`), over the same environment the dialogue's conditions read
        m.bind("Actor.GetBribeAmount", |m, _, c| {
            let a = self_of(c);
            let env = super::model::ModelEnv::new(m);
            ret(Value::int(sk_sim::ai::conditions::bribe_cost(a, &env) as i32))
        });
        // Essential/protected/invulnerable feed the Story Guardian (shared-story.md).
        for (n, f, what) in [
            ("ActorBase.SetEssential", Flag::Essential, "essential"),
            ("ActorBase.SetProtected", Flag::Protected, "protected"),
            ("ActorBase.SetInvulnerable", Flag::Invulnerable, "invulnerable"),
        ] {
            m.bind(n, move |m, _, c| {
                *m.refs.entry(self_of(c)).or_default().flag(f) = Some(arg_b(c, 0, true));
                m.events.push(format!("{what} {}{}", hex(self_of(c)), if arg_b(c, 0, true) { " on" } else { " off" }));
                none()
            });
        }
        m.bind("ActorBase.IsEssential", |m, _, c| ret(Value::boolean(m.actor_flag(self_of(c), 0x2, Flag::Essential))));
        m.bind("ActorBase.IsProtected", |m, _, c| ret(Value::boolean(m.actor_flag(self_of(c), 0x800, Flag::Protected))));

        // The Story Manager: how quests start other quests. SendStoryEvent(akLoc, akRef1, akRef2, aiValue1,
        // aiValue2) is a script event (SCPT) with the keyword as K1.
        fn story_event(m: &mut Model, vm: &mut Vm, c: &NativeCall) -> bool {
            let mut ev = StoryEvent {
                ty: "SCPT".into(),
                forms: [("K1".to_string(), self_of(c))].into_iter().collect(),
                values: [("V1".to_string(), arg_i(c, 3, 0) as f32), ("V2".to_string(), arg_i(c, 4, 0) as f32)].into_iter().collect::<BTreeMap<_, _>>(),
            };
            for (k, member) in [(0, "L1"), (1, "R1"), (2, "R2")] {
                let f = arg_ref(c, k);
                if f != 0 {
                    ev.forms.insert(member.to_string(), f);
                }
            }
            m.story_events_sent.push(ev.clone());
            let started = m.send_story_event(vm, &ev);
            let mut e = format!("storyevent {}", hex(self_of(c)));
            for (member, &form) in &ev.forms {
                if member != "K1" {
                    e += &format!(" {member}={}", hex(form));
                }
            }
            for &q in &started {
                e += &format!(" -> {}", m.name(q));
            }
            m.events.push(e);
            !started.is_empty()
        }
        m.bind("Keyword.SendStoryEvent", |m, vm, c| {
            story_event(m, vm, c);
            none()
        });
        m.bind("Keyword.SendStoryEventAndWait", |m, vm, c| ret(Value::boolean(story_event(m, vm, c))));

        // ---- Client-side only (logging, input, UI filters, music): nothing for the server to do ----
        for name in [
            "Debug.OpenUserLog", "Debug.CloseUserLog", "Debug.TraceUser", "Debug.TraceStack", "ReferenceAlias.AddInventoryEventFilter",
            "ReferenceAlias.RemoveInventoryEventFilter", "ReferenceAlias.RemoveAllInventoryEventFilters", "ObjectReference.AddInventoryEventFilter",
            "ObjectReference.RemoveAllInventoryEventFilters", "Form.RegisterForAnimationEvent", "Form.UnregisterForAnimationEvent",
            "Form.RegisterForSleep", "Form.UnregisterForSleep", "Form.RegisterForTrackedStatsEvent", "Form.UnregisterForTrackedStatsEvent",
            "Alias.RegisterForSleep", "Alias.RegisterForAnimationEvent", "Alias.UnregisterForAnimationEvent", "Alias.RegisterForTrackedStatsEvent",
        ] {
            m.bind(name, |_, _, _| none());
        }
        m.bind("Game.UsingGamepad", |_, _, _| ret(Value::boolean(false)));
        m.bind("Scene.IsPlaying", |_, _, _| ret(Value::boolean(false)));
        m.bind("Location.IsLoaded", |_, _, _| ret(Value::boolean(false)));

        // ---- Static world data (world_export.py): what the game would read from its records ----
        m.bind("ObjectReference.GetBaseObject", |m, _, c| ret(obj(m, base_of_ref(m, self_of(c)), "Form")));
        m.bind("Actor.GetActorBase", |m, _, c| ret(obj(m, base_of_ref(m, self_of(c)), "ActorBase")));
        m.bind("Actor.GetLeveledActorBase", |m, _, c| ret(obj(m, base_of_ref(m, self_of(c)), "ActorBase")));
        m.bind("ObjectReference.GetParentCell", |m, _, c| {
            let at = m.placed_at(self_of(c));
            let cell = m.world.refs.get(&at).map_or(0, |r| r.cell);
            ret(obj(m, cell, "Cell"))
        });
        m.bind("ObjectReference.GetEditorLocation", |m, _, c| {
            let l = m.editor_location(self_of(c));
            ret(obj(m, l, "Location"))
        });
        // The player's current location is the story's player's: where the last player to change location went (`Model::player_location`,
        // as OnLocationChange: whoever arrives moves the story). Its record's place (the editor location) was what the server said before,
        // so ObjectReference.IsInLocation (a script function over this) counted the party's time in Whiterun as time away: the favours'
        // FavorChangeLocationQuestScript timed out in the games, not on the server (mq-run round 25). Before any change: as before.
        m.bind("ObjectReference.GetCurrentLocation", |m, _, c| {
            let r = self_of(c);
            let mut l = if r == super::model::PLAYER_REF && m.player_location.is_some() { m.player_location.unwrap_or(0) } else { m.editor_location(r) };
            // (r978) a persistent reference is recorded in its worldspace's persistent cell (00000D74), which has no location: the place is the
            // grid cell it stands in, as the engine's loaded reference's parent cell is
            if l == 0 && r != super::model::PLAYER_REF && super::host::ref_grid_location_on() {
                if let Some((space, pos)) = m.ref_place(r).filter(|(s, _)| !m.world.cells.get(s).is_some_and(|c| c.interior)) {
                    l = super::host::location_at(m, space, pos);
                }
            }
            ret(obj(m, l, "Location"))
        });
        m.bind("ObjectReference.GetWorldSpace", |m, _, c| {
            let at = m.placed_at(self_of(c));
            let w = m.world.refs.get(&at).and_then(|r| m.world.cells.get(&r.cell)).map_or(0, |c| c.world);
            ret(obj(m, w, "WorldSpace"))
        });
        m.bind("ObjectReference.GetTriggerObjectCount", |m, _, c| ret(Value::int(m.trigger_counts.get(&self_of(c)).copied().unwrap_or(0) as i32)));
        m.bind("ObjectReference.GetLinkedRef", |m, _, c| {
            let kw = arg_ref(c, 0);
            if let Some(r) = m.world.refs.get(&self_of(c)) {
                if let Some(&(_, target)) = r.links.iter().find(|(k, _)| *k == kw) {
                    return ret(obj(m, target, "ObjectReference"));
                }
            }
            none()
        });
        m.bind("Form.HasKeyword", |m, _, c| {
            let kw = arg_ref(c, 0);
            let base = m.base_of(self_of(c)); // a reference has its base object's keywords
            ret(Value::boolean(has_keyword(m, self_of(c), kw) || (base != self_of(c) && has_keyword(m, base, kw))))
        });
        m.bind("Location.HasKeyword", |m, _, c| ret(Value::boolean(has_keyword(m, self_of(c), arg_ref(c, 0)))));
        m.bind("Location.GetKeywordData", |m, _, c| ret(Value::float(m.keyword_data.get(&(self_of(c), arg_ref(c, 0))).map_or(0.0, |&v| v as f32))));
        m.bind("Location.SetKeywordData", |m, _, c| {
            m.keyword_data.insert((self_of(c), arg_ref(c, 0)), arg_f(c, 1, 0.0) as i32);
            none()
        });
        m.bind("FormList.GetSize", |m, _, c| ret(Value::int(m.world.lists.entry(self_of(c)).or_default().len() as i32)));
        m.bind("FormList.GetAt", |m, _, c| {
            let l = m.world.lists.entry(self_of(c)).or_default();
            let i = arg_i(c, 0, 0);
            let f = if i >= 0 && (i as usize) < l.len() { Some(l[i as usize]) } else { None };
            ret(f.map_or(Value::none(), |f| obj(m, f, "Form")))
        });
        m.bind("FormList.HasForm", |m, _, c| ret(Value::boolean(m.world.lists.entry(self_of(c)).or_default().contains(&arg_ref(c, 0)))));
        m.bind("FormList.Find", |m, _, c| {
            let l = m.world.lists.entry(self_of(c)).or_default();
            ret(Value::int(l.iter().position(|&f| f == arg_ref(c, 0)).map_or(-1, |k| k as i32)))
        });
        m.bind("FormList.AddForm", |m, _, c| {
            m.world.lists.entry(self_of(c)).or_default().push(arg_ref(c, 0));
            none()
        });
        m.bind("FormList.RemoveAddedForm", |m, _, c| {
            let f = arg_ref(c, 0);
            m.world.lists.entry(self_of(c)).or_default().retain(|&x| x != f);
            none()
        });
        m.bind("Actor.GetLevel", |m, _, c| ret(Value::int(m.world.npcs.get(&m.base_of(self_of(c))).map_or(1, |n| n.level.max(1)))));
        m.bind("Actor.GetRace", |m, _, c| {
            let race = m.traits(m.base_of(self_of(c))).map_or(0, |t| t.race);
            ret(obj(m, race, "Race"))
        });
        m.bind("Actor.GetCrimeFaction", |m, _, c| {
            let f = m.world.npcs.get(&m.base_of(self_of(c))).map_or(0, |n| n.crime_faction);
            ret(obj(m, f, "Faction"))
        });
        for (n, axis, angle) in [
            ("ObjectReference.GetPositionX", 0, false),
            ("ObjectReference.GetPositionY", 1, false),
            ("ObjectReference.GetPositionZ", 2, false),
            ("ObjectReference.GetAngleX", 0, true),
            ("ObjectReference.GetAngleY", 1, true),
            ("ObjectReference.GetAngleZ", 2, true),
        ] {
            m.bind(n, move |m, _, c| {
                let at = m.placed_at(self_of(c));
                let v = m.world.refs.get(&at).map_or(0.0, |r| if angle { r.rot[axis] * 57.29578 } else { r.pos[axis] });
                ret(Value::float(v))
            });
        }
        m.bind("ActorBase.IsUnique", |m, _, c| ret(Value::boolean(m.world.npcs.get(&self_of(c)).is_some_and(|n| n.flags & 0x20 != 0))));
        m.bind("ActorBase.GetDeadCount", |m, _, c| {
            let mut n = 0i32;
            for (r, st) in &m.refs {
                if st.dead && m.world.refs.get(r).is_some_and(|w| w.base == self_of(c)) {
                    n += 1;
                }
            }
            ret(Value::int(n))
        });
        m.bind("Cell.IsInterior", |m, _, c| ret(Value::boolean(m.world.cells.get(&self_of(c)).is_some_and(|c| c.interior))));
        m.bind("Cell.IsAttached", |_, _, _| ret(Value::boolean(false))); // no game has it loaded server-side
        m.bind("Location.IsChild", |m, _, c| {
            // is akOther a child of this location?
            let mut l = arg_ref(c, 0);
            let mut depth = 0;
            while depth < 16 && l != 0 {
                l = m.world.parent_location.get(&l).copied().unwrap_or(0);
                if l == self_of(c) {
                    return ret(Value::boolean(true));
                }
                depth += 1;
            }
            ret(Value::boolean(false))
        });
        m.bind("Location.SetCleared", |m, _, c| {
            m.refs.entry(self_of(c)).or_default().cleared = arg_b(c, 0, true);
            m.events.push(format!("cleared {}", hex(self_of(c))));
            none()
        });
        m.bind("Location.IsCleared", |m, _, c| ret(Value::boolean(m.refs.entry(self_of(c)).or_default().cleared)));
        m.bind("Actor.ModFactionRank", |m, _, c| {
            let r = m.refs.entry(self_of(c)).or_default().factions.entry(arg_ref(c, 0)).or_insert(0);
            *r = r.wrapping_add(arg_i(c, 1, 0));
            m.touch_live();
            none()
        });
        m.bind("Game.IsWordUnlocked", |m, _, c| ret(Value::boolean(m.words_unlocked.contains(&arg_ref(c, 0)))));
        m.bind("Game.TeachWord", |m, _, c| {
            if m.teach_unlocks {
                m.words_unlocked.insert(arg_ref(c, 0)); // (before round 328: a taught word is known, not unlocked; model.rs `words_party_on`)
            }
            m.events.push(format!("Game.TeachWord {}", hex(arg_ref(c, 0)))); // in co-op: the whole party learns it
            if super::model::word_calls_on() {
                m.record(c); // (round 114: every game's own player is taught it: Route::Everyone, a static call)
            }
            none()
        });
        m.bind("Game.UnlockWord", |m, vm, c| {
            let word = arg_ref(c, 0);
            m.words_unlocked.insert(word);
            m.events.push(format!("Game.UnlockWord {}", hex(word))); // in co-op: the whole party learns it
            if super::model::word_calls_on() {
                m.record(c);
            }
            if m.words_newly_unlocked.insert(word) {
                // The player has a new voice power: the Story Manager's New Voice Power event (NVPE) with the player (WINewVoicePower01's
                // node conditions run on the player: where they are). Inferred from the data and the gym's order (WINewVoicePower01 0
                // came right after MQ104 90's UnlockWord in batch-1122-2335), not decompiled: the event's other members are not sent.
                let ev = StoryEvent { ty: "NVPE".into(), forms: [("R1".to_string(), super::model::PLAYER_REF)].into_iter().collect(), values: BTreeMap::new() };
                let started = m.send_story_event(vm, &ev);
                let mut e = format!("storyevent NVPE {}", hex(word));
                for &q in &started {
                    e += &format!(" -> {}", m.name(q));
                }
                m.events.push(e);
            }
            none()
        });
        m.bind("ObjectReference.PlaceActorAtMe", |m, _, c| {
            let r = m.next_ref;
            m.next_ref = m.next_ref.wrapping_add(1);
            m.created.insert(r, super::model::Created { base: arg_ref(c, 0), at: self_of(c), quest: 0, at_alias: -1 });
            m.events.push(format!("placeactoratme {} at {} -> {}", hex(arg_ref(c, 0)), hex(self_of(c)), hex(r)));
            ret(Value::obj(Handle::form(r), "actor"))
        });
        // (mq-run round 247) the stage the server's ledger holds (host.rs `destruction_changed`)
        m.bind("ObjectReference.GetCurrentDestructionStage", |m, _, c| ret(Value::int(m.destruction.get(&self_of(c)).copied().unwrap_or(0))));
        m.bind("FormList.Revert", |m, _, c| {
            m.world.lists.entry(self_of(c)).or_default().clear();
            none()
        });
        // Questions only a loaded game can answer; server-side the answer is "not right now".
        for n in [
            "Actor.IsOnMount", "Actor.IsBeingRidden", "Actor.IsAllowedToFly", "ObjectReference.IsInDialogueWithPlayer",
            "Actor.IsEquipped", "ObjectReference.GetAnimationVariableBool", "Actor.IsInCombat", "Actor.IsWeaponDrawn", "Actor.IsSneaking",
            "Actor.IsDetectedBy", "ObjectReference.IsFurnitureInUse", "Actor.IsSwimming", "Actor.IsSprinting", "Actor.IsBleedingOut",
        ] {
            m.bind(n, |_, _, _| ret(Value::boolean(false)));
        }
        // (r633) Actor.HasLOS with the player as the viewer on a target that is no actor (a word wall's look target): a party member
        // sees it by the server's line-of-sight rule (`Model::party_sees`, host.rs `los_tick`'s: an APPROXIMATION, no frustum, no
        // occlusion ray). Before (and SK_SCRIPT_PARTY_SENSES=0) always false, so WordWallTriggerScript.isLooking never held and no
        // word wall's StartFX ran on the server (r631/r633: 000709D2's myEnabler 000493B7 stayed disabled, the Sanctum's boss asleep).
        // An ACTOR target stays false, as before (a scope kept on purpose, not a proven need): the scripts that ask it decide on what
        // the player cannot see behind walls (MQ201's fragment moves Malborn to the party only `if !player.HasLOS(Malborn)`; also
        // MQ101DragonAttack's, MQ202QuestScript, MQ305's), where the range rule without occlusion would answer "seen" through walls.
        // That needs the cell collision's pick rays (createdfoes.rs `Sight`), not wired into the VM yet: the open item of this class.
        // An NPC as the viewer: false, as before (not modelled).
        m.bind("Actor.HasLOS", |m, _, c| {
            let target = arg_ref(c, 0);
            let actor = target == PLAYER_REF || m.world.types.get(&target).is_some_and(|t| t == "ACHR") || m.world.types.get(&m.base_of(target)).is_some_and(|t| t == "NPC_");
            let seen = party_senses_on() && self_of(c) == PLAYER_REF && !actor && m.party_sees(target).unwrap_or(false);
            ret(Value::boolean(seen))
        });
        for n in [
            "Actor.GetEquippedSpell", "Actor.GetCombatTarget", "ObjectReference.GetKey", "Weather.FindWeather", "Weather.GetCurrentWeather",
            "Actor.GetEquippedWeapon", "Actor.GetEquippedShield", "Actor.GetSitState",
        ] {
            m.bind(n, |_, _, _| none());
        }
        m.bind("Math.abs", |_, _, c| ret(Value::float(arg_f(c, 0, 0.0).abs())));
        m.bind("Math.Floor", |_, _, c| ret(Value::int(arg_f(c, 0, 0.0).floor() as i32)));
        m.bind("Math.Ceiling", |_, _, c| ret(Value::int(arg_f(c, 0, 0.0).ceil() as i32)));
        m.bind("Math.sqrt", |_, _, c| ret(Value::float(arg_f(c, 0, 0.0).sqrt())));
        m.bind("Math.pow", |_, _, c| ret(Value::float(arg_f(c, 0, 0.0).powf(arg_f(c, 1, 0.0)))));

        // ---- Engine-side effects: commands for the game simulating that actor/object ----
        for name in COMMANDS {
            m.bind(name, command(name));
        }
        // (r955, 12-22, SK_RACK_TRIGGERS, server-rs racks.rs) MoveToNode was no command at all: a weapon rack's HandleStartingWeapon ran here,
        // its SetMotionType went to every game and its MoveToNode, the next call, was dropped as unbound. Since r888 no game runs that
        // script itself, so no starting weapon was put on its rack (build 458: 000A0E2F on the cellar's floor in the host's game).
        if std::env::var("SK_RACK_TRIGGERS").map_or(true, |v| v.trim() != "0") {
            m.bind("ObjectReference.MoveToNode", command("ObjectReference.MoveToNode"));
        }
        // (mq-run round 159) ObjectReference.SetOpen: still the games' command, and the door's open / close animation now runs on the
        // server too (Model::set_open), where GetOpenState reads it (SprintTrialScene's gate shut: its success box disabled)
        let so = command("ObjectReference.SetOpen");
        m.bind("ObjectReference.SetOpen", move |m, vm, c| {
            m.set_open(self_of(c), arg_b(c, 0, true));
            so(m, vm, c)
        });
        // (mq-run round 324, `Model::act2_vm_owns`) ObjectReference.Activate on a two-state activator: the server's VM flips it
        // (Model::script_activates_two_state: its isOpen, queued in act2_flips for the server's act2 fact) and the command goes to
        // no game (each game's engine would flip it again on top of the fact); on anything else, and with the switch off, the
        // games' command as before. GetOpenState: the model's (Model::open_state), a door's or a two-state activator's; with the
        // switch off it answers 0, the unbound native's answer before. INTERACTION.md section 14: defaultPillarPuzzleLever reads
        // it right after its Activate to set doorOpened.
        let act = command("ObjectReference.Activate");
        m.bind("ObjectReference.Activate", move |m, vm, c| {
            let (me, by) = (self_of(c), arg_ref(c, 0));
            let made = m.created_activate && me != 0 && c.self_.h.alias < 0 && m.created_actor(by).is_some();
            if made && !m.activation_is_blocked(me) {
                m.made_presses.push((by, me)); // (r1021, SK_CREATED_ACTIVATE; blocked: OnActivate only, he does not work it)
            }
            if m.act2_vm_owns && me != 0 && c.self_.h.alias < 0 {
                if let Some(open) = m.script_activates_two_state(me, by) {
                    m.events.push(format!("act2 {} {} by {} (a script's Activate: the server's own flip, no game's command)", hex(me), open as i32, hex(by)));
                    return none();
                }
            }
            // (round 508b) an activator with activate children (leg 08: trigger 000A2452's linked lever 000A1CED, the Ratway gate
            // 000A1CB3 its child): the engine's ActivateRef on the server (host.rs `activate_ref`: children first, flips queued in
            // act2_flips for the server's facts, then its OnActivate here); no game's command (Model::server_activates)
            if me != 0 && c.self_.h.alias < 0 && m.server_activates(me) {
                m.events.push(format!("activate {} by {} (a script's Activate: the server's, children first; no game's command)", hex(me), hex(by)));
                crate::host::activate_ref(m, vm, me, by);
                return none();
            }
            // (r612, Model::script_activate_runs) an activator with scripts of its own and no children (Alftand's stair 000A9FD4,
            // BlackreachDoorScript; MQ105's outro dust): the engine's ActivateRef on the server, its OnActivate on the VM; no game's
            // command. A trap's stays the games' (traps.md).
            if me != 0 && c.self_.h.alias < 0 && m.script_activate_runs_on(me, |n| vm.extends(n, "trapbase") || vm.extends(n, "traptriggerbase")) {
                m.events.push(format!("activate {} by {} (a script's Activate on an activator: its OnActivate on the server; no game's command)", hex(me), hex(by)));
                crate::host::activate_ref(m, vm, me, by);
                return none();
            }
            // (r1021, SK_CREATED_ACTIVATE) by a created character: no game can carry the command out (none has a form of it), so whatever
            // the target is, the server runs it
            if made {
                m.events.push(format!("activate {} by {} (a script's Activate by a created character: the server's; no game's command)", hex(me), hex(by)));
                crate::host::activate_ref(m, vm, me, by);
                return none();
            }
            act(m, vm, c)
        });
        // (r612, Model::activation_blocked) BlockActivation: still the games' command, and kept on the server, where activate_ref
        // reads it (a blocked reference hears OnActivate; its activate children are not walked)
        let ba = command("ObjectReference.BlockActivation");
        m.bind("ObjectReference.BlockActivation", move |m, vm, c| {
            let me = self_of(c);
            if me != 0 {
                if arg_b(c, 0, true) {
                    m.activation_blocked.insert(me);
                } else {
                    m.activation_blocked.remove(&me);
                }
            }
            ba(m, vm, c)
        });
        if m.act2_vm_owns {
            // (bound only with the switch on at the bind: off, it stays an unbound native, counted as one, as before)
            m.bind("ObjectReference.GetOpenState", |m, _, c| ret(Value::int(if m.act2_vm_owns { m.open_state(self_of(c)) as i32 } else { 0 })));
        }
        // Actor.AllowPCDialogue: still the games' command, and now kept on the server too, where talk.rs asks whether the player
        // can talk to the actor at all (Model::talks_to_player; mq-run round 127).
        let apd = command("Actor.AllowPCDialogue");
        m.bind("Actor.AllowPCDialogue", move |m, vm, c| {
            let me = self_of(c);
            if me != 0 {
                m.refs.entry(me).or_default().pc_dialogue = Some(arg_b(c, 0, true));
            }
            apd(m, vm, c)
        });
        // (mq-run round 147) Actor.EquipShout / UnequipShout: still the games' commands, and now kept on the server (Model::equipped_shouts)
        // for an NPC, where GetEquippedShout reads it (MQ105BorriTeachScene phase 26: Wulfgar's Whirlwind Sprint, MQ105 127).
        // SK_STORY_EQUIPPED_SHOUT=0: off (GetEquippedShout None, the condition refused, as before).
        for (name, on) in [("Actor.EquipShout", true), ("Actor.UnequipShout", false)] {
            let cmd = command(name);
            m.bind(name, move |m, vm, c| {
                let (me, shout) = (self_of(c), arg_ref(c, 0));
                if let Some(shouts) = m.equipped_shouts.as_mut().filter(|_| me != 0 && me != PLAYER_REF) {
                    if on {
                        shouts.insert(me, shout);
                    } else if shouts.get(&me) == Some(&shout) {
                        shouts.remove(&me);
                    }
                }
                cmd(m, vm, c)
            });
        }
        // (mq-run round 248) Actor.GetEquippedItemType(aiHand): papyrus 0x140985190 (SE 0x14094AED0) -- hand 0 the left
        // (GetEquippedInLeftHand), 1 the right, any other an error and 0; an actor with no process 0 -- then `equipped_item_type`.
        // MQ101PlayerScript.OnObjectEquipped reads GetEquippedItemType(0) (MQ101 256). `Model::hand_items` (OPEN: not on the wire).
        m.bind("Actor.GetEquippedItemType", |m, _, c| {
            let hand = arg_i(c, 0, -1);
            let item = (hand == 0 || hand == 1).then(|| m.hand_items.get(&self_of(c)).map(|h| h[hand as usize])).flatten();
            ret(Value::int(item.map_or(0, |i| equipped_item_type(&i))))
        });
        m.bind("Actor.GetEquippedShout", |m, _, c| {
            let me = self_of(c);
            match m.equipped_shouts.as_ref().and_then(|s| s.get(&me)).copied() {
                Some(f) if f != 0 => ret(Value::obj(Handle::form(f), "Shout")),
                _ => none(),
            }
        });
        // ObjectReference.MoveTo(akTarget, afXOffset, afYOffset, afZOffset, abMatchRotation) on a reference that is not the player: still
        // the command every game applies, and now also where the server has it (mq-run round 93). Before, only a game's report or a
        // scene's walk moved an NPC on the server, so a script's MoveTo of a story actor no game owns (a puppet) changed nothing there:
        // MQ302 50's MoveToCouncil left Ulfric, Tullius, Elenwen ... in their homes on the server, and CouncilSceneBegin's phase 1
        // Travels to the council's chairs walked from Windhelm and Solitude (hours), so MQ302 60 never came. SK_STORY_MOVETO_PLACE=0: off.
        let mv = command("ObjectReference.MoveTo");
        m.bind("ObjectReference.MoveTo", move |m, vm, c| {
            let (me, dest) = (self_of(c), arg_ref(c, 0));
            if m.moveto_places && me != 0 && me != PLAYER_REF && dest != 0 && dest != me {
                if let Some((space, pos)) = m.ref_place(dest) {
                    let p = [pos[0] + arg_f(c, 1, 0.0), pos[1] + arg_f(c, 2, 0.0), pos[2] + arg_f(c, 3, 0.0)];
                    if m.place_in(me, space, p) {
                        m.events.push(format!("place {} at {} ({:.0}, {:.0}, {:.0}) in {}: a script's MoveTo", hex(me), hex(dest), p[0], p[1], p[2], hex(space)));
                    }
                }
            }
            mv(m, vm, c)
        });
        // (mq-run round 98) A story dragon's flight on the server (Model::flying, flyers.rs `Aloft`): GetFlyingState is the server's
        // state of the flight it runs (0 for any actor it does not fly, the unbound native's answer before); SetAllowFlying(false) grounds
        // it there (MQ301 AdvanceDragonAttackScene(4), stage 180's fragment) and is still the games' command; StopCombat / StopCombatAlarm
        // end its ground fight there (stage 180's fragment) and are still the games' commands. SK_STORY_FLIGHT=0: GetFlyingState 0 always.
        m.bind("Actor.GetFlyingState", |m, _, c| ret(Value::int(if m.flight_on { m.flying_state(self_of(c)) } else { 0 })));
        let allow = command("Actor.SetAllowFlying");
        m.bind("Actor.SetAllowFlying", move |m, vm, c| {
            let me = self_of(c);
            let on = arg_b(c, 0, true);
            // Round 91: when a script grounded it, for GetIsFlying (model.rs `landing`); one binding with round 98's flight (the merge
            // of the two rounds had two, and the later replaced the earlier).
            if on {
                m.landing.remove(&me);
            } else if me != 0 && !m.landing.contains_key(&me) {
                let now = vm.now();
                m.landing.insert(me, now);
            }
            if me != 0 && me != PLAYER_REF {
                if on {
                    if let Some(f) = m.flying.get_mut(&me) {
                        f.allow = true;
                    }
                } else {
                    m.flying.entry(me).or_default().allow = false;
                }
            }
            allow(m, vm, c)
        });
        for name in ["Actor.StopCombat", "Actor.StopCombatAlarm"] {
            let cmd = command(name);
            m.bind(name, move |m, vm, c| {
                if let Some(f) = m.flying.get_mut(&self_of(c)) {
                    f.fight = false;
                }
                cmd(m, vm, c)
            });
        }
        // (mq-run round 302) StartCombat puts a story dragon the server flies back into combat: its ground fight runs again. MQ301's
        // AdvanceDragonAttackScene(4) (the quest's OnUpdate, once he is down) is StopCombatAlarm then StartCombat(player): before, the
        // stop ended the server's ground fight for good, so whether he reached the trap's mouth 00048BB4 (180) hung on where the 5 s
        // OnUpdate fell in his walk (the live test's fell after he was nearly in; a restore at 120 re-phased the timer and he stopped
        // ~230 units short). SK_STORY_FIGHT_RESUME=0: off, as before (the stop held).
        let start = command("Actor.StartCombat");
        m.bind("Actor.StartCombat", move |m, vm, c| {
            if m.fight_resume_on {
                if let Some(f) = m.flying.get_mut(&self_of(c)) {
                    f.fight = true;
                }
            }
            start(m, vm, c)
        });
        // Faction.SetEnemy(akOther, abSelfIsNeutralToOther, abOtherIsNeutralToSelf) / SetAlly(akOther, abSelfIsFriendToOther,
        // abOtherIsFriendToSelf): both directions' reaction (enemy or neutral; ally or friend), kept for the server's hostility (fights.rs)
        // and still sent to the games as a command
        for (n, plain, flagged) in [("Faction.SetEnemy", 1, 0), ("Faction.SetAlly", 2, 3)] {
            let cmd = command(n);
            m.bind(n, move |m, vm, c| {
                let (me, other) = (self_of(c), arg_ref(c, 0));
                if me != 0 && other != 0 {
                    m.faction_reactions.insert((me, other), if arg_b(c, 1, false) { flagged } else { plain });
                    m.faction_reactions.insert((other, me), if arg_b(c, 2, false) { flagged } else { plain });
                    m.touch_live();
                }
                cmd(m, vm, c)
            });
        }
        // A fade to black and the player move behind it (server rule, not decompiled). MQ101 140 fades every player out over
        // 3 s and holds black (VR's FadeOutGameRemain); 150 moves them off the chopping block (PlayerDelayedMoveTo), whose load
        // screen fades back in. The engine has seconds between the two (scene 000AA7DF phase 9 waits for Alduin's perch-shout
        // package, action 123, which the server does not run, so here it ends at once and 140, 150, 160 go out together). A
        // move whose load ends before the fade-out does leaves the game black and held (the Fader Menu never closes): every
        // player stood frozen at the block (batch-1122-1002 all three games; batch-1121-1950 the host only, whose load took
        // 1.5 s where Bjorn's and Freya's took 3 s). So a player move waits until the fade a script started is fully black.
        for n in ["Game.FadeOutGame", "Game.FadeOutGameRemain"] {
            let cmd = command(n);
            m.bind(n, move |m, vm, c| {
                m.fade_black_at = if arg_b(c, 0, false) { vm.now() + ((arg_f(c, 2, 0.0).max(0.0) + arg_f(c, 3, 0.0).max(0.0)) as f64).min(FADE_HOLD_MAX) } else { 0.0 };
                cmd(m, vm, c)
            });
        }
        for n in ["Game.PlayerDelayedMoveTo", "Game.PlayerMoveToFacing"] {
            let cmd = command(n);
            m.bind(n, move |m, vm, c| match held_move(m.fade_black_at, vm.now()) {
                Some(wait) => {
                    vm.again = true;
                    NativeResult { ret: Value::none(), wait }
                }
                None => cmd(m, vm, c),
            });
        }
        // Animation events the server's own idles end with (mq-run round 19, MQ101 42 -> 45): MQ101's ExitCart registers its cart
        // rider alias for "ExitCartEnd" on the rider and plays the rider's exit idle; MQ101CartRiderScript's OnAnimationEvent counts
        // the exits and sets 45 (the driver), 46, 52, 56, 60, 64. The riders are puppets in every game (no game's behaviour graph
        // plays the idle), so no game ever sent the event and scene 0004679B phase 9 (GetStageDone MQ101 45) held for good. The
        // server keeps the registrations (still sent to the games), and an idle a script plays ends after its clip (idles.txt
        // `clip=`): host.rs `anim_tick` sends the registered events of that reference whose name ends in "End" (a stated stand-in:
        // the behaviour graph's end-of-state events are not exported).
        for cls in ["Form", "Alias"] {
            let reg = command(&format!("{cls}.RegisterForAnimationEvent"));
            m.bind(&format!("{cls}.RegisterForAnimationEvent"), move |m, vm, c| {
                let (h, source) = (c.self_.h, arg_ref(c, 0));
                let event = c.args.get(1).map_or(String::new(), |a| a.s.clone());
                // (mq-run round 132) "Done" from a reference that is not an actor: the end of what its graph is playing (a stated
                // stand-in, GRAPH_DONE_SECS after the registration: the graphs of animated objects are not exported). MQ303 200's
                // Fragment_18 closes the Skuldafn portal: FXSkuldafnPortal.OpenPortal(priest, false, false) registers for the Seal
                // 000E6C66's "Done" and stays "busy" until it comes (OnAnimationEvent -> ClosePortal -> "waiting"). No game's graph
                // reaches the server, so 240's OpenPortal(player, true, false) polled "busy" for good: no MyDoor enable, no RemoveItem.
                // (mq-run round 152) "End" from a reference that is not an actor too (SK_GRAPH_END, default on): an animated object's
                // graph reaching the end of what PlayAnimation started. FXGreybeardShoutScript (the word walls' FX) registers its own
                // "End" in OnLoad after PlayAnimation("Play"), and its End enables the wall's WordTrigger (MQ105 255's 000C437E, MQ204 82's
                // 000B39C6). Only an actor's "...End" is an idle's (anim_tick).
                let graph_end = event.eq_ignore_ascii_case("end") && std::env::var("SK_GRAPH_END").map_or(true, |v| v != "0");
                let graph_done = (event.eq_ignore_ascii_case("done") || graph_end) && source != PLAYER_REF && m.world.types.get(&source).is_none_or(|t| t != "ACHR")
                    && std::env::var("SK_GRAPH_DONE").map_or(true, |v| v != "0");
                if graph_done && !m.idle_ends.iter().any(|e| e.actor == source && e.idle == 0) {
                    m.idle_ends.push(IdleEnd { due: vm.now() + GRAPH_DONE_SECS, actor: source, idle: 0 });
                }
                if source != 0 && !m.anim_watches.iter().any(|w| w.h == h && w.source == source && w.event.eq_ignore_ascii_case(&event)) {
                    m.anim_watches.push(AnimWatch { h, source, event });
                }
                reg(m, vm, c);
                ret(Value::boolean(true))
            });
            let unreg = command(&format!("{cls}.UnregisterForAnimationEvent"));
            m.bind(&format!("{cls}.UnregisterForAnimationEvent"), move |m, vm, c| {
                let (h, source) = (c.self_.h, arg_ref(c, 0));
                let event = c.args.get(1).map_or(String::new(), |a| a.s.clone());
                m.anim_watches.retain(|w| !(w.h == h && w.source == source && w.event.eq_ignore_ascii_case(&event)));
                unreg(m, vm, c)
            });
        }
        {
            let play = command("Actor.PlayIdle");
            m.bind("Actor.PlayIdle", move |m, vm, c| {
                let (actor, idle) = (self_of(c), arg_ref(c, 0));
                if let Some(secs) = sk_sim::idles::Idles::installed().idles.get(&idle).and_then(|i| i.clip_secs) {
                    m.idle_ends.retain(|e| e.actor != actor); // (a new idle replaces the one playing)
                    m.idle_ends.push(IdleEnd { due: vm.now() + secs.max(0.0) as f64, actor, idle });
                }
                play(m, vm, c);
                ret(Value::boolean(true))
            });
        }
        // Engine effects whose result the server also keeps: known spells and shouts, the map, ownership.
        for n in ["Actor.AddSpell", "Actor.AddShout", "Actor.RemoveSpell", "Actor.RemoveShout"] {
            let add = n.contains(".Add");
            let cmd = command(n);
            m.bind(n, move |m, vm, c| {
                let st = m.refs.entry(self_of(c)).or_default();
                let f = arg_ref(c, 0);
                if add {
                    st.spells_added.insert(f);
                    st.spells_removed.remove(&f);
                } else {
                    st.spells_removed.insert(f);
                    st.spells_added.remove(&f);
                }
                let mut r = cmd(m, vm, c);
                if add {
                    r.ret = Value::boolean(true); // AddSpell returns whether it was added
                }
                r
            });
        }
        let cmd = command("ObjectReference.AddToMap");
        m.bind("ObjectReference.AddToMap", move |m, vm, c| {
            let st = m.refs.entry(self_of(c)).or_default();
            st.on_map = true;
            st.fast_travel = st.fast_travel || arg_b(c, 0, false);
            cmd(m, vm, c)
        });
        m.bind("ObjectReference.IsMapMarkerVisible", |m, _, c| ret(Value::boolean(m.refs.entry(self_of(c)).or_default().on_map)));
        m.bind("ObjectReference.CanFastTravelToMarker", |m, _, c| ret(Value::boolean(m.refs.entry(self_of(c)).or_default().fast_travel)));
        // (r851) GetDestroyed (203) reads it
        let cmd = command("ObjectReference.SetDestroyed");
        m.bind("ObjectReference.SetDestroyed", move |m, vm, c| {
            m.refs.entry(self_of(c)).or_default().destroyed = arg_b(c, 0, true);
            cmd(m, vm, c)
        });
        // (r966) dragonActorScript's OnInit and OnLoad ask IsGhost, which had no binding: the one native Act 1's quests lacked
        let cmd = command("Actor.SetGhost");
        m.bind("Actor.SetGhost", move |m, vm, c| {
            m.refs.entry(self_of(c)).or_default().ghost = arg_b(c, 0, true);
            cmd(m, vm, c)
        });
        m.bind("Actor.IsGhost", |m, _, c| ret(Value::boolean(m.refs.entry(self_of(c)).or_default().ghost)));
        for n in ["ObjectReference.SetFactionOwner", "ObjectReference.SetActorOwner"] {
            let cmd = command(n);
            m.bind(n, move |m, vm, c| {
                m.refs.entry(self_of(c)).or_default().owner = Some(arg_ref(c, 0));
                cmd(m, vm, c)
            });
        }

        // Line of sight is the simulating game's to observe: record the watch, tell the game; it reports the
        // change and the server delivers OnGainLOS / OnLostLOS.
        for cls in ["Form", "Alias", "ActiveMagicEffect"] {
            let watch = |gain: bool, lost: bool, single: bool, name: &'static str| {
                move |m: &mut Model, _: &mut Vm, c: &mut NativeCall| {
                    m.los_watches.push(LosWatch { h: c.self_.h, script: c.self_.ty.clone(), viewer: arg_ref(c, 0), target: arg_ref(c, 1), gain, lost, single, seen: false });
                    m.events.push(format!("cmd {name} {} {}", hex(arg_ref(c, 0)), hex(arg_ref(c, 1))));
                    none()
                }
            };
            m.bind(&format!("{cls}.RegisterForLOS"), watch(true, true, false, "RegisterForLOS"));
            m.bind(&format!("{cls}.RegisterForSingleLOSGain"), watch(true, false, true, "RegisterForSingleLOSGain"));
            m.bind(&format!("{cls}.RegisterForSingleLOSLost"), watch(false, true, true, "RegisterForSingleLOSLost"));
            m.bind(&format!("{cls}.UnregisterForLOS"), |m, _, c| {
                let (h, v, t) = (c.self_.h, arg_ref(c, 0), arg_ref(c, 1));
                m.los_watches.retain(|w| !(w.h == h && w.viewer == v && w.target == t));
                m.events.push(format!("cmd UnregisterForLOS {} {}", hex(v), hex(t)));
                none()
            });
        }

        // ---- More static world data ----
        m.bind("ActorBase.GetRace", |m, _, c| {
            let race = m.traits(self_of(c)).map_or(0, |t| t.race);
            ret(obj(m, race, "Race"))
        });
        m.bind("ActorBase.GetSex", |m, _, c| ret(Value::int(m.traits(self_of(c)).map_or(-1, |t| (t.flags & 0x1) as i32)))); // 0 male, 1 female (-1: no record)
        m.bind("ObjectReference.GetNthLinkedRef", |m, _, c| {
            // the chain of keyword-less links
            let mut r = self_of(c);
            let mut k = 0;
            while k < arg_i(c, 0, 0) && r != 0 {
                r = m.world.refs.get(&r).and_then(|w| w.links.iter().find(|(kw, _)| *kw == 0)).map_or(0, |&(_, t)| t);
                k += 1;
            }
            ret(obj(m, r, "ObjectReference"))
        });
        for (n, alive) in [("Location.GetRefTypeAliveCount", true), ("Location.GetRefTypeDeadCount", false)] {
            m.bind(n, move |m, _, c| {
                // references in that role in this location (and its children)
                let mut n = 0i32;
                let refs = m.refs_by_ref_type.get(&arg_ref(c, 0)).cloned().unwrap_or_default();
                for r in refs {
                    let l = m.editor_location(r);
                    if !m.in_location(l, self_of(c)) {
                        continue;
                    }
                    let dead = m.refs.get(&r).is_some_and(|s| s.dead);
                    n += (dead != alive) as i32;
                }
                ret(Value::int(n))
            });
        }
        m.bind("Game.GetFormFromFile", |m, _, c| {
            // a plugin-local id -> the runtime form (None if absent)
            const DEFAULT_ORDER: [&str; 5] = ["Skyrim.esm", "Update.esm", "Dawnguard.esm", "HearthFires.esm", "Dragonborn.esm"];
            let order: Vec<String> = if m.world.load_order.is_empty() { DEFAULT_ORDER.iter().map(|s| s.to_string()).collect() } else { m.world.load_order.clone() };
            let file = if c.args.len() > 1 { lower(&c.args[1].to_text()) } else { String::new() };
            for (i, name) in order.iter().enumerate() {
                if lower(name) != file {
                    continue;
                }
                let form = ((i as u32) << 24) | (arg_i(c, 0, 0) as u32 & 0xFF_FFFF);
                return ret(if m.world.types.contains_key(&form) { obj(m, form, "Form") } else { Value::none() });
            }
            none()
        });
        // The server doesn't record thefts yet (games will report them); nothing stolen is the true state.
        m.bind("Faction.GetStolenItemValueNoCrime", |_, _, _| ret(Value::int(0)));
        m.bind("Faction.GetStolenItemValueCrime", |_, _, _| ret(Value::int(0)));

        // Natives that need data newer exports carry (world_export.py): bound only when it's there, so an
        // older export still counts them as unbound rather than answering from nothing.
        if !m.world.relationships.is_empty() {
            fn rel(m: &Model, c: &NativeCall, other: u32, ordered: bool, matches: &dyn Fn(&Relationship) -> bool) -> NativeResult {
                ret(Value::boolean(m.find_relationship(self_of(c), other, ordered, matches).is_some()))
            }
            m.bind("Actor.HasFamilyRelationship", |m, _, c| {
                // (akOther = None: anyone)
                let assoc = &m.world.associations;
                rel(m, c, arg_ref(c, 0), false, &|r| assoc.get(&r.association).is_some_and(|a| a.0 & 0x1 != 0))
            });
            m.bind("Actor.HasParentRelationship", |m, _, c| {
                // this actor is akOther's parent
                if arg_ref(c, 0) == 0 {
                    return ret(Value::boolean(false));
                }
                let assoc = &m.world.associations;
                rel(m, c, arg_ref(c, 0), true, &|r| assoc.get(&r.association).is_some_and(|a| lower(&a.1) == "parentchild"))
            });
            m.bind("Actor.HasAssociation", |m, _, c| {
                // (akAssociation, akOther = None)
                let assoc = arg_ref(c, 0);
                rel(m, c, arg_ref(c, 1), false, &|r| r.association == assoc)
            });
        }
        if !m.world.faction_relations.is_empty() {
            m.bind("Actor.IsHostileToActor", |m, _, c| ret(Value::boolean(m.faction_reaction(self_of(c), arg_ref(c, 0)).unwrap_or(0) == 1)));
        }
        if m.voices {
            m.bind("ObjectReference.GetVoiceType", |m, _, c| {
                let v = m.traits(m.base_of(self_of(c))).map_or(0, |t| t.voice);
                ret(obj(m, v, "VoiceType"))
            });
        }
        if !m.world.values.is_empty() {
            m.bind("Form.GetGoldValue", |m, _, c| ret(Value::int(m.world.values.get(&m.base_of(self_of(c))).copied().unwrap_or(0))));
        }
        // TopicInfo.GetOwningQuest: the quest of the info's topic (dialogue.txt)
        m.bind("TopicInfo.GetOwningQuest", |m, _, c| {
            let q = m.world.info_quests.get(&self_of(c)).copied().unwrap_or(0);
            ret(obj(m, q, "Quest"))
        });
        // Package.GetOwningQuest: the package's owner quest (PACK QNAM, scenes.txt `PF`), else the quest whose alias stack holds it
        // (bindings `AK`): a package fragment's `GetOwningQuest().SetStage(25)` (PF_MQ106DelphineToRoom_0003292A)
        m.bind("Package.GetOwningQuest", |m, _, c| {
            let q = m.package_quest(self_of(c));
            ret(obj(m, q, "Quest"))
        });
        if !m.world.scene_quests.is_empty() {
            m.bind("Scene.GetOwningQuest", |m, _, c| {
                let q = m.world.scene_quests.get(&self_of(c)).copied().unwrap_or(0);
                ret(obj(m, q, "Quest"))
            });
        }
        if !m.world.spells.is_empty() {
            m.bind("Actor.HasSpell", |m, _, c| {
                // the NPC's own spells, plus/minus what scripts changed
                let spell = arg_ref(c, 0);
                if let Some(st) = m.refs.get(&self_of(c)) {
                    if st.spells_added.contains(&spell) {
                        return ret(Value::boolean(true));
                    }
                    if st.spells_removed.contains(&spell) {
                        return ret(Value::boolean(false));
                    }
                }
                let base = m.base_of(self_of(c));
                ret(Value::boolean(m.world.spells.entry(base).or_default().contains(&spell)))
            });
        }
        if !m.world.owners.is_empty() {
            // set by a script, else the reference's, else its cell's
            fn owner(m: &Model, r: u32) -> u32 {
                if let Some(o) = m.refs.get(&r).and_then(|s| s.owner) {
                    return o;
                }
                if let Some(&o) = m.world.owners.get(&r) {
                    return o;
                }
                m.world.refs.get(&r).and_then(|w| m.world.owners.get(&w.cell)).copied().unwrap_or(0)
            }
            m.bind("ObjectReference.GetFactionOwner", |m, _, c| {
                let o = owner(m, self_of(c));
                ret(if m.class_of(o) == "Faction" { obj(m, o, "Faction") } else { Value::none() })
            });
            m.bind("ObjectReference.GetActorOwner", |m, _, c| {
                let o = owner(m, self_of(c));
                ret(if m.class_of(o) == "ActorBase" { obj(m, o, "ActorBase") } else { Value::none() })
            });
        }

        m.bind("Message.Show", |m, _, c| {
            m.events.push(format!("cmd Message.Show {}", hex(self_of(c))));
            m.record(c);
            ret(Value::int(0)) // the first button until players answer through the UI path
        });

        // State the server keeps that the engine needs too (a scene's conditions read globals, packages
        // run on alias fills, ...): each also goes to the games as the same native (PLAN M1).
        for name in MIRRORED {
            let key = lower(name);
            if let Some(f) = m.natives.get(&key).cloned() {
                m.natives.insert(
                    key,
                    std::rc::Rc::new(move |m: &mut Model, vm: &mut Vm, c: &mut NativeCall| {
                        let r = f(m, vm, c);
                        m.record(c);
                        r
                    }),
                );
            }
        }
    }
}

/// Natives the server runs for its own state that also go to the games (see the end of bind_natives).
const MIRRORED: &[&str] = &[
    "GlobalVariable.SetValue",
    "GlobalVariable.SetValueInt",
    "GlobalVariable.Mod",
    "ReferenceAlias.ForceRefTo",
    "ReferenceAlias.Clear",
    "ReferenceAlias.TryToClear",
    "LocationAlias.ForceLocationTo",
    "LocationAlias.Clear",
    "Actor.AddToFaction",
    "Actor.RemoveFromFaction",
    "Actor.SetFactionRank",
    "Actor.ModFactionRank",
    "Actor.SetRelationshipRank",
    "Actor.Resurrect",
    "FormList.AddForm",
    "FormList.RemoveAddedForm",
    "FormList.Revert",
    "Location.SetCleared",
    "Location.SetKeywordData",
    "ObjectReference.AddToMap",
    "ObjectReference.Lock",
    "ObjectReference.Delete",
    "Debug.Notification",
    "Debug.MessageBox",
    "Quest.Start",
    "Quest.Stop",
    "Quest.Reset",
    "Quest.CompleteQuest",
    "Quest.SetActive",
    "Quest.ModObjectiveGlobal",
    "Quest.UpdateCurrentInstanceGlobal",
    // Registrations for engine events (an animation finishing, sleep, inventory changes): the events
    // happen in the games, so the games' own copies of the scripts must be registered to hear them.
    // (Timers, RegisterForUpdate..., stay on the server: both copies would fire.)
    "Form.RegisterForAnimationEvent",
    "Form.UnregisterForAnimationEvent",
    "Form.RegisterForSleep",
    "Form.UnregisterForSleep",
    "Form.RegisterForTrackedStatsEvent",
    "Form.UnregisterForTrackedStatsEvent",
    "Alias.RegisterForSleep",
    "Alias.RegisterForAnimationEvent",
    "Alias.UnregisterForAnimationEvent",
    "Alias.RegisterForTrackedStatsEvent",
    "ReferenceAlias.AddInventoryEventFilter",
    "ReferenceAlias.RemoveInventoryEventFilter",
    "ReferenceAlias.RemoveAllInventoryEventFilters",
    "ObjectReference.AddInventoryEventFilter",
    "ObjectReference.RemoveAllInventoryEventFilters",
];

const COMMANDS: &[&str] = &[
    "Actor.EvaluatePackage", "Actor.StartCombat", "Actor.StopCombat", "Actor.StopCombatAlarm", "Actor.SetGhost", "Actor.SetRestrained",
    "Actor.SetDontMove", "Actor.SetAlert", "Actor.SetPlayerTeammate", "Actor.AllowPCDialogue", "Actor.EquipItem", "Actor.UnequipItem",
    "Actor.SetOutfit", "Actor.AddSpell", "Actor.RemoveSpell", "Actor.SendAssaultAlarm", "Actor.MoveToPackageLocation", "Actor.SetCrimeFaction",
    "Actor.SetUnconscious", "Actor.SetNoBleedoutRecovery", "Actor.ResetHealthAndLimbs", "Actor.DrawWeapon", "Actor.SetExpressionOverride",
    "Actor.ClearExpressionOverride", "Actor.SetLookAt", "Actor.ClearLookAt", "Actor.KeepOffsetFromActor", "Actor.ClearKeepOffsetFromActor",
    "Actor.SendTrespassAlarm", "Actor.SetVehicle", "Actor.DispelAllSpells", "ObjectReference.MoveTo", "ObjectReference.MoveToMyEditorLocation",
    "ObjectReference.AddToMap", "ObjectReference.Activate", "ObjectReference.PlayAnimation", "ObjectReference.PlayAnimationAndWait",
    "ObjectReference.Say", "ObjectReference.SetOpen", "ObjectReference.BlockActivation", "ObjectReference.SetDestroyed",
    "ObjectReference.SetLockLevel", "ObjectReference.SetActorOwner", "ObjectReference.SetFactionOwner", "ObjectReference.KnockAreaEffect",
    "ObjectReference.PushActorAway", "ObjectReference.TranslateTo", "ObjectReference.StopTranslation", "ObjectReference.SetMotionType",
    "ObjectReference.ApplyHavokImpulse", "ObjectReference.PlayGamebryoAnimation", "ObjectReference.SetAnimationVariableBool",
    "ObjectReference.SetAnimationVariableFloat", "ObjectReference.SetAnimationVariableInt", "ObjectReference.CreateDetectionEvent",
    "ObjectReference.InterruptCast", "ObjectReference.SetPosition", "ObjectReference.SetAngle", "ObjectReference.SetScale",
    "ObjectReference.ForceAddRagdollToWorld", "ObjectReference.Reset", "ObjectReference.DamageObject", "ObjectReference.SetNoFavorAllowed",
    "Scene.Start", "Scene.Stop", "Scene.ForceStart", "Faction.SetEnemy", "Faction.SetAlly", "Faction.SetReaction", "Faction.SendAssaultAlarm",
    "Faction.SetPlayerEnemy", "Faction.SetCrimeGold", "Faction.ModCrimeGold", "Faction.SetCrimeGoldViolent", "Faction.PlayerPayCrimeGold",
    "Sound.Play", "Sound.PlayAndWait", "VisualEffect.Play", "VisualEffect.Stop", "EffectShader.Play", "EffectShader.Stop",
    "ImageSpaceModifier.Apply", "ImageSpaceModifier.ApplyCrossFade", "ImageSpaceModifier.Remove", "ImageSpaceModifier.RemoveCrossFade",
    "Weather.ForceActive", "Weather.SetActive", "Weather.ReleaseOverride", "Spell.Cast", "Spell.RemoteCast", "Game.FadeOutGame",
    "Game.ShakeCamera", "Game.ShakeController", "Game.EnableFastTravel", "Game.DisablePlayerControls", "Game.EnablePlayerControls",
    "Game.SetInChargen", "Game.AddAchievement", "Game.IncrementStat", "Game.QueryStat", "Game.ForceThirdPerson", "Game.ForceFirstPerson",
    "Game.AddPerkPoints", "Game.RequestAutoSave", "Game.SetPlayerAIDriven", "Game.TriggerScreenBlood", "Game.PlayBink",
    "Game.SetHudCartMode", "Game.ShowFirstPersonGeometry", "Game.PrecacheCharGen", "Game.PrecacheCharGenClear", "Game.SetCameraTarget",
    "Game.EnableFastTravel", "Game.SetAllowFlyingMountLandingRequests", "Game.ShowRaceMenu", "Message.ResetHelpMessage",
    "Game.ForceFirstPerson", "Debug.SendAnimationEvent", "Actor.PathToReference", "Actor.SetForcedLandingMarker", "Actor.OpenInventory",
    "Actor.ShowBarterMenu", "Actor.SetHeadTracking", "Actor.UnequipAll", "Actor.RemoveFromAllFactions", "Actor.StartSneaking",
    "Actor.SetAttackActorOnSight", "Actor.SetIntimidated", "Actor.ModFavorPoints", "Actor.StartCannibal", "Actor.StartVampireFeed",
    "Actor.SetBribed", "Actor.EnableAI", "Actor.SetCriticalStage", "Actor.MoveToWhenUnloaded", "Actor.SetAlpha", "Actor.PlayIdle",
    "Actor.PlayIdleWithTarget", "Actor.AddPerk", "Actor.RemovePerk", "ObjectReference.IgnoreFriendlyHits", "MusicType.Add",
    "MusicType.Remove", "Actor.SetRace", "Game.IncrementSkill", "Game.IncrementSkillBy", "Actor.SetAllowFlyingEx",
    "Actor.SetHeadTracking", "Actor.StartDeferredKill", "Actor.EndDeferredKill", "Actor.SetDoingFavor", "Actor.ShowGiftMenu",
    "Actor.UnLockOwnedDoorsInCell", "Actor.SetNotShowOnStealthMeter", "Cell.Reset", "Cell.SetPublic", "Cell.SetFactionOwner",
    "Cell.SetActorOwner", "Sound.StopInstance", "Message.ShowAsHelpMessage", "Actor.DispelSpell", "ImageSpaceModifier.PopTo",
    "Actor.AllowBleedoutDialogue", "Game.SetBeastForm", "Actor.PlaySubGraphAnimation", "Game.SetPlayerReportCrime",
    "Game.PlayerMoveToFacing", "Actor.EquipShout", "Actor.UnequipShout", "Game.PlayerAttachToActor", "Game.FadeOutGameRemain",
    "LeveledItem.AddForm", "LeveledActor.AddForm", "Actor.EquipSpell", "Actor.UnequipSpell", "Game.SetSittingRotation",
    "Game.ForceFirstPerson", "Actor.ClearArrested", "Actor.SetPlayerResistingArrest", "Cell.SetFogPlanes", "Cell.SetFogColor",
    "Game.ClearTempEffects", "Game.PlayerDelayedMoveTo", "Game.PlayerFollowActor", "Game.ClearPrison", "Game.HideTitleSequenceMenu",
    "Game.ShowTitleSequenceMenu", "Game.StartTitleSequence", "Game.PlayerAllowUpdateHmd", "Game.PlayerQuickExitCart", "Game.RequestSave",
    "Game.SendWereWolfTransformation", "Game.VRFadeOutGame", "ShaderParticleGeometry.Apply", "ShaderParticleGeometry.Remove",
    "Scene.SetPhase", "Spell.Preload", "Actor.AttachAshPile", "Actor.DoCombatSpellApply", "Actor.SetSubGraphFloatVariable",
    "Faction.SendPlayerToJail", "ObjectReference.ClearDestruction", "ObjectReference.TetherToHorse",
    "ObjectReference.SetActorCause", // (r975) who a trap's blast is blamed on: each game's copy of the blast
    // the player's skill use and shout cooldown (a dialogue fragment's: Speech for a persuasion, the Greybeards' lessons): its game's
    "Game.AdvanceSkill", "Actor.SetVoiceRecoveryTime",
];

#[cfg(test)]
mod equipped_item_type_tests {
    use super::equipped_item_type;
    use crate::model::HandItem;

    #[test]
    fn round248_get_equipped_item_type_is_the_engines_table() {
        let w = |a: u8| HandItem { form_type: 0x29, weapon_anim: a, magic: false };
        assert_eq!((0..9).map(|a| equipped_item_type(&w(a))).collect::<Vec<_>>(), (0..9).collect::<Vec<_>>(), "a weapon: its animation type");
        assert_eq!(equipped_item_type(&w(9)), 12, "a crossbow: 9 + 3");
        assert_eq!(equipped_item_type(&HandItem { form_type: 0x1A, ..Default::default() }), 10, "a shield");
        assert_eq!(equipped_item_type(&HandItem { form_type: 0x1F, ..Default::default() }), 11, "a torch");
        assert_eq!(equipped_item_type(&HandItem { form_type: 0x16, weapon_anim: 0, magic: true }), 9, "a spell");
        assert_eq!(equipped_item_type(&HandItem::default()), 0, "nothing in the hand (fists)");
        assert_eq!(equipped_item_type(&HandItem { form_type: 0x20, ..Default::default() }), 0, "a misc item has no equip slot");
    }
}
