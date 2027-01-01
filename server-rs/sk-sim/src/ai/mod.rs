//! NPC AI on the server: Skyrim's own package rules, decompiled from SkyrimVR.exe 1.4.15 (docs/re/AI.md has the
//! addresses, the pseudocode and what is still open). Nothing here is fitted or learned: every rule cites the function
//! it comes from, every constant is a game setting (settings.rs), every random draw is the engine's distribution on
//! sk-sim's counter generator (engine_rng.rs).
//!
//! - autocalc: auto-calculated NPC stats (ACBS 0x10): skills from class and level, health / magicka / stamina
//! - combat:   combat target selection, the group's lost/noticed bookkeeping, the combat style's chances
//! - conditions: the CTDA condition engine (lists, run-on, the condition functions the packages use)
//! - detection: the detection level, the light value, sound events and the request cadence
//! - dialogue: topic and info selection, greetings, the topic menu, said / said-recently, the TopicInfo event
//! - select:   which package an actor runs (PKID order, IsValid, the schedule window) and when it is re-chosen
//! - tree:     how a template package's procedure tree runs (Sequence, Simultaneous, Stacked, Random, leaves)
//! - sandbox:  the Sandbox procedure (Orgnar's SandboxWorking, Delphine's SandboxAndKeepEyeOn)
//! - pursue:   KeepAnEyeOn's trigger and the Pursue (Follow) procedure it starts
//! - find:     the Find procedure's sorted result (Sleep's bed, Eat's chair)
//! - magic:    magic combat AI: cast chances, the casting tree, the equip and skill checks
//! - inventory: CombatInventory's choice of what to equip (queues by score, range, resource budgets, hands)
//! - lighting: detection's indoor inputs: the Sky ambient (cell XCLL / lighting templates) and the imagespace's Sunlight Scale
//! - location: PLDT locations and the "inside the Location" test
//! - talk:     conversations as the server runs them (one per NPC, exactly once, the fragments' events)
//! - travel:   the Travel procedure: its Location, goal, speed, arrival and decisions (done, get up, path, re-path)
//! - escort:   the Escort procedure (r757): the wait test, the cadence, the walk / run choice, arrival (AI.md 17.7, 25.1)
//! - sitsleep: Sit and Sleep (which furniture, getting up, getting in, done)
//! - eat:      Eat (which food: the inventory's or fake food; the eat idle)
//! - wander:   Wander (the wander request, the settle and facing point, the wait between wanders)
//! - scene:    scenes: phases (start and completion conditions, fragments), dialogue / package / timer actions
//! - assault:  assault, alarms, aggression and flee: who joins a fight, who attacks on sight, who runs
//! - process_level: which process level an actor runs at (high ... low), the engine's decision and the low levels' update cadence
//! - crime:    crimes and the guards' alarm: bounties, witnesses, the guard's response, paying and jail
//! - catchup:  the low-process catch-up: the virtual path follower's step, the long gap's schedule replay and placement
//! - process_level: which process level an actor runs at (high ... low), the engine's decision and the low levels' update cadence
//! - idlemarker: UseIdleMarker (the approach, the gait, which idle plays and when the leaf is done)
//!
//! These are decision rules over a per-actor view of the world (`sandbox::SandboxEnv` and plain inputs); the sim's
//! integration (the `Brain`, the motion layer, the state hash) owns the rest.
pub mod acquire;
pub mod activate;
pub mod assault;
pub mod autocalc;
pub mod barks; // (r899: combat barks, SE 43467)
pub mod closemove;
pub mod combat;
pub mod conditions;
pub mod crime;
pub mod detection;
pub mod dialogue;
pub mod dialogue_state;
pub mod eat;
pub mod engine_rng;
pub mod escort;
pub mod fight;
pub mod find;
pub mod flee;
pub mod follow;
pub mod guard;
pub mod idlemarker;
pub mod inventory;
pub mod guard_body;
pub mod lighting;
pub mod location;
pub mod lockdoors;
pub mod magic;
pub mod npc_swing;
pub mod patrol;
pub mod process_level;
pub mod catchup;
pub mod rangedmove;
pub mod pursue;
pub mod sandbox;
pub mod scene;
pub mod select;
pub mod settings;
pub mod sitsleep;
pub mod talk;
pub mod travel;
pub mod tree;
pub mod wait;
pub mod useweapon; // (r869: BGSProcedureUseWeapon, AI.md 17.9)
pub mod wander;

/// A game-data export for the tests (packages.txt, world.txt ...): from SK_CELL_CACHE, ~/.cache/sk-allq/catalog or
/// ~/sk-allq/catalog. They come from the operator's own game files and are never shipped, so a test that needs one
/// returns early (with a note) where it is missing.
#[cfg(test)]
pub fn test_data(name: &str) -> Option<String> {
    let home = std::env::var("HOME").unwrap_or_default();
    let dirs = [std::env::var("SK_CELL_CACHE").unwrap_or_default(), format!("{home}/.cache/sk-allq/catalog"), format!("{home}/sk-allq/catalog")];
    for d in dirs.iter().filter(|d| !d.is_empty()) {
        if let Ok(t) = std::fs::read_to_string(format!("{d}/{name}")) {
            return Some(t);
        }
    }
    eprintln!("note: {name} not found (SK_CELL_CACHE, ~/.cache/sk-allq/catalog, ~/sk-allq/catalog): skipped");
    None
}
