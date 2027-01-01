//! Loading the quest runtime from a prepared game-data cache (gamedata::prepare): one function the live server's
//! Story and the model gym both call, so both run the same model and VM over the same data.

use super::model::Model;
use super::to_bytes;
use super::vm::Vm;
use std::path::Path;

/// The files the runtime reads from a cache directory: bindings.txt, world.txt, stages.txt (optional), dialogue.txt
/// (optional: without it no info fragments run) and the compiled scripts in scripts/.
pub fn load(dir: &Path) -> Result<(Model, Vm), String> {
    load_files(&Files { bindings: dir.join("bindings.txt"), world: dir.join("world.txt"), stages: dir.join("stages.txt"), dialogue: dir.join("dialogue.txt"), scripts: dir.join("scripts"), npc_ai: Some(dir.join("npc_ai.txt")) })
}

/// Where each file is (the gym's cache keeps them in more than one directory).
pub struct Files {
    pub bindings: std::path::PathBuf,
    pub world: std::path::PathBuf,
    pub stages: std::path::PathBuf,
    pub dialogue: std::path::PathBuf,
    pub scripts: std::path::PathBuf,
    /// NX lines (the NPCs' AI data) when the world.txt has none; optional
    pub npc_ai: Option<std::path::PathBuf>,
}

/// The game's alias factions (`AF <quest> <alias> <faction>`), extracted from Skyrim.esm + Update + the DLCs (mq-run round 124)
pub const ALIAS_FACTIONS: &str = include_str!("../../data/alias-factions.txt");

/// The game's created aliases made In another alias's inventory (`CI <quest> <alias> <base> <create-at alias>`, QUST ALCA flag 0x8000;
/// mq-run round 429): 278 of the 941 created aliases. Catalogues extracted before round 173 write `N` lines without the flag.
pub const CREATED_IN: &str = include_str!("../../data/created-in.txt");

pub fn load_files(f: &Files) -> Result<(Model, Vm), String> {
    let path = |p: &Path| p.to_string_lossy().into_owned();
    let mut model = Model::default();
    model.load_bindings(&path(&f.bindings))?;
    // (mq-run round 124) the quest aliases' factions (QUST ALFC): an export beside bindings.txt wins over the copy built in
    let af = f.bindings.parent().map(|d| d.join("alias_factions.txt")).and_then(|p| std::fs::read_to_string(p).ok());
    model.load_alias_factions(af.as_deref().unwrap_or(ALIAS_FACTIONS));
    // (mq-run round 429) the created-In flags, for a catalogue whose `N` lines carry none (a flagged one already has them all)
    model.load_created_in(CREATED_IN);
    model.load_world(&path(&f.world))?;
    let _ = model.load_stages(&path(&f.stages)); // older caches have none: every fragment of a stage runs
    if let Some(p) = &f.npc_ai {
        let _ = model.load_npc_ai(&path(p));
    }
    let _ = model.load_dialogue(&path(&f.dialogue)); // tools/re/dialogue_export.py; without it no info fragments run
    let vm = vm_over(&mut model, &f.scripts);
    Ok((model, vm))
}

/// `<scripts>/<name>.pex`. Script names are bytes: on unix the path is those bytes; elsewhere (r908, the Windows build) the name
/// as UTF-8 (the game's own script names are ASCII).
pub fn script_file(scripts: &Path, name: &[u8]) -> std::path::PathBuf {
    #[cfg(unix)]
    {
        use std::os::unix::ffi::OsStrExt;
        let file = [scripts.as_os_str().as_bytes(), b"/", name, b".pex"].concat();
        std::ffi::OsStr::from_bytes(&file).into()
    }
    #[cfg(not(unix))]
    {
        scripts.join(format!("{}.pex", String::from_utf8_lossy(name)))
    }
}

/// A VM over a directory of .pex files, with the model's natives bound and the world's globals set.
pub fn vm_over(model: &mut Model, scripts: &Path) -> Vm {
    let scripts = scripts.to_path_buf();
    let mut vm = Vm::new(Box::new(move |n: &str| {
        std::fs::read(script_file(&scripts, &to_bytes(n))).ok()
    }));
    // the engine starts every script instance in its `auto state`; object scripts (triggers, activators) keep their handlers there
    vm.auto_states = true;
    model.bind_natives(&mut vm);
    for (&g, &v) in &model.world.globals {
        model.globals.entry(g).or_insert(v);
    }
    vm
}

/// The quests flagged Run Once (QUST DNAM 0x100, dialogue.txt `Q <form> <edid> flags=<hex> ...`) into `model.run_once`: once
/// stopped, such a quest never starts again (the engine's Start fails, EnsureQuestStarted 0x1403802B0), so a SetStage on it sets
/// nothing. The live server's `Story::load` and the model gym's story both load it here (mq-run round 185: the model gym had no Run
/// Once set, so MQ102's DragonsreachScene2 end fragment, SetStage 150 after MQ102's 200 had stopped it, started MQ102 again, and
/// round 182's reset on a restart put it back at 150). Returns how many.
pub fn load_run_once(model: &mut Model, dialogue_text: &str) -> usize {
    let mut n = 0;
    for l in dialogue_text.lines().filter(|l| l.starts_with("Q ")) {
        let mut w = l.split_whitespace().skip(1);
        let form = w.next().and_then(|f| u32::from_str_radix(f, 16).ok());
        let flags = w.find_map(|x| x.strip_prefix("flags=")).and_then(|f| u32::from_str_radix(f, 16).ok());
        if let (Some(form), Some(flags)) = (form, flags) {
            if flags & 0x100 != 0 {
                model.run_once.insert(form);
                n += 1;
            }
        }
    }
    n
}

/// Quests flagged "Start Game Enabled" (QUST DNAM bit 0) are running from the first moment of a campaign, as in the engine: the
/// generic greeting quests, the main-quest umbrella (MQ00) and the like. Without them the dialogue rules' running list lacks
/// the quests whose Hello lines most NPCs say. Marked running quietly (their start-up stage is not re-run here: the
/// campaign's saved state, restored from the ledger, is where they already are).
///
/// Every one runs, as in the engine: a condition function the rules don't serve is unknown, and refuses only a talk whose
/// result hangs on it (sk_sim::ai::conditions::list_true), so a quest that reads one no longer has to stay out (leaving them
/// out dropped most of an NPC's topics: Orgnar offered one of his six). Returns (marked running, left out: always 0).
pub fn start_game_enabled(model: &mut Model, d: &sk_sim::ai::dialogue::Dialogue) -> (usize, usize) {
    let mut n = 0;
    for (&q, dq) in &d.quests {
        if dq.flags & 1 != 0 {
            let qs = model.quests.entry(q).or_default();
            if !qs.running {
                qs.running = true;
                n += 1;
            }
        }
    }
    (n, 0)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// mq-run round 185: a Run Once quest (DNAM 0x100) that stopped is not started again by a SetStage (MQ102: its scene's end
    /// fragment set 150 after 200 had stopped it); one without the flag restarts, as round 182 has it.
    #[test]
    fn a_stopped_run_once_quest_is_not_started_again_by_a_set_stage() {
        let mut m = Model::default();
        let mut vm = Vm::new(Box::new(|_: &str| None));
        assert_eq!(load_run_once(&mut m, "Q 0004E50D MQ102 flags=100 priority=82\nQ 000D0800 MQ103 flags=11 priority=81\nI 1 2\n"), 1);
        for q in [0x4E50D, 0xD0800] {
            m.start(&mut vm, q);
            m.set_stage(&mut vm, q, 150);
            m.set_stage(&mut vm, q, 200);
            m.stop_quest(&mut vm, q);
            m.set_stage(&mut vm, q, 150);
        }
        assert!(!m.quests[&0x4E50D].running && m.quests[&0x4E50D].stage == 200, "Run Once: stays stopped at 200");
        assert!(m.quests[&0xD0800].running, "not Run Once: the SetStage starts it again");
    }

    #[test]
    fn start_game_enabled_quests_run_from_the_first_moment() {
        // quest 4 is start-enabled though one of its infos reads function 65535, which the rules do not run: it runs too (that
        // info is unknown, not the quest)
        let d = sk_sim::ai::dialogue::Dialogue::parse("Q 00000001 Generic flags=1 priority=0\nQ 00000002 Radiant flags=0 priority=0\nQ 00000003 Both flags=11 priority=0\nQ 00000004 Odd flags=1 priority=0\nD 00000014 T quest=00000004 branch=00000000 cat=0 subtype=0 snam=CUST flags=0 priority=50\nI 00000024 00000014 flags=0 reset=0 shared=00000000 choices=- deleted=0 responses=1\nIC 00000024 0000000000000000ffff000001000000000000000000000000000000ffffffff\n").unwrap();
        let mut m = Model::default();
        assert_eq!(start_game_enabled(&mut m, &d), (3, 0));
        assert!(m.quests[&1].running && m.quests[&3].running && !m.quests.contains_key(&2) && m.quests[&4].running);
    }
}
