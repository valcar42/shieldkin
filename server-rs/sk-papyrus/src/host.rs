//! The world host: what the deterministic sim reports becomes script events, and what the scripts ask of the world becomes
//! sim inputs. The sim (sk-sim) orders and decides the physical facts (a body crossed into a trigger volume, a player
//! pressed activate on an activator); the scripts decide what those mean (the original compiled Papyrus, run by this
//! crate's VM); the host is the seam, so the live server and the model gym run the same one.
//!
//! - `Activated { target, by }` is ActivateRef's `OnActivate(akActionRef)` sent to every script on the activator's
//!   reference and its base (docs/re/INTERACTION.md section 3: "OnActivate is sent; then the base form's Activate").
//! - `Trigger { volume, who, enter }` is `OnTriggerEnter` / `OnTriggerLeave(akActionRef)` on the volume's scripts. Every
//!   player's body is `Game.GetPlayer()` (the reference 0x14) to the scripts, as in each player's own game: which player
//!   stood in the box is the sim's event, not the script's to ask.
//! - `Struck { target, by, source }` is `OnHit(akAggressor, akSource, akProjectile, abPowerAttack, abSneakAttack,
//!   abBashAttack, abHitBlocked)` on the struck reference's scripts: the aggressor's reference (the player for any
//!   player), the spell as the source, no projectile (the sim's cones carry none), the four flags false (a spell's).
//!   MQ204's fog wall (`MQ204ShoutTrigger`) turns its fog off and sets stage 90 when akSource is VoiceClearSkies1..3.
//! - A script's `Enable` / `Disable` / `SetOpen` / `Lock` on a reference the sim holds an entity for come back as server
//!   inputs (`InputKind::Flag`), so the next tick of every game shows them; `Activate` on an activator is delivered to its
//!   scripts as an activation (a script's own, with the activator it names). What the host does not map (an animation
//!   played, a sound, a scene started, a reference moved) stays a command in the model for the caller to route as the live
//!   server routes it.
//!
//! Not decompiled, so not done here: a script activating a *door* (the toggle's animation window and the load door's fade
//! belong to ActivateRef's default processing for a script-sent activation), the animation events scripts wait for
//! (`PlayAnimationAndWait`), and the trigger volumes' own overlap test (sk-sim zones.rs says what is provisional). (r737: a door
//! activated by a non-actor, its activate parent, is decompiled now (INTERACTION.md 3.1) and `activate_ref` moves such a door child
//! (SK_DOOR_CHILDREN, productionized by r760); an actor's or a script's own Activate of a door is still not done here.)

use super::model::{CellData, Command, Model, Ref, StoryEvent, WorldData, PLAYER_REF};
use std::rc::Rc;
use std::collections::{BTreeMap, BTreeSet};
use super::vm::{Handle, Value, Vm};
use sk_sim::features::combat::ev::Struck;
use sk_sim::features::items::ev::{Equipped, ItemAdded};
use sk_sim::features::zones::ev::Trigger;
use sk_sim::input::{EventKind, InputKind};
use sk_sim::state::{flag, EntityId, State};

fn obj(form: u32) -> Value {
    Value::obj(Handle::form(form), "ObjectReference")
}

fn entity_of(state: &State, form: u32) -> Option<EntityId> {
    state.entities.values().find(|e| e.form == form && form != 0 && form != PLAYER_REF).map(|e| e.id)
}

/// Which cells the players occupy: a cell's scripted references hear OnLoad and OnCellAttach when the first player is in it and OnCellDetach when
/// the last has left (the sim's zones say where each player is: `zones.cells`). The engine's own attach follows the grid, loads 3D and fires these for
/// each reference; its exact order was not decompiled (the strings are registered by FUN_140960580 / FUN_1409624e0, the senders were not traced): here
/// OnLoad, then OnCellAttach, per reference ascending; at the first sync with players already in a cell they attach too. OnReset (a cell's respawn
/// cycle) is not sent.
#[derive(Clone, Default)]
pub struct CellWatch {
    occupied: std::collections::BTreeSet<u32>,
}

/// One host tick's bookkeeping for the scripts, to call BEFORE `deliver`ing this tick's events: the trigger volumes' counts (GetTriggerObjectCount),
/// the cell attaches and detaches.
pub fn sync(model: &mut Model, vm: &mut Vm, state: &State, watch: &mut CellWatch) {
    model.trigger_counts.clear();
    for (vid, inside) in &state.ext.zones.inside {
        if let Some(e) = state.entities.get(vid) {
            model.trigger_counts.insert(e.form, inside.len() as u32);
        }
    }
    let now: std::collections::BTreeSet<u32> =
        state.entities.values().filter(|e| e.kind == sk_sim::Kind::Player).map(|e| state.ext.zones.cell_of(e.id)).filter(|c| *c != 0).collect();
    let attach: Vec<u32> = now.difference(&watch.occupied).copied().collect();
    let detach: Vec<u32> = watch.occupied.difference(&now).copied().collect();
    watch.occupied = now;
    for c in attach {
        let refs: Vec<u32> = model.world.cell_scripted.get(&c).cloned().unwrap_or_default();
        for r in refs {
            // (round 187) a reference whose own scripts heard this load already from the party's cell load (`cell_load_except`) hears
            // it on its aliases only: the engine's OnLoad is once per load of its 3D
            if model.own_loaded.insert(r) || !ref_onload_on() {
                send_all(model, vm, r, "OnLoad", Vec::new());
                send_all(model, vm, r, "OnCellAttach", Vec::new());
            } else {
                for ev in ["OnLoad", "OnCellAttach"] {
                    for h in alias_handles(model, r) {
                        vm.send_event(model, h, ev, Vec::new());
                    }
                }
            }
        }
    }
    for c in detach {
        let refs: Vec<u32> = model.world.cell_scripted.get(&c).cloned().unwrap_or_default();
        for r in refs {
            model.own_loaded.remove(&r);
            send_all(model, vm, r, "OnCellDetach", Vec::new());
        }
    }
}

/// (mq-run round 187) A reference's own scripts hear OnLoad and OnCellAttach when the party's cell load reaches it (and OnCellDetach /
/// OnUnload when it unloads), as the engine sends them when its 3D loads with the cell: before, only its aliases' scripts did, outside
/// the sim's region. MQ203PuzzleRingScript's OnLoad sets up the blood seal's controller (`mainScript`), which its OnActivate reads for
/// MQ203 180. SK_REF_ONLOAD=0: off (aliases only, as before).
pub fn ref_onload_on() -> bool {
    std::env::var("SK_REF_ONLOAD").map_or(true, |v| v != "0")
}

/// An exterior grid cell's side (units): a reference at (x, y) is in grid cell (floor(x / 4096), floor(y / 4096)).
pub const GRID: f32 = 4096.0;

/// A cell loaded around a player (the server's grid, main.rs `cells_of_players`): `OnCellLoad` on the scripts of every reference in
/// it and on their aliases' (the engine sends it when the reference's parent cell has loaded: MQ101's lead horses' aliases 114 and 115,
/// MQ101StartingCellLoadRegisterScript, count their cells in and set MQ101 12, "Wait for cell to load" in MQ101Scene1). `grid` is the
/// exterior grid cell of worldspace `space`; None: `space` is an interior cell, all of it. A reference is where the server knows it
/// is (`ref_place`: moved by a script, else placed). Returns how many references heard it.
pub fn cell_load(model: &mut Model, vm: &mut Vm, space: u32, grid: Option<(i32, i32)>) -> usize {
    cell_load_except(model, vm, space, grid, &mut std::collections::BTreeSet::new())
}

/// `cell_load` for the listeners not in `heard` (a reference's own scripts, `Handle::form`, and each of its aliases), each added to it: a
/// load heard again a moment later reaches only an alias filled since (cellload.rs `RACE_S`; MQ101's lead horses have scripts of their
/// own, which heard the load before their aliases were filled).
pub fn cell_load_except(model: &mut Model, vm: &mut Vm, space: u32, grid: Option<(i32, i32)>, heard: &mut std::collections::BTreeSet<Handle>) -> usize {
    let refs = cell_load_refs(model, space, grid);
    let mut n = 0;
    // (round 459) every reference's aliases from one pass over the running quests (`alias_index`), not one pass per reference: a story
    // step re-hears each recent load (main.rs `rehear_cell_loads`), ~16% of a travelling party's server time. Read again after any event
    // was sent (a script it ran may have filled or started something); SK_PASS_VERIFY=1 checks each lookup against `alias_handles`.
    let mut index: Option<BTreeMap<u32, Vec<Handle>>> = None;
    for &r in &refs {
        let ix = index.get_or_insert_with(|| if cell_load_lean() { alias_index_of(model, Some(&refs)) } else { alias_index(model) });
        let aliases = ix.get(&r).map_or(&[][..], |v| v.as_slice());
        if crate::vm::verify_var_marks() {
            assert_eq!(aliases, alias_handles(model, r).as_slice(), "SK_PASS_VERIFY: cell_load_except's alias index for {r:08X} is stale");
        }
        let listeners: Vec<Handle> = std::iter::once(Handle::form(r)).chain(aliases.iter().copied()).filter(|h| !heard.contains(h)).collect();
        n += usize::from(!listeners.is_empty());
        if !listeners.is_empty() {
            index = None;
        }
        for h in listeners {
            heard.insert(h);
            vm.send_event(model, h, "OnCellLoad", Vec::new());
            if h.alias >= 0 {
                // (the reference's 3D and its cell attach with the load: a quest alias's scripts hear them too, as WEAliasScript counts its
                // loaded aliases in for its quest's stop: `cell_unload`)
                for ev in ["OnLoad", "OnCellAttach", "OnAttachedToCell"] {
                    vm.send_event(model, h, ev, Vec::new());
                }
            } else if ref_onload_on() && model.is_enabled(r) && model.own_loaded.insert(r) {
                // (round 187) and the reference's own scripts, once per load (`ref_onload_on`); a disabled reference has no 3D and hears
                // nothing (its OnLoad comes when a script enables it: `enable_loads`, `anim_tick`)
                for ev in ["OnLoad", "OnCellAttach"] {
                    vm.send_event(model, h, ev, Vec::new());
                }
            }
        }
    }
    n
}

/// (r952) `SK_CELL_LOAD_LEAN` (default on; `0`: off): a cell's load places the story's references first and keeps those in the cell, instead of
/// making a set of all of them and an index of every running quest's aliases for each of a first pose's 25 cells (85-95 ms of one pass on the
/// quiet game PC). The references reached, their order and what each hears are the same (asserted on every load of a replay-profile
/// build, the leg replays among them: `cell_load_refs`, `scripted_inside`; the index under SK_PASS_VERIFY).
pub fn cell_load_lean() -> bool {
    match CELL_LOAD_LEAN.load(std::sync::atomic::Ordering::Relaxed) {
        1 => false,
        2 => true,
        _ => {
            // (r952, 12-22) default on; `0`: the old per-cell set and alias index.
            let on = std::env::var("SK_CELL_LOAD_LEAN").map_or(true, |v| v.trim() != "0");
            CELL_LOAD_LEAN.store(1 + on as u8, std::sync::atomic::Ordering::Relaxed);
            on
        }
    }
}
static CELL_LOAD_LEAN: std::sync::atomic::AtomicU8 = std::sync::atomic::AtomicU8::new(0);
/// (tests) force `cell_load_lean`.
pub fn set_cell_load_lean(on: bool) {
    CELL_LOAD_LEAN.store(1 + on as u8, std::sync::atomic::Ordering::Relaxed);
}

/// (r978) `SK_REF_GRID_LOCATION`: GetCurrentLocation of a persistent exterior reference is its grid cell's location (natives.rs; before: None).
pub fn ref_grid_location_on() -> bool {
    static ENV: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    match REF_GRID_LOCATION.load(std::sync::atomic::Ordering::Relaxed) {
        1 => false,
        2 => true,
        // (r978, 12-23) default on; `0`: off, None as before
        _ => *ENV.get_or_init(|| std::env::var("SK_REF_GRID_LOCATION").map_or(true, |v| v.trim() != "0")),
    }
}
static REF_GRID_LOCATION: std::sync::atomic::AtomicU8 = std::sync::atomic::AtomicU8::new(0);
/// (r978, tests) force `ref_grid_location_on` (None: the environment's).
pub fn set_ref_grid_location(v: Option<bool>) {
    REF_GRID_LOCATION.store(match v { None => 0, Some(false) => 1, Some(true) => 2 }, std::sync::atomic::Ordering::Relaxed);
}

/// The references a load of (`space`, `grid`) reaches, ascending (`cell_load_except` sends to each in this order): the scripted
/// references there now (`scripted_inside`), and the running quests' filled and forced alias references there.
pub(crate) fn cell_load_refs(model: &mut Model, space: u32, grid: Option<(i32, i32)>) -> Vec<u32> {
    let mut refs: std::collections::BTreeSet<u32> = scripted_inside(model, space, grid);
    if cell_load_lean() {
        // (r952: the same references, each placed before it is kept: a load's square holds a few, the story's aliases are thousands)
        let mut all: Vec<u32> = Vec::new();
        for (q, qs) in model.quests.iter().filter(|(_, qs)| qs.running) {
            all.extend(qs.fills.values().copied());
            all.extend(model.bindings.get(q).into_iter().flat_map(|b| b.forced_refs.values().copied()));
        }
        // (r1039) `ref_place` reads four maps of the whole world for each of them, for each of a first pose's 25 squares: one whose own
        // position is in another square is out on that alone. A placed one's square is kept with the index (its `world.refs`' own: a
        // changed map is a new index, `scripted_inside` above made it current)
        let mut squares = std::mem::take(&mut model.scripted_index.squares);
        let m: &Model = model;
        refs.extend(all.into_iter().filter(|&r| {
            let elsewhere = grid.is_some_and(|g| match m.ref_pos.get(&r) {
                Some(p) => square(p) != g,
                None => squares.entry(r).or_insert_with(|| m.world.refs.get(&r).map(|x| square(&x.pos))).is_some_and(|s| s != g),
            });
            r != 0 && r != PLAYER_REF && !elsewhere && in_load(m, r, space, grid)
        }));
        model.scripted_index.squares = squares;
        let refs: Vec<u32> = refs.into_iter().collect(); // (`scripted_inside`'s are placed already)
        if cfg!(debug_assertions) && scripted_check_due() {
            let scripted = scripted_inside(model, space, grid);
            assert_eq!(refs, cell_load_refs_all(model, scripted, space, grid), "SK_CELL_LOAD_LEAN: the load of {space:08X} {grid:?} reaches the same references");
        }
        return refs;
    }
    cell_load_refs_all(model, refs, space, grid)
}

fn cell_load_refs_all(model: &Model, mut refs: std::collections::BTreeSet<u32>, space: u32, grid: Option<(i32, i32)>) -> Vec<u32> {
    // a reference with no script of its own whose alias has one (the alias scripts hear its events: `send_all`)
    for (_, qs) in model.quests.iter().filter(|(_, qs)| qs.running) {
        refs.extend(qs.fills.values().copied().filter(|&r| r != 0 && r != PLAYER_REF));
    }
    for (&q, b) in model.bindings.iter() {
        if model.quests.get(&q).is_some_and(|qs| qs.running) {
            refs.extend(b.forced_refs.values().copied().filter(|&r| r != 0 && r != PLAYER_REF));
        }
    }
    refs.into_iter().filter(|&r| in_load(model, r, space, grid)).collect()
}

/// The exterior grid square of a position.
fn square(p: &[f32; 3]) -> (i32, i32) {
    ((p[0] / GRID).floor() as i32, (p[1] / GRID).floor() as i32)
}

/// Whether reference `r` is in `space` (and in exterior grid cell `grid`, when given) where the server knows it is (`ref_place`).
fn in_load(m: &Model, r: u32, space: u32, grid: Option<(i32, i32)>) -> bool {
    m.ref_place(r).is_some_and(|(s, p)| s == space && grid.is_none_or(|(gx, gy)| (p[0] / GRID).floor() as i32 == gx && (p[1] / GRID).floor() as i32 == gy))
}

/// (mq-run round 168) The scripted references (`cell_scripted`, every cell) by the place they were put in the world (`world.refs`'
/// cell and position, the cell's space from `world.cells`): space -> exterior grid square -> references. A load looks up its own
/// space (and square) instead of placing every scripted reference in the world (round 165: ~70% of mq206_vision's time).
///
/// Exact whatever changes after it was built: it holds clones of the three `Rc` maps it was built from, so any change to one makes a
/// different map (`Rc::make_mut` copies a shared map; the type allows no other change) and the next load rebuilds the index; a
/// reference the server moved (`ref_pos` / `ref_cell`) is placed again where it is now, one by one. Debug builds and the replay
/// profile check every load against the full scan (`scripted_inside_scan`), run again whenever its inputs changed since it last
/// answered that load (the index's maps are rebuilt into a new index, which starts with no answers; `ref_pos` and `ref_cell` compared).
#[derive(Clone, Default)]
pub struct ScriptedIndex {
    built_from: Option<(Rc<BTreeMap<u32, Ref>>, Rc<BTreeMap<u32, CellData>>, Rc<BTreeMap<u32, Vec<u32>>>)>,
    by_space: BTreeMap<u32, BTreeMap<(i32, i32), Vec<u32>>>,
    all: std::collections::BTreeSet<u32>,
    /// (r1039) the square a reference was placed in (`world.refs`; None: no placed reference), as asked: looked up, never walked
    squares: std::collections::HashMap<u32, Option<(i32, i32)>>,
    /// (debug builds) the full scan's answers so far, with the `ref_pos` and `ref_cell` they were for: by (space, grid)
    checked: ScanAnswers,
}

type ScanAnswers = BTreeMap<(u32, Option<(i32, i32)>), (BTreeMap<u32, [f32; 3]>, BTreeMap<u32, u32>, std::collections::BTreeSet<u32>)>;

impl ScriptedIndex {
    fn current(&self, w: &WorldData) -> bool {
        self.built_from.as_ref().is_some_and(|(r, c, s)| Rc::ptr_eq(r, &w.refs) && Rc::ptr_eq(c, &w.cells) && Rc::ptr_eq(s, &w.cell_scripted))
    }

    fn build(w: &WorldData) -> ScriptedIndex {
        let mut ix = ScriptedIndex { built_from: Some((w.refs.clone(), w.cells.clone(), w.cell_scripted.clone())), ..Default::default() };
        for &r in w.cell_scripted.values().flatten() {
            if !ix.all.insert(r) {
                continue;
            }
            // (`Model::ref_place` without the server's moves)
            let Some(placed) = w.refs.get(&r) else { continue };
            let cell = placed.cell;
            let space = w.cells.get(&cell).map_or(cell, |c| if c.interior || c.world == 0 { cell } else { c.world });
            let square = ((placed.pos[0] / GRID).floor() as i32, (placed.pos[1] / GRID).floor() as i32);
            ix.by_space.entry(space).or_default().entry(square).or_default().push(r);
        }
        ix
    }
}

/// The scripted references (`cell_scripted`) in `space` (and `grid`) where the server knows they are now (`ref_place`), by the index:
/// those placed there, and each moved one placed again where it is.
fn scripted_inside(model: &mut Model, space: u32, grid: Option<(i32, i32)>) -> std::collections::BTreeSet<u32> {
    if !model.scripted_index.current(&model.world) {
        model.scripted_index = ScriptedIndex::build(&model.world);
    }
    let m: &Model = model;
    let ix = &m.scripted_index;
    let mut out: std::collections::BTreeSet<u32> = std::collections::BTreeSet::new();
    if let Some(squares) = ix.by_space.get(&space) {
        match grid {
            None => out.extend(squares.values().flatten().copied()),
            Some(g) => out.extend(squares.get(&g).into_iter().flatten().copied()),
        }
    }
    // (a moved reference's placed square says nothing about where it is: `in_load` below reads that)
    if cell_load_lean() {
        out.retain(|&r| in_load(m, r, space, grid));
        // (r1039: a moved one stands where `ref_pos` says, whatever else is known of it: its square first, `ref_place` for those in it)
        let here = |p: &[f32; 3]| grid.is_none_or(|g| square(p) == g);
        out.extend(m.ref_pos.iter().filter(|(r, p)| here(p) && ix.all.contains(r) && in_load(m, **r, space, grid)).map(|(&r, _)| r));
        out.extend(m.ref_cell.keys().copied().filter(|r| m.ref_pos.get(r).is_none_or(here) && ix.all.contains(r) && in_load(m, *r, space, grid)));
    } else {
        out.extend(m.ref_pos.keys().chain(m.ref_cell.keys()).copied().filter(|r| ix.all.contains(r)));
        out.retain(|&r| in_load(m, r, space, grid));
    }
    if cfg!(debug_assertions) && scripted_check_due() {
        let mut checked = std::mem::take(&mut model.scripted_index.checked);
        let m: &Model = model;
        // (the full scan is a function of the three maps the index holds, `ref_pos` and `ref_cell` alone: a load the scan already
        // answered with all of them the same has its answer)
        let same = checked.get(&(space, grid)).filter(|(pos, cell, _)| *pos == m.ref_pos && *cell == m.ref_cell).map(|x| &x.2);
        let scan = match same {
            Some(s) => s.clone(),
            None => {
                let s = scripted_inside_scan(m, space, grid);
                checked.insert((space, grid), (m.ref_pos.clone(), m.ref_cell.clone(), s.clone()));
                s
            }
        };
        debug_assert_eq!(out, scan, "the scripted index's load of {space:08X} {grid:?} is the full scan's");
        model.scripted_index.checked = checked;
    }
    out
}

/// (r809, 12-17) `SK_SCRIPTED_CHECK_ON_VERIFY` (default off; 1: on): `scripted_inside`'s debug-build cross-check (the full scan of every
/// scripted reference in the world, run again for a load whenever `ref_pos` or `ref_cell` changed since it last answered it, with a
/// clone of both maps) runs only under `SK_PASS_VERIFY=1`, as `cell_load_except`'s alias-index check does. The sim lanes build the
/// server in the replay profile (debug assertions on: simlane_build.sh, workbench.py), the gym's in release (batch.py: none), so the
/// sim's server ran the scan on every load and the game's never: section-00-mq101-160-180's start, a player's first pose's 25 loads
/// and the re-hearings 2 a pass while the story moves its actors (`cell_loaded` 144-268 ms a pass, a POSE 364 ms on the PC's
/// workbench). The index's answer is the same either way (the check only asserts it); the tests keep the check (off unless set).
pub fn scripted_check_off() -> bool {
    match SCRIPTED_CHECK_ON_VERIFY.load(std::sync::atomic::Ordering::Relaxed) {
        1 => false,
        2 => true,
        _ => std::env::var("SK_SCRIPTED_CHECK_ON_VERIFY").is_ok_and(|v| v == "1"), // (r809, 12-17) SK_SCRIPTED_CHECK_ON_VERIFY: the scan check only under SK_PASS_VERIFY; default off
    }
}
static SCRIPTED_CHECK_ON_VERIFY: std::sync::atomic::AtomicU8 = std::sync::atomic::AtomicU8::new(0);
/// (tests) force `scripted_check_off` (None: the environment's).
pub fn set_scripted_check_on_verify(v: Option<bool>) {
    SCRIPTED_CHECK_ON_VERIFY.store(match v { None => 0, Some(false) => 1, Some(true) => 2 }, std::sync::atomic::Ordering::Relaxed);
}

/// (r809) Whether `scripted_inside` checks this load against the full scan (debug builds): always, unless `scripted_check_off`, then
/// under `SK_PASS_VERIFY=1` alone. Counted (`scripted_scans`) when it does.
fn scripted_check_due() -> bool {
    !scripted_check_off() || crate::vm::verify_var_marks()
}

/// (r809) The full scans `scripted_inside`'s check ran (`scripted_inside_scan`): the tests' work count.
pub fn scripted_scans() -> u64 {
    SCRIPTED_SCANS.load(std::sync::atomic::Ordering::Relaxed)
}
static SCRIPTED_SCANS: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

/// The reference implementation `scripted_inside` is checked against (debug builds): every scripted reference in the world, placed.
pub(crate) fn scripted_inside_scan(m: &Model, space: u32, grid: Option<(i32, i32)>) -> std::collections::BTreeSet<u32> {
    SCRIPTED_SCANS.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    m.world.cell_scripted.values().flatten().copied().filter(|&r| in_load(m, r, space, grid)).collect()
}

/// A cell no game holds any more (cellload.rs `Loaded::take_unloaded`): `OnCellDetach`, `OnDetachedFromCell` and `OnUnload` on the quest
/// aliases of the references in it (alias scripts only: a reference's own scripts are the games' and the sim region's). The engine sends
/// them when the reference's cell detaches and its 3D unloads; WEAliasScript (every Wilderness Encounter alias) counts its aliases out on
/// them (`TryToDetach` -> WEScript.AliasLoadingOrUnloading), and WEScript stops its quest an `StopQuestPollingFrequency` game hour after
/// the last one unloaded (OnUpdateGameTime -> SetStage 255 / Stop). Without them every world encounter's stop was a game's: mq-run leg 1,
/// WERoad07 / WEJS21 / WE100 / WEDLVigilOfStendarr03 255 first by a game's report. Returns how many references heard it.
pub fn cell_unload(model: &mut Model, vm: &mut Vm, space: u32, grid: Option<(i32, i32)>) -> usize {
    let inside = |m: &Model, r: u32| {
        m.ref_place(r).is_some_and(|(s, p)| s == space && grid.is_none_or(|(gx, gy)| (p[0] / GRID).floor() as i32 == gx && (p[1] / GRID).floor() as i32 == gy))
    };
    let mut refs: std::collections::BTreeSet<u32> = std::collections::BTreeSet::new();
    for (_, qs) in model.quests.iter().filter(|(_, qs)| qs.running) {
        refs.extend(qs.fills.values().copied().filter(|&r| r != 0 && r != PLAYER_REF));
    }
    let refs: Vec<u32> = refs.into_iter().filter(|&r| inside(model, r)).collect();
    // (round 187) the references whose own scripts heard this load (`cell_load_except`) hear it go
    if ref_onload_on() {
        let own: Vec<u32> = model.own_loaded.iter().copied().filter(|&r| inside(model, r)).collect();
        for r in own {
            model.own_loaded.remove(&r);
            for ev in ["OnCellDetach", "OnUnload"] {
                vm.send_event(model, Handle::form(r), ev, Vec::new());
            }
        }
    }
    let mut n = 0;
    for &r in &refs {
        let listeners: Vec<Handle> = alias_handles(model, r);
        n += usize::from(!listeners.is_empty());
        for h in listeners {
            for ev in ["OnCellDetach", "OnDetachedFromCell", "OnUnload"] {
                vm.send_event(model, h, ev, Vec::new());
            }
        }
    }
    n
}

/// A player equipped (`on`) or unequipped base object `form`: `OnObjectEquipped(akBaseObject, akReference)` / `OnObjectUnequipped` on the
/// player's scripts and its aliases' (the engine sends them to the actor's; a base object from the inventory has no reference: None).
pub fn object_equipped(model: &mut Model, vm: &mut Vm, form: u32, on: bool) {
    let args = vec![Value::obj(Handle::form(form), "Form"), Value::none()];
    send_all(model, vm, PLAYER_REF, if on { "OnObjectEquipped" } else { "OnObjectUnequipped" }, args);
}

/// (mq-run round 221) The player put on, or read, an inventory item `form` whose base object carries scripts of its own: the engine
/// sends `OnEquipped(akActor)` to the item's scripts (a book's read is its equip: the Elder Scroll (Dragon) 0002D513's
/// ElderScrollScript.OnEquipped, inside the Time-Wound's trigger, sets MQ206 20). Sent to the base form, as the item has no placed
/// reference in the pack; nothing for a form without scripts.
pub fn item_equipped(model: &mut Model, vm: &mut Vm, form: u32) {
    if !model.world.scripts.get(&form).is_some_and(|s| !s.is_empty()) {
        return;
    }
    vm.send_event(model, Handle::form(form), "OnEquipped", vec![Value::obj(Handle::form(PLAYER_REF), "Actor")]);
}

/// (r1085) ... and the aliases that hold the item's reference `item` (one the party has) hear it too, as the engine's relay of the reference's
/// event does: MS13's alias 16, Arvel's journal (MS13ArvelsJournalScript.OnEquipped: MS13 37). The base's own scripts: `item_equipped`.
pub fn held_item_equipped(model: &mut Model, vm: &mut Vm, item: u32) {
    for h in alias_handles(model, item) {
        vm.send_event(model, h, "OnEquipped", vec![Value::obj(Handle::form(PLAYER_REF), "Actor")]);
    }
}

/// The end of a host tick: remember the bodies' forms, so the next tick's events about a body that left the world (an item taken) can still name it.
pub fn remember(model: &mut Model, state: &State) {
    model.last_forms = state.entities.values().filter(|e| e.kind == sk_sim::Kind::Prop).map(|e| (e.id, e.form)).collect();
}

/// The form the scripts see for a sim body: players are the player (0x14), anything else its placed reference.
fn form_of(state: &State, id: EntityId) -> u32 {
    match state.entities.get(&id) {
        Some(e) if e.kind == sk_sim::Kind::Player => PLAYER_REF,
        Some(e) => e.form,
        None => 0,
    }
}

/// The quest aliases a reference fills in the quests that are running (a filled alias, or a forced reference not asked yet): the
/// engine sends a reference's events to its alias scripts too (`defaultSetStageAliasScript.OnActivate`).
/// The engine fills every alias at its quest's start; the model fills on first ask. A scripted alias filled by a location's reference
/// type (ALRT: "the ref of type T in location alias L") that no script asked for yet would never hear its reference's events: MQ101's
/// Alias_WardenContainer (62, Helgen's ref of type 000B622F, defaultSetStageAliasScript OnOpen -> 257; mq-run round 48). Filled here,
/// once each (a failed fill is remembered by the model), before an event goes to the aliases.
fn fill_scripted_location_refs(model: &mut Model) {
    let want: Vec<(u32, i32)> = model
        .quests
        .iter()
        .filter(|(_, qs)| qs.running)
        .filter_map(|(&q, qs)| model.bindings.get(&q).map(|b| (q, qs, b)))
        .flat_map(|(q, qs, b)| {
            b.location_refs.keys().filter(move |a| b.alias_scripts.contains_key(a) && !qs.fills.contains_key(a) && !qs.unfillable.contains(a)).map(move |&a| (q, a))
        })
        .collect();
    for (q, a) in want {
        model.fill(q, a);
    }
    // (mq-run round 173) and the created item aliases the engine made at the quest's start (MQ103's Dragonstone in its boss)
    model.fill_created_items();
}

/// (r809) The alias indexes built (`alias_index`): the tests' work count.
pub fn alias_index_builds() -> u64 {
    ALIAS_INDEX_BUILDS.load(std::sync::atomic::Ordering::Relaxed)
}
static ALIAS_INDEX_BUILDS: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

/// (round 459) `alias_handles` for every reference at once: reference -> its handles, each list in `alias_handles`' order (the same walk
/// over the running quests, each hit filed under its reference instead of filtered for one).
pub(crate) fn alias_index(model: &Model) -> BTreeMap<u32, Vec<Handle>> {
    alias_index_of(model, None)
}

/// (r952) `alias_index` for the references of `only` (ascending; None: every one).
fn alias_index_of(model: &Model, only: Option<&[u32]>) -> BTreeMap<u32, Vec<Handle>> {
    let wanted = |r: u32| only.is_none_or(|o| o.binary_search(&r).is_ok());
    ALIAS_INDEX_BUILDS.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let mut out: BTreeMap<u32, Vec<Handle>> = BTreeMap::new();
    for (&q, qs) in model.quests.iter().filter(|(_, qs)| qs.running) {
        for (&a, &r) in &qs.fills {
            if wanted(r) {
                out.entry(r).or_default().push(Handle { form: q, alias: a });
            }
        }
        if let Some(b) = model.bindings.get(&q) {
            for (&a, &r) in &b.forced_refs {
                if wanted(r) && !qs.fills.contains_key(&a) {
                    out.entry(r).or_default().push(Handle { form: q, alias: a });
                }
            }
            for (&a, &u) in &b.unique_actors {
                if let Some(&r) = model.placed_by_base.get(&u) {
                    if wanted(r) && !qs.fills.contains_key(&a) && !b.forced_refs.contains_key(&a) {
                        out.entry(r).or_default().push(Handle { form: q, alias: a });
                    }
                }
            }
        }
    }
    out
}

pub fn alias_handles(model: &Model, form: u32) -> Vec<Handle> {
    let mut out = Vec::new();
    for (&q, qs) in model.quests.iter().filter(|(_, qs)| qs.running) {
        for (&a, &r) in &qs.fills {
            if r == form {
                out.push(Handle { form: q, alias: a });
            }
        }
        if let Some(b) = model.bindings.get(&q) {
            for (&a, &r) in &b.forced_refs {
                if r == form && !qs.fills.contains_key(&a) {
                    out.push(Handle { form: q, alias: a });
                }
            }
            // a unique actor's alias (ALUA: the one placed actor of its base) not asked yet: the engine filled it at the quest's
            // start (MQ105's Alias_Arngeir, whose MQ105ShoutTargetScript hears the shouts that reach him)
            for (&a, &u) in &b.unique_actors {
                if model.placed_by_base.get(&u) == Some(&form) && !qs.fills.contains_key(&a) && !b.forced_refs.contains_key(&a) {
                    out.push(Handle { form: q, alias: a });
                }
            }
        }
    }
    out
}

fn send_all(model: &mut Model, vm: &mut Vm, form: u32, event: &str, args: Vec<Value>) {
    vm.send_event(model, Handle::form(form), event, args.clone());
    fill_scripted_location_refs(model);
    for h in alias_handles(model, form) {
        vm.send_event(model, h, event, args.clone());
    }
}

/// `OnHit(akAggressor, akSource, akProjectile, abPowerAttack, abSneakAttack, abBashAttack, abHitBlocked)` on `target`'s scripts and its
/// aliases': a spell or shout (`source`) struck it, by `by` (a reference; PLAYER_REF for any player). No projectile, the four flags false
/// (a spell's). The sim's `Struck` and the server's shouts (server-rs voice.rs) both come here.
pub fn hit(model: &mut Model, vm: &mut Vm, target: u32, by: u32, source: u32) {
    hit_by(model, vm, target, by, source, 0);
}

/// `hit`, with the projectile that carried the source (`akProjectile`; 0: none). (mq-run round 336) MQTotWHazardSCRIPT, the Throat of
/// the World's gale triggers, tells Clear Skies by its projectile (VoiceClearSkiesProjectile01 / 03), not by the spell.
pub fn hit_by(model: &mut Model, vm: &mut Vm, target: u32, by: u32, source: u32, projectile: u32) {
    if disabled_hears_nothing(model, target) {
        return;
    }
    let f = Value::boolean(false);
    let p = if projectile == 0 { Value::none() } else { Value::obj(Handle::form(projectile), "Projectile") };
    let args = vec![obj(by), Value::obj(Handle::form(source), "Form"), p, f.clone(), f.clone(), f.clone(), f];
    send_all(model, vm, target, "OnHit", args);
}

/// (r620) A disabled reference is not processed by the engine: it enters no combat and takes no hit, so its scripts and aliases hear
/// no OnCombatStateChanged(1) or OnHit. MQ202's Flagon ambushers (0006C878, enable children of FlagonAmbushMarker 0006C874, initially
/// disabled until MQ202 60's Fragment_41) set MQ202 70 by defaultSetStageAliasScript.OnCombatStateChanged: r616's headless Ratway run
/// had the server set 70 at MQ202 20 from 0006C878's combat, before the party's talk with Vekel (50). SK_DISABLED_COMBAT_EVENTS=1: as
/// before (heard). Test: server-rs/tests/mq202_disabled_ambusher.rs.
fn disabled_hears_nothing(model: &Model, actor: u32) -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var("SK_DISABLED_COMBAT_EVENTS").map_or(true, |v| v != "1")) && !model.is_enabled(actor)
}

/// `OnCombatStateChanged(akTarget, aeCombatState)` on `actor`'s scripts and its aliases', when the state changes (0 not in combat,
/// 1 in combat, 2 searching): the engine sends it from the actor's combat start and stop. The server's: a party blow on a foe puts it
/// in combat with the player (any player is the story's player). The model keeps the state (IsInCombat reads it). True if it changed.
pub fn combat_state_changed(model: &mut Model, vm: &mut Vm, actor: u32, target: u32, state: i32) -> bool {
    if state != 0 && disabled_hears_nothing(model, actor) {
        return false;
    }
    let was = model.combat.contains(&actor);
    if (state != 0) == was {
        return false;
    }
    if state != 0 {
        model.combat.insert(actor);
    } else {
        model.combat.remove(&actor);
    }
    let t = if target == 0 { Value::none() } else { Value::obj(Handle::form(target), "Actor") };
    send_all(model, vm, actor, "OnCombatStateChanged", vec![t, Value::int(state)]);
    true
}

/// (r1021) An actor already in combat with another actor takes the player as a target too: `OnCombatStateChanged(player, 1)` on its scripts
/// and its aliases' (the event names the target the state changed against; the rule for a second target is the Creation Kit's documented
/// one, not decompiled). The caller sends it once per fight (fights.rs `Out::Turned`). True if it was sent.
pub fn combat_turned(model: &mut Model, vm: &mut Vm, actor: u32) -> bool {
    if disabled_hears_nothing(model, actor) {
        return false;
    }
    model.combat.insert(actor);
    send_all(model, vm, actor, "OnCombatStateChanged", vec![Value::obj(Handle::form(PLAYER_REF), "Actor"), Value::int(1)]);
    true
}

/// `OnMagicEffectApply(akCaster, akEffect)` on `target`'s scripts and its aliases': a spell `caster` cast applied the magic effect
/// `effect` to it (MQ105ShoutTargetScript on Arngeir's alias: Unrelenting Force's VoiceUnrelentingForceEffect01 from the player sets
/// MQ105 25). The server's shouts (voice.rs) send it for every effect of the word that reached an actor.
pub fn magic_effect_apply(model: &mut Model, vm: &mut Vm, target: u32, caster: u32, effect: u32) {
    send_all(model, vm, target, "OnMagicEffectApply", vec![obj(caster), Value::obj(Handle::form(effect), "MagicEffect")]);
}

/// An actor the server decided is dead (its fights: the health a player's blows took ran out, or a request's kill): the engine's
/// `OnDying(akKiller)` then `OnDeath(akKiller)` on its scripts and its aliases', once (an actor already dead hears nothing again), and
/// `IsDead` true from then. `killer` is a reference (PLAYER_REF for any player), 0 for nobody's kill. MQ104DragonScript.OnDeath on
/// Mirmulnir's alias is MQ104 80: before this the server's fight killed him and no game's story moved (stall-mq104-70-kill, the ladder
/// gauntlet). True if it was news.
pub fn death(model: &mut Model, vm: &mut Vm, target: u32, killer: u32) -> bool {
    let st = model.refs.entry(target).or_default();
    if st.dead {
        return false;
    }
    st.dead = true;
    let by = if killer == 0 { Value::none() } else { Value::obj(Handle::form(killer), "Actor") };
    send_all(model, vm, target, "OnDying", vec![by.clone()]);
    send_all(model, vm, target, "OnDeath", vec![by]);
    true
}

/// The location a player standing at `pos` in `space` is in (`Actor::GetCurrentLocation`): an interior cell's own (XLCN), or for
/// a worldspace the exterior cell under the position's (XCLC grid, 4096 units a cell). 0: none known (an exterior cell with no
/// location, a cell the export lacks).
pub fn location_at(model: &Model, space: u32, pos: [f32; 3]) -> u32 {
    if let Some(c) = model.world.cells.get(&space).filter(|c| c.interior) {
        return c.location;
    }
    let grid = ((pos[0] / 4096.0).floor() as i32, (pos[1] / 4096.0).floor() as i32);
    model.exterior_location(space, grid)
}

/// A body crossed a placed trigger volume's boundary outside the sim's region (the live server's story triggers, server-rs storytrig.rs:
/// a player's pose against the volume by zones.rs `overlaps`): `OnTriggerEnter` / `OnTriggerLeave(akActionRef)` on the volume's scripts
/// and its aliases', `who` the reference (PLAYER_REF for any player), and the volume's `GetTriggerObjectCount` set to `count` (the bodies
/// inside after the crossing) before its scripts run.
pub fn trigger(model: &mut Model, vm: &mut Vm, volume: u32, who: u32, enter: bool, count: u32) {
    model.trigger_counts.insert(volume, count);
    let name = if enter { "OnTriggerEnter" } else { "OnTriggerLeave" };
    send_all(model, vm, volume, name, vec![obj(who)]);
}

/// A player activated a placed reference outside the sim's region, and the server granted it (the arbitration's `act` class: one winner):
/// ActivateRef's `OnActivate(akActionRef)` on the reference's scripts and its aliases' (docs/re/INTERACTION.md section 3), the action
/// reference the player.
pub fn activated(model: &mut Model, vm: &mut Vm, target: u32, by: u32) {
    send_all(model, vm, target, "OnActivate", vec![obj(by)]);
}

/// (mq-run round 242) `SK_SEAT_ACTIVATES` (default on; 0 off): a seat the server puts an actor in activates its furniture.
pub fn seat_activates_on() -> bool {
    std::env::var("SK_SEAT_ACTIVATES").map_or(true, |v| v != "0")
}

/// (r1028) `actor` arrives in `furniture`, by whatever put it there: the engine's SitSleep procedure, arriving, calls
/// `TESObjectREFR::ActivateRef(furniture, actor)` (0x14040DB00, docs/re/AI.md 7.3.3 / 15.1), so the furniture's scripts hear
/// `OnActivate(actor)`, once for that arrival: the same seat told by another seater is no news until the actor has left it
/// (`seat_heard`). True when they heard it now.
pub fn seat_arrives(model: &mut Model, vm: &mut Vm, actor: u32, furniture: u32) -> bool {
    if model.seat_heard.insert(actor, furniture) == Some(furniture) || !seat_activates_on() {
        return false;
    }
    activated(model, vm, furniture, actor);
    true
}

/// (mq-run round 237) The server's own activation of `target` by `by` (a scene's Activate package), as the engine's
/// `TESObjectREFR::ActivateRef` (0x1402A8300) runs it (docs/re/INTERACTION.md 3.1): before the base form's Activate, which sends
/// OnActivate, `ActivateRefChildren` (0x1402BA430) walks the reference's activate children (XAPR: world.txt / --activate-parents XA
/// lines) and activates each with `ActivateRef(child, parent)`, the parent itself the activator, so each child's own children come
/// before it. A child with a delay is queued in the engine; the export has no delays, so every child is activated at once (OPEN in
/// the doc). A two-state activator child (default2StateActivator and its kin) flips: its script's state "waiting" OnActivate is
/// `SetOpen(!isOpen)` and, with `doOnce`, state "done" (no more); the server keeps that as the reference's isOpen (`quest_vars`,
/// read by GetVMScriptVariable) and queues it in `act2_flips` for the server's `act2` fact. (r737) A DOOR
/// child moves as the engine's TESObjectDOOR::Activate moves it with its parent as the activator (`door_child`). `SK_ACTIVATE_CHILDREN=0`:
/// the target's OnActivate only.
pub fn activate_ref(model: &mut Model, vm: &mut Vm, target: u32, by: u32) {
    // (r612) a blocked reference (a script's BlockActivation(true)): its scripts still hear OnActivate, the default (the children's
    // walk) is not done (INTERACTION.md 3: "a script's BlockActivation stops the default"; Model::activation_blocked)
    if model.activation_is_blocked(target) {
        model.events.push(format!("activate {target:08X}: its activation is blocked (OnActivate only, no activate children)"));
    } else if model.activate_children {
        let mut seen = vec![target];
        activate_children(model, vm, target, &mut seen);
    }
    activated(model, vm, target, by);
}

/// A player's activation of `target` as the server runs it: an activator with activate children (a lever and its gate), or a furniture lever over
/// gates, by the engine's ActivateRef (`activate_ref`: the children first, then its OnActivate; `Model::server_activates`), anything else its
/// OnActivate alone. (r1031: the live server's `Story::activated` and the model gym's host call this one.)
pub fn player_activates(model: &mut Model, vm: &mut Vm, target: u32, by: u32) {
    if model.server_activates(target) {
        activate_ref(model, vm, target, by);
    } else {
        activated(model, vm, target, by);
    }
}

fn activate_children(model: &mut Model, vm: &mut Vm, parent: u32, seen: &mut Vec<u32>) {
    let kids: Vec<u32> = model.world.activate_parents.iter().filter(|(_, ps)| ps.contains(&parent)).map(|(&k, _)| k).collect();
    for kid in kids {
        if seen.contains(&kid) {
            continue; // (a loop in the data: once each)
        }
        seen.push(kid);
        let blocked = model.activation_is_blocked(kid);
        if !blocked {
            // (r612) a blocked child hears OnActivate below, its own children are not walked
            activate_children(model, vm, kid, seen);
        }
        model.events.push(format!("activate {kid:08X} by its activate parent {parent:08X}"));
        // (r737) a DOOR child: its base's Activate (the toggle) comes before its OnActivate, as in ActivateRef; a blocked one's is not run
        let door = if !blocked { door_child(model, kid, parent) } else { None };
        if model.act2_script_var {
            // (mq-run round 376) the child's script hears OnActivate with the isOpen it had, then the fact flips: its "waiting"
            // OnActivate is SetOpen(!isOpen) on its own variable. With the fact flipped first, round 366's `ledger_vars` handed the
            // script the new value and it flipped back (gate 00090A05: the fact open, the script's isOpen false after its close
            // animation; KeepIntroSceneA's phase 15 reads the script's variable and held, MQ101 320 and 368 left to a game's report)
            activated(model, vm, kid, parent);
            two_state_activated(model, kid, parent);
        } else {
            two_state_activated(model, kid, parent);
            activated(model, vm, kid, parent);
        }
        // (r737) the swing's end (the engine's TESOpenCloseEvent): OnOpen / OnClose(akActionRef) on the door's scripts and its aliases',
        // here at once (no swing clock for script events): prisoner doors' OnOpen frees the prisoners, a linked blocker follows the door
        match door {
            Some(true) => opened(model, vm, kid, parent),
            Some(false) => closed(model, vm, kid, parent),
            None => {}
        }
    }
}

/// (r737; `SK_DOOR_CHILDREN`, productionized by r760: section-03-mq103-180-182 PASS on build 433 with it, batch-1214-0407/07e18a40, the
/// pull bar 000460CA opening 00045F3C for every game, where dev/r735 without it failed; leg 03 in full, batch-1214-0501/07e18a40. Its off
/// path, the child hearing OnActivate only and the presser's engine alone moving it, is gone.)
/// A DOOR among the activate children moves by its activation, as the engine's TESObjectDOOR::Activate
/// (0x14023DEA0) moves it with the parent, no actor, as the activator (`Model::door_child_toggle`: the toggle, the lock not looked at,
/// nothing while it swings). The move is the server's SetOpen: its model (`Model::set_open`: GetOpenState opening, then open) and the
/// `ObjectReference.SetOpen` command (`Route::Everyone`: every game sets it, idempotent), which the server crate ledgers as its own `door`
/// fact (storyfacts.rs: told to every game at once, replayed to a joiner). The presser's own engine moved the door in its game before
/// the press reached the server (its ActivateRefChildren runs first): a prediction this value settles; it is never a second toggle.
/// Returns the open state it moved to; None when not a door or not moved (a door that does not move gets an event line saying why).
fn door_child(model: &mut Model, kid: u32, parent: u32) -> Option<bool> {
    match model.door_child_toggle(kid) {
        Ok(open) => {
            model.set_open(kid, open);
            model.commands.push(Command { native: "ObjectReference.SetOpen".into(), target: kid, alias: -1, args: vec![Value::boolean(open)], root: model.native_root.clone() });
            model.events.push(format!("door {kid:08X} {} by its activate parent {parent:08X} (the server's SetOpen: every game, the door fact)", if open { "opens" } else { "shuts" }));
            Some(open)
        }
        Err(None) => None,
        Err(Some(why)) => {
            model.events.push(format!("door {kid:08X} not moved by its activate parent {parent:08X}: {why}"));
            None
        }
    }
}

/// A two-state activator's OnActivate in its state "waiting" (default2StateActivator): it flips, once only with `doOnce`.
fn two_state_activated(model: &mut Model, r: u32, parent: u32) {
    let Some(start) = model.two_state_start(r) else { return };
    if model.two_state_once.contains(&r) {
        return;
    }
    let key = (r, "::isopen_var".to_string());
    let now = model.quest_vars.get(&key).map_or(start, |&v| v != 0.0);
    model.quest_vars.insert(key, if now { 0.0 } else { 1.0 });
    model.act2_flips.push((r, !now, parent));
    if model.two_state_do_once(r) {
        model.two_state_once.insert(r);
    }
}

/// How far a player sees a watched target in round 11's line-of-sight test (game units; now only with SK_STORY_LOS_SPHERE).
pub const LOS_RANGE: f32 = 2048.0;

/// The engine's loaded square round a player in a worldspace (uGridsToLoad 5: 2 cells each way of the player's grid cell; server
/// worldstream.rs / cellload.rs GRID_RADIUS): what the player's game has in 3D.
pub const LOS_GRID_REACH: i32 = 2;

/// `at` is in the exterior cells a player at `p` has loaded (the 5 x 5 square of 4096-unit grid cells round the player's).
pub fn in_loaded_square(p: [f32; 3], at: [f32; 3]) -> bool {
    let g = |x: f32| (x / 4096.0).floor() as i32;
    (g(p[0]) - g(at[0])).abs() <= LOS_GRID_REACH && (g(p[1]) - g(at[1])).abs() <= LOS_GRID_REACH
}

/// RegisterForLOS / RegisterForSingleLOSGain / ..Lost with the player as the viewer (any player of the party is the story's player):
/// the server's own test, run each story tick. The engine's (decompiled 2026-11-28, mq-run round 70): the VM's update walks its LOS
/// registrations (SkyrimVM +0x6f8, FUN_140967a70: OnGainLOS / OnLostLOS on a change), and for the player as the viewer asks
/// FUN_1406c51f0: the target's 3D (none: not seen) inside the camera's frustum, then three pick rays on layer 0x29 (LOS) from the
/// camera to 75 / 50 / 25 % of the target's height, seen when one is clear or hits the target, else Actor::RequestLOS. No distance
/// limit but the 3D: a target is seen as far as the player's game has it loaded. Here: the target where the server knows it is
/// (`ref_place`: a scene's walk, a MoveTo, its owner's report) in a player's space: in an interior within LOS_RANGE (the walls
/// are what hides it there: round 11's stand-in for the rays), in a worldspace inside the 5 x 5 square of cells the player's game loads (`in_loaded_square`). An APPROXIMATION: no view
/// frustum (the server has no camera), no occlusion ray. Before (mq-run round 11, MQ105 190's tomb): within LOS_RANGE of the
/// placed reference, which never saw MQ106's Alduin circling over Kynesgrove (placed on the mound 12,000 away: 70 by a game's
/// report, round 70); SK_STORY_LOS_SPHERE=1 is that rule back (the off-switch). Each change of the test sends OnGainLOS /
/// OnLostLOS(akViewer, akTarget) to the registering script; a single watch ends on its event. Watches with another viewer stay the
/// viewer's owner's to observe (not delivered here).
pub fn los_tick(model: &mut Model, vm: &mut Vm) {
    if model.los_watches.is_empty() {
        return;
    }
    let mut fire: Vec<(usize, bool)> = Vec::new();
    let sphere = std::env::var("SK_STORY_LOS_SPHERE").is_ok(); // (the off-switch: round 11's 2048 sphere round the placed reference)
    for (i, w) in model.los_watches.iter().enumerate() {
        if w.viewer != PLAYER_REF {
            continue;
        }
        let seen = if sphere {
            let Some(r) = model.world.refs.get(&w.target) else { continue };
            let space = model.world.cells.get(&r.cell).map_or(r.cell, |c| if c.interior { r.cell } else { c.world });
            model.party.iter().any(|&(s, p)| {
                s == space && ((p[0] - r.pos[0]).powi(2) + (p[1] - r.pos[1]).powi(2) + (p[2] - r.pos[2]).powi(2)).sqrt() <= LOS_RANGE
            })
        } else {
            // (an interior has the whole cell loaded, so its walls are what hides a target: round 11's LOS_RANGE stays the stand-in
            // for the rays there, MQ105 190's tomb from the far side of the hall; r633: the rule is `Model::party_sees`, which
            // Actor.HasLOS on the player reads too)
            let Some(seen) = model.party_sees(w.target) else { continue };
            seen
        };
        if seen != w.seen {
            fire.push((i, seen));
        }
    }
    // (the watch list settles first: a handler may unregister or register watches)
    let mut sends = Vec::new();
    let mut done = Vec::new();
    for (i, seen) in fire {
        let w = &mut model.los_watches[i];
        w.seen = seen;
        if if seen { w.gain } else { w.lost } {
            if w.single {
                done.push(i);
            }
            sends.push((w.h, if seen { "OnGainLOS" } else { "OnLostLOS" }, w.viewer, w.target));
        }
    }
    for i in done.into_iter().rev() {
        model.los_watches.remove(i);
    }
    for (h, event, viewer, target) in sends {
        vm.send_event(model, h, event, vec![obj(viewer), obj(target)]);
    }
}

/// The idles the server's scripts played that have run their clip (natives.rs `Actor.PlayIdle`): each sends
/// `OnAnimationEvent(akSource, asEventName)` to the scripts registered for an event of that reference whose name ends in "End"
/// (MQ101's "ExitCartEnd": a stated stand-in for the behaviour graph's end-of-state event, which is not exported). Returns how many
/// events it sent. Every game gets the stages this sets from the server, so each game's own copy needs no event of its own.
pub fn anim_tick(model: &mut Model, vm: &mut Vm) -> usize {
    // (mq-run round 152, SK_ENABLE_LOADS) the references a script enabled near the party: their 3D loaded, their own scripts' OnLoad
    let mut loads = model.enable_loads.as_mut().map(std::mem::take).unwrap_or_default();
    // (mq-run round 153) the ones enabled with nobody near: loaded (and their OnLoad sent, once) when a party member comes near
    if model.enable_loads.is_some() && !model.enable_far.is_empty() {
        let far = std::mem::take(&mut model.enable_far);
        let (near, still): (Vec<u32>, Vec<u32>) = far.into_iter().filter(|&r| model.is_enabled(r)).partition(|&r| model.party_near(r));
        model.enable_far = still;
        loads.extend(near);
    }
    for r in loads {
        model.own_loaded.insert(r); // (round 187) its load's OnLoad: the party's cell load does not send it again
        model.events.push(format!("load {r:08X} (enabled, the party near: its OnLoad)"));
        vm.send_event(model, Handle::form(r), "OnLoad", Vec::new());
    }
    if model.idle_ends.is_empty() {
        return 0;
    }
    let now = vm.now();
    let (due, rest): (Vec<_>, Vec<_>) = std::mem::take(&mut model.idle_ends).into_iter().partition(|e| e.due <= now);
    model.idle_ends = rest;
    let mut sends = Vec::new();
    for e in &due {
        // (an idle's end: its "...End" events; `idle` 0 is an animated object's graph done (natives.rs GRAPH_DONE_SECS): its "Done")
        let wanted = |ev: &str| if e.idle == 0 { ev.eq_ignore_ascii_case("done") || ev.eq_ignore_ascii_case("end") } else { ev.to_ascii_lowercase().ends_with("end") };
        for w in model.anim_watches.iter().filter(|w| w.source == e.actor && wanted(&w.event)) {
            sends.push((w.h, e.actor, w.event.clone(), e.idle));
        }
    }
    let n = sends.len();
    for (h, actor, event, idle) in sends {
        model.events.push(if idle == 0 { format!("anim {event} from {actor:08X} (its graph's stand-in end)") } else { format!("anim {event} from {actor:08X} (idle {idle:08X} ended)") });
        vm.send_event(model, h, "OnAnimationEvent", vec![obj(actor), Value::str(event.clone())]);
    }
    n
}

/// A server NPC sat down in the furniture its package names (the server's seat fact: main.rs, forcegreet's or the sim's): its carried
/// anim object is put down, so the scripts registered for `AnimObjectUnequip` on it get `OnAnimationEvent(akSource, "AnimObjectUnequip")`
/// (a stated stand-in, as anim_tick's "...End": the behaviour graph's anim-object events are not exported). MQ203 48: MQ203EsbernScript's
/// OnLoad (MQ203 40..47) and QF_MQ203 Fragment_52 register MQ203QuestScript for Esbern's AnimObjectUnequip; MQ203RiverwoodScene phase 14
/// ("Carries book to table, puts it down") runs MQ203EsbernToTable (00036367, a SitTarget on the Sleeping Giant's 00036366); its
/// OnAnimationEvent sets 48. Esbern is a puppet in every game, so no game's graph sends it. Only a registered watch hears it. Returns
/// how many events it sent.
pub fn seated(model: &mut Model, vm: &mut Vm, actor: u32) -> usize {
    let sends: Vec<_> = model.anim_watches.iter().filter(|w| w.source == actor && w.event.eq_ignore_ascii_case("AnimObjectUnequip")).map(|w| (w.h, w.event.clone())).collect();
    for (h, event) in &sends {
        model.events.push(format!("anim {event} from {actor:08X} (seated: its anim object put down)"));
        vm.send_event(model, *h, "OnAnimationEvent", vec![obj(actor), Value::str(event.clone())]);
    }
    sends.len()
}

/// A behaviour-graph event the server decided happened on `actor` (a stated stand-in, as `seated`): `OnAnimationEvent(akSource,
/// asEventName)` to the scripts registered for exactly that event of that actor. The headsman's block (execution.rs): `Decapitate`
/// from the prisoner (MQ101QuestScript swaps the crowd's walla markers). Returns how many events it sent.
pub fn anim_event(model: &mut Model, vm: &mut Vm, actor: u32, name: &str) -> usize {
    let sends: Vec<_> = model.anim_watches.iter().filter(|w| w.source == actor && w.event.eq_ignore_ascii_case(name)).map(|w| (w.h, w.event.clone())).collect();
    for (h, event) in &sends {
        model.events.push(format!("anim {event} from {actor:08X} (the server's)"));
        vm.send_event(model, *h, "OnAnimationEvent", vec![obj(actor), Value::str(event.clone())]);
    }
    sends.len()
}

/// A door a player opened, as the server's ledger took it (the state pipeline's `door` closed -> open): the engine's
/// `OnOpen(akActionRef)` on the door's scripts and its aliases' (MQ101's Alias_LockedCage: defaultSetStageAliasScript sets 395).
/// (mq-run round 247) A destructible's stage went from `was` to `now_stage` (the server's ledger took a player's blow): the engine's
/// `OnDestructionStageChanged(aiOldStage, aiCurrentStage)` on its scripts and its aliases', once per stage passed (a blow that skips a stage
/// still runs the "first stage" branch of WebDestructibleSCRIPT). The model keeps the stage (GetCurrentDestructionStage reads it).
pub fn destruction_changed(model: &mut Model, vm: &mut Vm, target: u32, was: i32, now_stage: i32) {
    for s in (was + 1)..=now_stage {
        model.destruction.insert(target, s);
        send_all(model, vm, target, "OnDestructionStageChanged", vec![Value::int(s - 1), Value::int(s)]);
    }
}

pub fn opened(model: &mut Model, vm: &mut Vm, target: u32, by: u32) {
    send_all(model, vm, target, "OnOpen", vec![obj(by)]);
}

/// (r737) A door the server shut (a door child of its activation, `door_child`): the engine's `OnClose(akActionRef)` on the door's
/// scripts and its aliases' (DefaultEnableDisableLinkOnOpenClose enables its linked reference again).
pub fn closed(model: &mut Model, vm: &mut Vm, target: u32, by: u32) {
    send_all(model, vm, target, "OnClose", vec![obj(by)]);
}

/// (r624) A party member read the book reference `item` (one the party holds): `OnRead()` on its scripts and its aliases'
/// (defaultSetStageAliasScript's TriggerType 10: MQ201's dossier, alias 76, sets 190).
pub fn read(model: &mut Model, vm: &mut Vm, item: u32) {
    send_all(model, vm, item, "OnRead", vec![]);
}

/// A player took a placed loose item, and the server granted it (the arbitration's `take` / `quest` class: one winner): the item reference's
/// `OnContainerChanged(akNewContainer, akOldContainer)` (the player's, none) on its scripts and its aliases' (an item alias's
/// `OnContainerChanged` sets the stage: MQ103's Dragonstone), then `OnItemAdded(akBaseItem, 1, akItemReference, None)` on the player's
/// scripts and aliases (`base` the item's base object).
pub fn taken(model: &mut Model, vm: &mut Vm, item: u32, base: u32, by: u32) {
    send_all(model, vm, item, "OnContainerChanged", vec![obj(by), Value::none()]);
    let args = vec![Value::obj(Handle::form(base), "Form"), Value::int(1), obj(item), Value::none()];
    send_all(model, vm, by, "OnItemAdded", args);
}

/// (mq-run round 365) The item reference `item` (base `base`) went from the inventory `old` into `new` (a player's take of a quest's
/// item out of the container a script AddItem'd it to; a player's plant of it on an actor): the engine's
/// `OnContainerChanged(akNewContainer, akOldContainer)` on the item's scripts and its aliases' (TG00RingScript: the player's at
/// 10 sets 20, Brand-Shei's at 20 sets 30), `OnItemRemoved(akBaseItem, 1, akItemReference, akDestContainer)` on the old holder's
/// and `OnItemAdded(akBaseItem, 1, akItemReference, akSourceContainer)` on the new one's.
pub fn moved(model: &mut Model, vm: &mut Vm, item: u32, base: u32, new: u32, old: u32) {
    let form = || Value::obj(Handle::form(base), "Form");
    send_all(model, vm, item, "OnContainerChanged", vec![obj(new), obj(old)]);
    send_all(model, vm, old, "OnItemRemoved", vec![form(), Value::int(1), obj(item), obj(new)]);
    send_all(model, vm, new, "OnItemAdded", vec![form(), Value::int(1), obj(item), obj(old)]);
}

/// (mq-run round 252) A player took `base` out of the holder `from` (a container or a body), and the server's inventory had it: the
/// engine's `OnItemRemoved(akBaseItem, 1, None, akDestContainer)` on the holder's scripts and its aliases', then
/// `OnItemAdded(akBaseItem, 1, None, akSourceContainer)` on the player's (MQ101PlayerScript: the keep door key, 260).
pub fn taken_from(model: &mut Model, vm: &mut Vm, from: u32, base: u32, by: u32) {
    let item = || Value::obj(Handle::form(base), "Form");
    send_all(model, vm, from, "OnItemRemoved", vec![item(), Value::int(1), Value::none(), obj(by)]);
    send_all(model, vm, by, "OnItemAdded", vec![item(), Value::int(1), Value::none(), obj(from)]);
}

/// The actors the running quests' aliases hold, where the server knows they are (`ref_place`: a scene's or an alias package's walk, a
/// MoveTo, an owner's report): each one now in another location than at the last look gets `OnLocationChange(akOldLoc, akNewLoc)` on
/// its scripts and its aliases', as the engine sends any actor's when its location changes (the player's is `location_change`). An
/// actor's first look only records where it is (the engine sends nothing for the place it loads in). mq-run round 70: MQ106 80 is
/// MQ106DelphineScript.OnLocationChange on Delphine's alias into KynesgroveBurialMoundLocation, once 50 is done; the server walked her
/// there (her alias Travel 00035292) and only the host's game, whose copy followed the server, ran it: 80 by a game's report.
/// SK_STORY_NO_NPC_LOCATIONS=1 is the off-switch. Returns how many events it sent.
pub fn npc_location_tick(model: &mut Model, vm: &mut Vm) -> usize {
    if std::env::var("SK_STORY_NO_NPC_LOCATIONS").is_ok() {
        return 0;
    }
    let mut actors: BTreeSet<u32> = BTreeSet::new();
    for q in model.quests.values().filter(|q| q.running) {
        actors.extend(q.fills.values().copied().filter(|&r| r != 0 && r != PLAYER_REF));
    }
    let is_actor = |m: &Model, r: u32| m.world.types.get(&r).is_some_and(|t| t == "ACHR") || m.created_actor(r).is_some();
    let mut sends = Vec::new();
    for r in actors {
        if !is_actor(model, r) {
            continue;
        }
        let place = if model.created.contains_key(&r) { model.runtime_place(r) } else { model.ref_place(r) };
        let Some((space, pos)) = place else { continue };
        let now = location_at(model, space, pos);
        match model.npc_locations.insert(r, now) {
            Some(was) if was != now => sends.push((r, was, now)),
            _ => {}
        }
    }
    let n = sends.len();
    let loc = |f: u32| if f == 0 { Value::none() } else { Value::obj(Handle::form(f), "Location") };
    for (r, old, new) in sends {
        model.events.push(format!("location {r:08X}: {old:08X} -> {new:08X}"));
        send_all(model, vm, r, "OnLocationChange", vec![loc(old), loc(new)]);
    }
    n
}

/// A player's location changed (`OnLocationChange(akOldLoc, akNewLoc)`, docs/re/INTERACTION.md): sent to the player's scripts and
/// the quest aliases the player fills, as the engine sends it to the player's (MQ105PlayerScript sets MQ105 15 on reaching
/// High Hrothgar). Every player's body is the player (0x14) to the scripts, as for the trigger volumes: whichever player of the
/// party arrives, the story's player arrived. A location of 0 is None.
pub fn location_change(model: &mut Model, vm: &mut Vm, old: u32, new: u32) {
    let loc = |f: u32| if f == 0 { Value::none() } else { Value::obj(Handle::form(f), "Location") };
    model.player_location = Some(new); // (the story's player is where the last mover went: GetCurrentLocation)
    send_all(model, vm, PLAYER_REF, "OnLocationChange", vec![loc(old), loc(new)]);
    // ... and the Story Manager's Change Location event (CLOC: the actor R1, the old location L1, the new L2; the layout
    // `Model::start_from_story` already reads), which starts the quests whose nodes take it (MS08ArgueQuest at Whiterun's gate:
    // mq-run round 20, first set by a game's report in leg 4). The member layout is inferred from the data, not decompiled.
    if new != old && std::env::var("SK_STORY_NO_CLOC").is_err() {
        // (SK_STORY_NO_CLOC: the emergency off-switch, the server's OnLocationChange only)
        let mut forms: BTreeMap<String, u32> = [("R1".to_string(), PLAYER_REF)].into_iter().collect();
        if new != 0 {
            forms.insert("L2".to_string(), new); // (into no location: the event has no L2, as leaving Whiterun for the wilds)
        }
        if old != 0 {
            forms.insert("L1".to_string(), old);
        }
        let ev = StoryEvent { ty: "CLOC".into(), forms, values: BTreeMap::new() };
        let started = model.send_story_event(vm, &ev);
        if !started.is_empty() {
            let names: Vec<String> = started.iter().map(|&q| model.name(q)).collect();
            model.events.push(format!("storyevent CLOC {new:08X} -> {}", names.join(" ")));
        }
    }
}

/// A player cast a spell (a shout's word is its word's spell, voice.rs): `OnSpellCast(akSpell)` on the player's scripts and the
/// aliases the player fills, as the engine sends it to the caster's (MQ104PlayerScript: Unrelenting Force's first word,
/// ForcePushSpell 00013E09, sets MQ104 100, which MQ104DragonDeathScene's phase 23 waits for). The cast is the player's own input,
/// reported by its game (server-rs playerin.rs / voice.rs) and checked there; every player is the player (0x14) to the scripts.
pub fn spell_cast(model: &mut Model, vm: &mut Vm, spell: u32) {
    send_all(model, vm, PLAYER_REF, "OnSpellCast", vec![Value::obj(Handle::form(spell), "Form")]);
}

/// A magic effect started on `target`, cast by `caster`: OnEffectStart(akTarget, akCaster) on the effect's scripts (the MGEF's
/// bindings; the script runs as the effect, its properties the MGEF's). mq-run round 95: Call Dragon's CallDragonEffectScript.
pub fn effect_start(model: &mut Model, vm: &mut Vm, effect: u32, target: u32, caster: u32) {
    vm.send_event(model, Handle::form(effect), "OnEffectStart", vec![obj(target), obj(caster)]);
}

/// A player's skill went up: the Story Manager's Skill Increase event (SKIL: the actor R1, the skill's actor value V1; the member
/// layout is inferred from the nodes' data, not decompiled), which starts the quests whose nodes take it (WISkillIncrease01 /
/// 02, the skill-up remarks: mq-run round 20, leg 4's by-report list). The engine sends it from the player's own skill use; the
/// server does not model skill use, so the player's game reports its player's increase (server-rs playerin.rs checks it).
pub fn skill_increase(model: &mut Model, vm: &mut Vm, skill: u32) -> Vec<u32> {
    let forms: BTreeMap<String, u32> = [("R1".to_string(), PLAYER_REF)].into_iter().collect();
    let values: BTreeMap<String, f32> = [("V1".to_string(), skill as f32)].into_iter().collect();
    let ev = StoryEvent { ty: "SKIL".into(), forms, values };
    let started = model.send_story_event(vm, &ev);
    if !started.is_empty() {
        let names: Vec<String> = started.iter().map(|&q| model.name(q)).collect();
        model.events.push(format!("storyevent SKIL {skill} -> {}", names.join(" ")));
    }
    started
}

/// Delivers one sim event to the scripts it concerns. True if it was one the host handles.
pub fn deliver(model: &mut Model, vm: &mut Vm, state: &State, ev: &EventKind) -> bool {
    match ev {
        EventKind::Activated { target, by } => {
            let Some(t) = state.entities.get(target) else { return true };
            send_all(model, vm, t.form, "OnActivate", vec![obj(form_of(state, *by))]);
            true
        }
        ev => {
            if let Some(&Struck { target, by, source }) = ev.get::<Struck>() {
                let Some(t) = state.entities.get(&target) else { return true };
                hit(model, vm, t.form, form_of(state, by), source);
                return true;
            }
            if let Some(&ItemAdded { entity, form, count, from }) = ev.get::<ItemAdded>() {
                // OnItemAdded(akBaseItem, aiItemCount, akItemReference, akSourceContainer) on the player's scripts and its aliases'
                // (MQ101PlayerScript). The item reference is the loose item's entity id: the placed reference's form is the host's to map.
                let who = form_of(state, entity);
                let args = vec![Value::obj(Handle::form(form), "Form"), Value::int(count as i32), obj(from), Value::none()];
                send_all(model, vm, who, "OnItemAdded", args);
                return true;
            }
            if let Some(&Equipped { entity, form, on }) = ev.get::<Equipped>() {
                let who = form_of(state, entity);
                let name = if on { "OnObjectEquipped" } else { "OnObjectUnequipped" };
                send_all(model, vm, who, name, vec![Value::obj(Handle::form(form), "Form"), obj(who)]);
                return true;
            }
            let Some(&Trigger { volume, who, enter }) = ev.get::<Trigger>() else { return false };
            let Some(v) = state.entities.get(&volume) else { return true };
            let name = if enter { "OnTriggerEnter" } else { "OnTriggerLeave" };
            let f = Some(form_of(state, who)).filter(|f| *f != 0).or_else(|| model.last_forms.get(&who).copied()).unwrap_or(0);
            send_all(model, vm, v.form, name, vec![obj(f)]);
            true
        }
    }
}

/// What the scripts' commands ask of the sim's entities, as server inputs (`state` is the world they act on). Commands the
/// sim has no entity for, or that are not world state, are left to the caller.
pub fn inputs_for(state: &State, commands: &[Command]) -> Vec<InputKind> {
    let mut out = Vec::new();
    for c in commands {
        let Some(entity) = entity_of(state, c.target) else { continue };
        let arg_bool = |k: usize, d: bool| c.args.get(k).map_or(d, |v| v.b);
        match c.native.to_ascii_lowercase().as_str() {
            "objectreference.enable" | "objectreference.enablenowait" => out.push(InputKind::Flag { entity, flag: flag::DISABLED, on: false }),
            "objectreference.disable" | "objectreference.disablenowait" => out.push(InputKind::Flag { entity, flag: flag::DISABLED, on: true }),
            "objectreference.setopen" => out.push(InputKind::Flag { entity, flag: flag::OPEN, on: arg_bool(0, true) }),
            "objectreference.lock" => out.push(InputKind::Flag { entity, flag: flag::LOCKED, on: arg_bool(0, true) }),
            _ => {}
        }
    }
    out
}

/// The entity for a static placed reference (a STAT, MSTT, SCOL or ACTI: a wall, a rubble pile, a barricade) a script disables: the sim has no
/// entity for statics until one is switched off, then a disabled `Prop` of that form stands in, and the world leaves its colliders out
/// (phys.rs `add_disabled_statics`). None for anything else or a reference the export does not place.
pub fn disabled_static(model: &Model, form: u32) -> Option<sk_sim::Entity> {
    let r = model.world.refs.get(&form)?;
    if !matches!(model.world.types.get(&r.base).map(String::as_str), Some("STAT" | "MSTT" | "SCOL" | "ACTI")) {
        return None;
    }
    let mut e = sk_sim::Entity::new(form, sk_sim::Kind::Prop, form, sk_sim::state::Vec3::new(r.pos[0], r.pos[1], r.pos[2]), r.rot[2]);
    e.set(flag::DISABLED, true);
    Some(e)
}

/// `Spawn` inputs for the statics the commands disable and the sim has no entity for yet.
pub fn statics_for(model: &Model, state: &State, commands: &[Command]) -> Vec<InputKind> {
    let mut out = Vec::new();
    for c in commands {
        if !matches!(c.native.to_ascii_lowercase().as_str(), "objectreference.disable" | "objectreference.disablenowait") || entity_of(state, c.target).is_some() {
            continue;
        }
        if let Some(e) = disabled_static(model, c.target).filter(|e| !out.iter().any(|i| matches!(i, InputKind::Spawn { entity, .. } if *entity == e.id))) {
            out.push(InputKind::Spawn { entity: e.id, kind: e.kind, form: e.form, pos: e.pos, yaw: e.yaw, flags: e.flags });
        }
    }
    out
}

/// How a placed reference of a sight world stands now, as the story has it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Stands {
    /// where the plugin placed it, shut: it blocks sight
    Blocks,
    /// open (a door's GetOpenState 1; a two-state activator's isOpen, done moving): a door swings to its open pose (no swing data: it
    /// stops blocking), any other reference (a portcullis, Helgen Keep's gate 00090A05) stops blocking
    Open,
    /// disabled by a script: it does not block
    Gone,
}

/// A placed reference as the story's model has it now: disabled by a script (`is_enabled`), open (a door's or a two-state
/// activator's GetOpenState 1: done opening; opening, closing and shut block), else where the plugin placed it.
pub fn stands(m: &Model, f: u32) -> Stands {
    if !m.is_enabled(f) {
        Stands::Gone
    } else if m.open_state(f) == 1 {
        Stands::Open
    } else {
        Stands::Blocks
    }
}

/// (r489) The one answer to "what of these placed references stands out of the way now" for a world that holds their collision as the
/// bank placed it (fights.rs arenas; the sight world above reads `stands` itself): each reference `stands` says is gone (disabled)
/// or open, as `World::set_held_open` takes it, (form, its collision removed too). Gone: removed for sight and bodies. Open, a
/// two-state activator placed shut (Helgen Keep's KeepGate2 000B35AF, raised by MQ101 268's lever): removed for sight and bodies (the
/// bank holds it down). Open, a two-state activator placed open, or a door: left to the world (its placed pose is open already; doors
/// swing by the world's own door state). Sorted, once each.
/// `panels` (the server's `SK_SERVER_GATES`): the bases of `OPEN_HOLDS_NOTHING_BASES` too, however they were placed. (r1031: moved here from the server crate's
/// createdfoes.rs, unchanged, so the model gym's host reads the same rule; the server's `createdfoes::held_open` passes its switch.)
pub fn held_open(m: &Model, placed: impl IntoIterator<Item = u32>, panels: bool) -> Vec<(u32, bool)> {
    let panel = |f: u32| panels && m.world.refs.get(&f).is_some_and(|r| OPEN_HOLDS_NOTHING_BASES.contains(&r.base));
    let mut out: Vec<(u32, bool)> = placed
        .into_iter()
        .filter_map(|f| match stands(m, f) {
            Stands::Blocks => None,
            Stands::Gone => Some((f, true)),
            // (r970, SK_SERVER_GATES) or one placed open whose collision in the bank is its shut pose all the same
            Stands::Open => (m.door_state(f).is_none() && (m.two_state_start(f) == Some(false) || m.two_state_start(f) == Some(true) && panel(f))).then_some((f, true)),
        })
        .collect();
    out.sort_unstable();
    out.dedup();
    out
}

/// The base records whose model is shut in its bind pose and whose open pose holds no floor or wall (simgame/world.rs `OPEN_HOLDS_NOTHING`,
/// each model verified there; the test below reads every base's model back from the bank). Open, one of these is out of the way however it
/// was placed: Helgen Keep's bridge 000945B8 starts raised (`isOpen` 1) while the bank has its deck down.
pub const OPEN_HOLDS_NOTHING_BASES: [u32; 10] = [
    0x0002_3A32, 0x0003_E61A, 0x0003_B2E1, 0x0005_EBE5, // NorPortcullisGate01
    0x0003_E726, // PortcullisLarge01
    0x0004_2EC6, 0x0010_51E4, // NorRetractableBridge01
    0x0006_D024, 0x0006_D023, // ImpPortcullisSmall01
    0x0006_D025, // ImpPortcullisSmallExtended01
];

/// (r1031) What the two-state activators `gates` ask of a sim whose state is all its worlds see (the model gym: every game predicts with its own copy): the
/// entity a scene has for one shows its open state (`flag::OPEN`), and one that stands out of the way (`held_open`) leaves the collision the
/// way a disabled static does, by its stand-in `Prop` (`disabled_static`), and is back when it shuts. Only what differs from `state`.
pub fn gate_inputs(model: &Model, state: &State, gates: &BTreeSet<u32>) -> Vec<InputKind> {
    let mut out = Vec::new();
    let gone = held_open(model, gates.iter().copied(), true);
    for &f in gates {
        if let Some(e) = state.entities.values().find(|e| e.form == f && e.kind == sk_sim::Kind::Activator) {
            let open = model.two_state_open(f).unwrap_or(false);
            if e.has(flag::OPEN) != open {
                out.push(InputKind::Flag { entity: e.id, flag: flag::OPEN, on: open });
            }
        }
        let gone = gone.iter().any(|g| g.0 == f);
        match state.entities.get(&f).filter(|e| e.form == f && e.kind == sk_sim::Kind::Prop) {
            Some(e) if e.has(flag::DISABLED) != gone => out.push(InputKind::Flag { entity: f, flag: flag::DISABLED, on: gone }),
            None if gone => out.extend(disabled_static(model, f).map(|e| InputKind::Spawn { entity: e.id, kind: e.kind, form: e.form, pos: e.pos, yaw: e.yaw, flags: e.flags })),
            _ => {}
        }
    }
    out
}

/// A script's own `Activate` on a reference the sim holds as an activator: the activation (by the activator it names, the
/// player if none) the host delivers next. Returns (activated entity, by).
pub fn activations(state: &State, commands: &[Command]) -> Vec<(EntityId, EntityId)> {
    let mut out = Vec::new();
    for c in commands {
        if !c.native.eq_ignore_ascii_case("ObjectReference.Activate") {
            continue;
        }
        let Some(t) = entity_of(state, c.target).filter(|id| state.entities[id].kind == sk_sim::Kind::Activator) else { continue };
        let by_form = c.args.first().map_or(0, |v| v.h.form);
        let by = state.entities.values().find(|e| e.kind == sk_sim::Kind::Player && (by_form == PLAYER_REF || e.form == by_form)).map_or(t, |e| e.id);
        out.push((t, by));
    }
    out
}

#[cfg(test)]
mod r1031_tests {
    use super::*;
    use sk_sim::{Entity, Kind};

    const GATE: u32 = 0x0009_0A05;
    const BASE: u32 = 0x0006_D024;

    /// A two-state gate placed shut, its state in the sim before and after the story flips it: out of the collision while open (a disabled stand-in, as a
    /// disabled static), back when it shuts, the scene's own entity for it showing the same; nothing asked when nothing differs.
    #[test]
    fn a_flipped_gate_leaves_the_collision_and_comes_back() {
        let mut m = Model::default();
        Rc::make_mut(&mut m.world.refs).insert(GATE, Ref { base: BASE, ..Default::default() });
        Rc::make_mut(&mut m.world.types).insert(BASE, "ACTI".into());
        m.world.scripts.insert(GATE, vec!["default2StateActivator".into()]);
        assert_eq!(m.two_state_start(GATE), Some(false), "placed shut");
        let gates = BTreeSet::from([GATE]);
        let mut st = State::new(0);
        st.insert(Entity::new(7, Kind::Activator, GATE, sk_sim::state::Vec3::ZERO, 0.0));
        assert!(gate_inputs(&m, &st, &gates).is_empty(), "shut in both: nothing to do");
        two_state_activated(&mut m, GATE, 0x90A06);
        let asked = gate_inputs(&m, &st, &gates);
        assert!(matches!(asked[..], [InputKind::Flag { entity: 7, flag: flag::OPEN, on: true }, InputKind::Spawn { entity: GATE, kind: Kind::Prop, form: GATE, flags: flag::DISABLED, .. }]), "{asked:?}");
        st.entities.get_mut(&7).unwrap().set(flag::OPEN, true);
        st.insert(disabled_static(&m, GATE).unwrap());
        assert!(gate_inputs(&m, &st, &gates).is_empty(), "open in both");
        two_state_activated(&mut m, GATE, 0x90A06);
        let asked = gate_inputs(&m, &st, &gates);
        assert!(matches!(asked[..], [InputKind::Flag { entity: 7, flag: flag::OPEN, on: false }, InputKind::Flag { entity: GATE, flag: flag::DISABLED, on: false }]), "{asked:?}");
    }
}
