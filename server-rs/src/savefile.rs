//! Where the save puts the world's NPCs at a session's start (`--seed-saves DIR`: the checkpoint every game loads, gym/npc-place-1).
//!
//! The server is the bottled game, and a session that starts from a save starts from that save's world. A placed reference the save has
//! moved (its change form's CHANGE_REFR_MOVE / HAVOK_MOVE / CELL_CHANGED / PROMOTED initial data: the cell or worldspace it is in, its
//! position and its rotation) is where every game that loads the save has it, not at its editor spot. Before this, the server put every
//! NPC at its placed reference: Embry, placed in the Sleeping Giant Inn (-211, 203), stood there on the server while all three games had
//! him outside in Riverwood (the m8ck-cave saves: Tamriel (23097, -44533), where his EmbryLoiter8x9 sandbox is; each game's log `Embry
//! (0003550C) is in 0000003C here`), so the ragdoll scenes needed `!tune npcs.fetchAcross 1` to drag the games' Embry indoors.
//!
//! The format is the engine's own save (UESP "Skyrim Save File Format"; tools/re/ess_scan.py reads the same bytes): the header, the LZ4
//! body, the file location table, the change forms, the form id array. Only the first 27 bytes of a reference's change form are read
//! (RefID cell-or-world, float pos[3], float rot[3]): the engine writes them first whenever the reference moved (initial data types 4, 5
//! and 6); nothing after them is needed here.
//!
//! **No game is the authority.** Every game loads its own copy of the checkpoint (host.ess, Bjorn.ess, Freya.ess); the server reads all of
//! them and takes, per reference, the space the most saves agree on (a save without the reference's change form votes for its placed
//! spot) and, of the saves in that space, the place nearest the others (the medoid: a spot one engine had). A disagreement is logged.
use std::collections::BTreeMap;
use std::path::Path;

/// A reference's place in one save: the space (a worldspace's form outside, the cell's inside) and the position and yaw (radians).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Place {
    pub space: u32,
    pub pos: [f32; 3],
    pub yaw: f32,
}

/// change flags (REFR / ACHR) whose initial data carries the cell and the position
const MOVED: u32 = 0x2 | 0x4 | 0x8 | 0x0200_0000;
const TYPE_ACHR: u8 = 1;
/// the player's reference (each game's own: never seeded)
const PLAYER: u32 = 0x14;

struct R<'a> {
    b: &'a [u8],
    o: usize,
}

impl<'a> R<'a> {
    fn take(&mut self, n: usize) -> Result<&'a [u8], String> {
        let v = self.b.get(self.o..self.o + n).ok_or("short save")?;
        self.o += n;
        Ok(v)
    }
    fn u8(&mut self) -> Result<u8, String> {
        Ok(self.take(1)?[0])
    }
    fn u16(&mut self) -> Result<u16, String> {
        Ok(u16::from_le_bytes(self.take(2)?.try_into().unwrap()))
    }
    fn u32(&mut self) -> Result<u32, String> {
        Ok(u32::from_le_bytes(self.take(4)?.try_into().unwrap()))
    }
    fn wstr(&mut self) -> Result<(), String> {
        let n = self.u16()? as usize;
        self.take(n).map(|_| ())
    }
}

/// An LZ4 block (the save body's compression 2). (r684; r721: the only path, SK_FAST_START's) a match is copied in slices
/// (`copy_match`), not a byte at a time: the same bytes.
fn lz4_block(src: &[u8], size: usize) -> Result<Vec<u8>, String> {
    lz4_block_with(src, size, copy_match)
}

/// `lz4_block` with its match copy given: `copy_match` (`lz4_block`), and in the tests the byte-at-a-time copy it replaced (their
/// reference, `copy_bytewise`), so every block is held to the same bytes.
fn lz4_block_with(src: &[u8], size: usize, copy: impl Fn(&mut Vec<u8>, usize, usize)) -> Result<Vec<u8>, String> {
    let mut out = Vec::with_capacity(size);
    let mut i = 0;
    let byte = |i: usize| src.get(i).copied().ok_or_else(|| "bad lz4".to_string());
    while i < src.len() {
        let token = byte(i)?;
        i += 1;
        let mut lit = (token >> 4) as usize;
        if lit == 15 {
            loop {
                let b = byte(i)?;
                i += 1;
                lit += b as usize;
                if b != 255 {
                    break;
                }
            }
        }
        out.extend_from_slice(src.get(i..i + lit).ok_or("bad lz4 literal")?);
        i += lit;
        if i >= src.len() || out.len() >= size {
            break;
        }
        let off = byte(i)? as usize | (byte(i + 1)? as usize) << 8;
        i += 2;
        let mut ml = (token & 15) as usize;
        if ml == 15 {
            loop {
                let b = byte(i)?;
                i += 1;
                ml += b as usize;
                if b != 255 {
                    break;
                }
            }
        }
        ml += 4;
        if off == 0 || off > out.len() {
            return Err("bad lz4 offset".into());
        }
        let start = out.len() - off;
        copy(&mut out, start, ml);
    }
    Ok(out)
}

/// (r684) An LZ4 match's `ml` bytes from `start` appended as the byte-at-a-time copy appends them. A match that overlaps its own
/// output repeats the `off` bytes before it; what lies from `start` to the end is always whole periods of them, so each slice copied
/// from `start` (doubling) continues the pattern at its phase.
fn copy_match(out: &mut Vec<u8>, start: usize, ml: usize) {
    let mut left = ml;
    while left > 0 {
        let n = (out.len() - start).min(left);
        out.extend_from_within(start..start + n);
        left -= n;
    }
}

/// The save's body (decompressed) and the file offset it stands for.
fn body(b: &[u8]) -> Result<(Vec<u8>, usize), String> {
    body_with(b, lz4_block)
}

/// `body` with its LZ4 decoder given: `lz4_block` (`body`), and in the tests the byte-at-a-time copy's (their reference).
fn body_with(b: &[u8], lz4: impl Fn(&[u8], usize) -> Result<Vec<u8>, String>) -> Result<(Vec<u8>, usize), String> {
    let mut r = R { b, o: 0 };
    if r.take(13)? != b"TESV_SAVEGAME" {
        return Err("not a Skyrim save".into());
    }
    let hsize = r.u32()? as usize;
    let mut h = R { b, o: r.o };
    let version = h.u32()?;
    h.u32()?;
    h.wstr()?;
    h.u32()?;
    h.wstr()?;
    h.wstr()?;
    h.wstr()?;
    h.u16()?;
    h.take(16)?;
    let (w, hgt) = (h.u32()? as usize, h.u32()? as usize);
    let comp = if version >= 12 { h.u16()? } else { 0 };
    r.o += hsize;
    r.o += w * hgt * if version >= 12 { 4 } else { 3 };
    match comp {
        0 => Ok((b.get(r.o..).ok_or("short save")?.to_vec(), r.o)),
        2 => {
            let at = r.o;
            let (ulen, clen) = (r.u32()? as usize, r.u32()? as usize);
            Ok((lz4(r.take(clen)?, ulen)?, at))
        }
        c => Err(format!("compression {c} (zlib) not handled")),
    }
}

/// Every moved actor (ACHR) of a save: form -> its place. (Created references, FF ids, are not the world's placed ones: left out.)
pub fn read_places(bytes: &[u8]) -> Result<BTreeMap<u32, Place>, String> {
    let (recs, ids) = read_change_forms(bytes)?;
    let mut out = BTreeMap::new();
    for (rid, flags, typ, data) in recs {
        if typ != TYPE_ACHR || flags & MOVED == 0 || data.len() < 27 {
            continue;
        }
        let (Some(form), Some(space)) = (resolve(&ids, &rid), resolve(&ids, &data[0..3])) else { continue };
        if space == 0 {
            continue;
        }
        let f = |i: usize| f32::from_le_bytes(data[3 + 4 * i..7 + 4 * i].try_into().unwrap());
        let p = Place { space, pos: [f(0), f(1), f(2)], yaw: f(5) };
        if p.pos.iter().chain([&p.yaw]).all(|c| c.is_finite()) {
            out.insert(form, p);
        }
    }
    Ok(out)
}

/// A RefID (3 bytes) as a form id: kind 0 indexes the save's form id array, kind 1 is a Skyrim.esm form, kind 2 a created one (None).
fn resolve(ids: &[u32], rid: &[u8]) -> Option<u32> {
    let v = (rid[0] as u32) << 16 | (rid[1] as u32) << 8 | rid[2] as u32;
    let (kind, idx) = (v >> 22, v & 0x3F_FFFF);
    match kind {
        0 if idx > 0 => ids.get(idx as usize - 1).copied(),
        1 => Some(idx),
        _ => None,
    }
}

/// The change forms this module reads (ACHR, QUST) and the save's form id array.
#[allow(clippy::type_complexity)]
fn read_change_forms(bytes: &[u8]) -> Result<(Vec<([u8; 3], u32, u8, Vec<u8>)>, Vec<u32>), String> {
    let l = layout(bytes)?;
    Ok((l.recs.clone(), l.ids.clone()))
}

/// The body, the base its location table's offsets count from, that table, the change forms and the form id array.
#[allow(clippy::type_complexity)]
#[derive(Debug, PartialEq)]
struct Layout {
    d: Vec<u8>,
    base: usize,
    table: [u32; 10],
    recs: Vec<([u8; 3], u32, u8, Vec<u8>)>,
    ids: Vec<u32>,
}

/// (r684; r721: the only path, SK_FAST_START's) a seeded start reads each save five times (places, quests, location data, globals and
/// script variables, timers), and each read decompressed the whole body again (1342 of a start's ~13 400 main-thread samples on the
/// Mac). The layouts are kept by the save's content (xxh3 and length: the same bytes, the same layout; other bytes, made again), at
/// most `LAYOUT_MEMO`, and main.rs forgets them all once the seed is read (`forget_layouts`).
static LAYOUTS: std::sync::Mutex<Vec<(u64, usize, std::sync::Arc<Layout>)>> = std::sync::Mutex::new(Vec::new());
pub const LAYOUT_MEMO: usize = 6;

fn layout(bytes: &[u8]) -> Result<std::sync::Arc<Layout>, String> {
    memo_get_or(&LAYOUTS, bytes, LAYOUT_MEMO, || layout_made(bytes))
}

/// The layouts `layout` keeps, dropped (main.rs, after the seed): how many there were.
pub fn forget_layouts() -> usize {
    let mut m = LAYOUTS.lock().unwrap_or_else(|e| e.into_inner());
    let n = m.len();
    m.clear();
    n
}

/// (r684) The value kept for these bytes (their xxh3 and length), else `make`'s, kept: at most `cap`, the oldest dropped first. An
/// error is not kept.
#[allow(clippy::type_complexity)]
fn memo_get_or<T>(memo: &std::sync::Mutex<Vec<(u64, usize, std::sync::Arc<T>)>>, bytes: &[u8], cap: usize, make: impl FnOnce() -> Result<T, String>) -> Result<std::sync::Arc<T>, String> {
    let key = (xxhash_rust::xxh3::xxh3_64(bytes), bytes.len());
    let kept = memo.lock().unwrap_or_else(|e| e.into_inner()).iter().find(|e| (e.0, e.1) == key).map(|e| e.2.clone());
    if let Some(v) = kept {
        return Ok(v);
    }
    let v = std::sync::Arc::new(make()?);
    let mut m = memo.lock().unwrap_or_else(|e| e.into_inner());
    while m.len() >= cap.max(1) {
        m.remove(0);
    }
    m.push((key.0, key.1, v.clone()));
    Ok(v)
}

fn layout_made(bytes: &[u8]) -> Result<Layout, String> {
    layout_of(body(bytes)?)
}

/// The layout of a decompressed body (`body`; the tests' reference gives it the byte-at-a-time copy's, `body_with`).
fn layout_of((d, at): (Vec<u8>, usize)) -> Result<Layout, String> {
    let mut r = R { b: &d, o: 0 };
    r.u8()?;
    let plugins = r.u32()? as usize;
    r.o += plugins;
    let mut t = R { b: &d, o: r.o };
    let mut v = [0u32; 10];
    for x in v.iter_mut() {
        *x = t.u32()?;
    }
    let (cf_off, g3_off, ncf) = (v[4] as usize, v[5] as usize, v[9] as usize);
    // (the location table's offsets count from the file's start as if it weren't compressed: which base, the walk tells)
    let mut found = None;
    for base in [at, at + 8, 0] {
        let Some(start) = cf_off.checked_sub(base) else { continue };
        if let Ok((end, recs)) = change_forms(&d, start, ncf) {
            if Some(end) == g3_off.checked_sub(base) {
                found = Some((base, recs));
                break;
            }
        }
    }
    let (base, recs) = found.ok_or("change forms not found")?;
    // the form id array (a RefID of kind 0 indexes it): the table's first or second entry (a VR save has one u32 more)
    let mut ids: Vec<u32> = Vec::new();
    for off in [v[0] as usize, v[1] as usize] {
        let Some(o) = off.checked_sub(base) else { continue };
        let mut fa = R { b: &d, o };
        let Ok(n) = fa.u32() else { continue };
        if n as usize * 4 + o + 4 > d.len() {
            continue;
        }
        ids = (0..n).filter_map(|_| fa.u32().ok()).collect();
        break;
    }
    Ok(Layout { d, base, table: v, recs, ids })
}

/// A quest as one save has it (its QUST change form): the runtime flags (TESQuest +0xDC: 0x1 running, 0x2 completed, 0x40 failed,
/// 0x100 Run Once), whether it already ran (change flag QUEST_ALREADY_RUN 0x20000000: the byte the engine's Start checks for a Run
/// Once quest, EnsureQuestStarted 0x1403802B0) and its stages with their done flag.
#[derive(Clone, Debug, PartialEq, Eq, Default)]
pub struct SavedQuest {
    /// None: the change form does not carry the flags (change flag 0x2 unset)
    pub flags: Option<u16>,
    pub already_run: bool,
    pub stages: Vec<(u16, bool)>,
}

impl SavedQuest {
    pub fn running(&self) -> bool {
        self.flags.is_some_and(|f| f & 1 != 0)
    }
    pub fn completed(&self) -> bool {
        self.flags.is_some_and(|f| f & 2 != 0)
    }
    /// The stages done, ascending.
    pub fn done(&self) -> Vec<u16> {
        let mut v: Vec<u16> = self.stages.iter().filter(|s| s.1).map(|s| s.0).collect();
        v.sort_unstable();
        v
    }
}

/// QUST change flags: the quest flags (a u16), the script delay (not in the gym's saves: such a form keeps only its flags), the stages
const QUEST_FLAGS: u32 = 0x2;
const QUEST_SCRIPT_DELAY: u32 = 0x4;
const QUEST_ALREADY_RUN: u32 = 0x2000_0000;
const QUEST_STAGES: u32 = 0x0400_0000;
const TYPE_QUST: u8 = 8;

/// A save's vsval (UESP "Skyrim Save File Format": the low two bits say 1, 2 or 3 bytes; the value is the rest).
fn vsval(r: &mut R) -> Result<u32, String> {
    let b0 = r.u8()? as u32;
    Ok(match b0 & 3 {
        0 => b0 >> 2,
        1 => (b0 | (r.u8()? as u32) << 8) >> 2,
        _ => (b0 | (r.u8()? as u32) << 8 | (r.u8()? as u32) << 16) >> 2,
    })
}

/// Every quest a save changed (its QUST change forms): form -> what the save has. The layout was read off the gym's saves (round 28):
/// a u16 of flags when change flag 0x2 is set; with QUEST_STAGES a vsval count of (u16 stage, u8 flags: bit 0 done) entries (MQ101's
/// 124 stages in m8ck-cave, done as its ledger has them); the objectives, aliases and runtime data after them are not read.
pub fn read_quests(bytes: &[u8]) -> Result<BTreeMap<u32, SavedQuest>, String> {
    let (recs, ids) = read_change_forms(bytes)?;
    let mut out = BTreeMap::new();
    for (rid, flags, typ, data) in recs {
        if typ != TYPE_QUST {
            continue;
        }
        let Some(form) = resolve(&ids, &rid) else { continue };
        let mut q = SavedQuest { already_run: flags & QUEST_ALREADY_RUN != 0, ..Default::default() };
        let mut r = R { b: &data, o: 0 };
        if flags & QUEST_FLAGS != 0 {
            q.flags = r.u16().ok();
        }
        if flags & QUEST_STAGES != 0 && flags & QUEST_SCRIPT_DELAY == 0 {
            let n = vsval(&mut r).unwrap_or(0);
            for _ in 0..n {
                let (Ok(s), Ok(f)) = (r.u16(), r.u8()) else { break };
                q.stages.push((s, f & 1 != 0));
            }
        }
        out.insert(form, q);
    }
    Ok(out)
}

/// The quests the saves agree on: per quest any save changed, the state most saves have (a save without its change form votes for the
/// plugin's: not seeded), ties to the earlier save. Returns (quest -> its state, a line per disagreement).
pub fn quest_consensus(saves: &[(String, BTreeMap<u32, SavedQuest>)]) -> (BTreeMap<u32, SavedQuest>, Vec<String>) {
    let mut forms: Vec<u32> = saves.iter().flat_map(|(_, m)| m.keys().copied()).collect();
    forms.sort_unstable();
    forms.dedup();
    let (mut out, mut disputed) = (BTreeMap::new(), Vec::new());
    let key = |q: Option<&SavedQuest>| q.map(|q| (q.running(), q.completed(), q.already_run, q.done()));
    for form in forms {
        let votes: Vec<Option<&SavedQuest>> = saves.iter().map(|(_, m)| m.get(&form)).collect();
        let mut tally: Vec<(usize, usize)> = Vec::new(); // (the first save with this state, how many saves)
        for (i, v) in votes.iter().enumerate() {
            match tally.iter_mut().find(|t| key(votes[t.0]) == key(*v)) {
                Some(t) => t.1 += 1,
                None => tally.push((i, 1)),
            }
        }
        let mut best = tally[0];
        for &t in &tally[1..] {
            if t.1 > best.1 {
                best = t;
            }
        }
        if tally.len() > 1 {
            let each: Vec<String> = votes
                .iter()
                .zip(saves)
                .map(|(v, (n, _))| match v {
                    Some(q) => format!("{n} {} at {}", if q.running() { "running" } else { "not running" }, q.done().last().map_or("-".into(), |s| s.to_string())),
                    None => format!("{n} unchanged"),
                })
                .collect();
            disputed.push(format!("quest {form:08X}: the saves disagree ({}): {}'s taken", each.join("; "), saves[best.0].0));
        }
        if let Some(q) = votes[best.0] {
            out.insert(form, q.clone());
        }
    }
    (out, disputed)
}

/// Every `*.ess` of a checkpoint directory's quests (sorted by name), agreed (`quest_consensus`), with the log lines.
pub fn quests_from_dir(dir: &Path) -> (BTreeMap<u32, SavedQuest>, Vec<String>) {
    let mut log = Vec::new();
    let mut files: Vec<_> = std::fs::read_dir(dir).into_iter().flatten().flatten().map(|e| e.path()).filter(|p| p.extension().is_some_and(|x| x == "ess")).collect();
    files.sort();
    let mut each = Vec::new();
    for p in files {
        match std::fs::read(&p).map_err(|e| e.to_string()).and_then(|b| read_quests(&b)) {
            Ok(m) => {
                log.push(format!("seed: {}: {} changed quests ({} running)", p.display(), m.len(), m.values().filter(|q| q.running()).count()));
                each.push((p.file_name().unwrap_or_default().to_string_lossy().into_owned(), m));
            }
            Err(e) => log.push(format!("seed: {}: quests not read ({e}): left out", p.display())),
        }
    }
    let (q, disputed) = quest_consensus(&each);
    log.extend(disputed.iter().take(12).map(|d| format!("seed: {d}")));
    if disputed.len() > 12 {
        log.push(format!("seed: ... {} quests the saves disagree on in all", disputed.len()));
    }
    (q, log)
}

/// (r787, 12-17) A QUST change form's stages and objectives by their own change flags, read off the gym's saves (m8ck-cave's three, and
/// mqrun-01-mq102's export, whose ledger's `objectives` lines are the server's record of the same display): the stages under 0x80000000
/// (CHANGE_QUEST_STAGES: 00105A60 has objectives and no stages, flags 34000002, and its objectives start right after the flags), the
/// objectives under 0x20000000 (CHANGE_QUEST_OBJECTIVES): a vsval count of (u32 index, u32 state) after the stages. The rest (0x10000000
/// the aliases: a byte, then a u32 count of (u32 alias, RefID) entries; 0x04000000, 0x08000000) follows and is not read. (`read_quests`
/// keys the stages on 0x04000000 and calls 0x20000000 "already run": every one of these saves' quests with stages has both bits, and a
/// quest without its stages there reads a count of 0 or a stray entry, so its reads stand; noted in out/reports/r787/NOTES.md.)
const QUEST_STAGES_FLAG: u32 = 0x8000_0000;
const QUEST_OBJECTIVES: u32 = 0x2000_0000;

/// (r787, 12-17) An objective's state as the engine keeps it (RE::QUEST_OBJECTIVE_STATE: 0 dormant, 1 displayed, 2 completed, 3 completed
/// and displayed, 4 failed, 5 failed and displayed) as the server's record names it, the plugin's own map (Quests.cpp ReportObjectives:
/// kDisplayed -> d; kCompleted, kCompletedDisplayed -> c; kFailed, kFailedDisplayed -> f). None: dormant (not shown).
pub fn objective_state(s: u32) -> Result<Option<&'static str>, String> {
    Ok(match s {
        0 => None,
        1 => Some("displayed"),
        2 | 3 => Some("completed"),
        4 | 5 => Some("failed"),
        _ => return Err(format!("objective state {s}: not one the engine has")),
    })
}

/// (r787, 12-17) Every RUNNING quest's objectives a save shows (its QUST change form's objectives: the journal and the compass the game
/// shows after loading it): quest -> [(index, "displayed" | "completed" | "failed")], by index, dormant ones left out. Running quests
/// only, as the plugin reports them (Quests.cpp ReportObjectives; a stopped quest's objectives show nothing, and SyncObjectives does
/// nothing on one). Strict per quest: a form whose objectives do not read (a script delay before them: never in the gym's saves; a state
/// the engine has not; data short) is left out, said in the error list.
#[allow(clippy::type_complexity)]
pub fn read_objectives(bytes: &[u8]) -> Result<(BTreeMap<u32, Vec<(i32, &'static str)>>, Vec<String>), String> {
    let (recs, ids) = read_change_forms(bytes)?;
    let (mut out, mut bad) = (BTreeMap::new(), Vec::new());
    for (rid, flags, typ, data) in recs {
        if typ != TYPE_QUST || flags & QUEST_OBJECTIVES == 0 {
            continue;
        }
        let Some(form) = resolve(&ids, &rid) else { continue };
        let one = || -> Result<Option<Vec<(i32, &'static str)>>, String> {
            if flags & QUEST_SCRIPT_DELAY != 0 {
                return Err("a script delay before them (a layout not read)".into());
            }
            let mut r = R { b: &data, o: 0 };
            let qflags = if flags & QUEST_FLAGS != 0 { r.u16()? } else { 0 };
            if qflags & 1 == 0 {
                return Ok(None); // (not running: its objectives show nothing)
            }
            if flags & QUEST_STAGES_FLAG != 0 {
                let n = vsval(&mut r)? as usize;
                r.take(n * 3)?;
            }
            let mut v = Vec::new();
            for _ in 0..vsval(&mut r)? {
                let (i, s) = (r.u32()? as i32, r.u32()?);
                if let Some(state) = objective_state(s)? {
                    v.push((i, state));
                }
            }
            v.sort_unstable();
            Ok(Some(v))
        };
        match one() {
            Ok(Some(v)) if !v.is_empty() => {
                out.insert(form, v);
            }
            Ok(_) => {}
            Err(e) => bad.push(format!("quest {form:08X}: objectives not read ({e})")),
        }
    }
    Ok((out, bad))
}

/// (r787, 12-17) The start saves' objectives (`read_objectives`), the one most saves show per quest (a save without the quest's objectives
/// votes for none; ties to the earlier save, as `vote`), with a log line per save and per disagreement.
#[allow(clippy::type_complexity)]
pub fn objectives_from_dir(dir: &Path) -> (BTreeMap<u32, Vec<(i32, &'static str)>>, Vec<String>) {
    let mut log = Vec::new();
    let each: Vec<(String, BTreeMap<u32, Vec<(i32, &'static str)>>)> = each_save(dir, "objectives", read_objectives, &mut log)
        .into_iter()
        .map(|(n, (m, bad))| {
            log.extend(bad.iter().map(|b| format!("seed: {n}: {b}")));
            log.push(format!("seed: {n}: {} running quests show objectives", m.len()));
            (n, m)
        })
        .collect();
    let (agreed, disputed) = vote(&each);
    log.extend(disputed.iter().map(|(q, v)| format!("seed: quest {q:08X}'s objectives: the saves disagree ({v}): the majority's taken")));
    (agreed, log)
}

/// (r787, 12-17) The switch: `SK_SEED_OBJECTIVES=1` gives a seeded server the start saves' objective display (`objectives_from_dir`) for
/// every quest its ledger has no `objectives` record of (the ledger's own wins); default OFF: none, as before (the 10-29 seed m8ck-cave's
/// ledger has none, so every game's compass was its own save's, and a sim game's was empty).
/// On by default since 12-17 (batch 448; =0 off): build 447's combined A/B ran it at the gym's seed loads (41 of its lines) with no
/// regression of its own; quest-objective-sync passed with it.
pub fn seed_objectives_on() -> bool {
    std::env::var("SK_SEED_OBJECTIVES").map_or(true, |v| v != "0") // (r787, 12-17)
}

/// (mq-run round 223) A location's change form (type 38, BGSLocation) carries the keyword data the scripts set on it
/// (`Location.SetKeywordData`: BGSLocation +0xD0) under change flag 0x40000000 (CHANGE_LOCATION_KEYWORDDATA). The layout, read off the
/// qMQ302ay-cave saves: a vsval count of (RefID keyword, f32 value) pairs. Hjaalmarch 0001676E holds `04 42A456 3F800000` (one entry,
/// CWOwner 0002A456 = 1.0: the Imperials) and Winterhold 0001676B `04 42A456 40000000` (CWOwner 2.0: the Stormcloaks), the vanilla
/// start CWScript's set-up gives them. The LCTN record itself has no keyword data (its value before any script is 0).
const TYPE_LCTN: u8 = 38;
const LOCATION_KEYWORDDATA: u32 = 0x4000_0000;

/// Every location keyword value a save holds: (location, keyword) -> value.
pub fn read_location_data(bytes: &[u8]) -> Result<BTreeMap<(u32, u32), f32>, String> {
    let (recs, ids) = read_change_forms(bytes)?;
    let mut out = BTreeMap::new();
    for (rid, flags, typ, data) in recs {
        if typ != TYPE_LCTN || flags & LOCATION_KEYWORDDATA == 0 {
            continue;
        }
        let Some(loc) = resolve(&ids, &rid) else { continue };
        let mut r = R { b: &data, o: 0 };
        let n = vsval(&mut r).unwrap_or(0);
        for _ in 0..n {
            let (Ok(k), Ok(v)) = (r.take(3).map(|k| resolve(&ids, k)), r.u32()) else { break };
            if let Some(k) = k {
                out.insert((loc, k), f32::from_bits(v));
            }
        }
    }
    Ok(out)
}

/// The location keyword data the saves agree on: per (location, keyword) any save has, the value most saves have (a save without it
/// votes 0, the value before any script); the disputed ones, a line each.
pub fn location_data_consensus(saves: &[(String, BTreeMap<(u32, u32), f32>)]) -> (BTreeMap<(u32, u32), f32>, Vec<String>) {
    let keys: std::collections::BTreeSet<(u32, u32)> = saves.iter().flat_map(|(_, m)| m.keys().copied()).collect();
    let (mut out, mut disputed) = (BTreeMap::new(), Vec::new());
    for k in keys {
        let mut votes: Vec<(u32, usize)> = Vec::new();
        for (_, m) in saves {
            let v = m.get(&k).copied().unwrap_or(0.0).to_bits();
            match votes.iter_mut().find(|x| x.0 == v) {
                Some(x) => x.1 += 1,
                None => votes.push((v, 1)),
            }
        }
        votes.sort_by(|a, b| b.1.cmp(&a.1));
        if votes.len() > 1 {
            disputed.push(format!("location {:08X} keyword {:08X}: the saves disagree ({})", k.0, k.1, votes.iter().map(|(v, n)| format!("{} x{n}", f32::from_bits(*v))).collect::<Vec<_>>().join(", ")));
        }
        let v = f32::from_bits(votes[0].0);
        if v != 0.0 {
            out.insert(k, v);
        }
    }
    (out, disputed)
}

/// The start saves' location keyword data (`read_location_data`, agreed across the games' saves), with a log.
pub fn location_data_from_dir(dir: &Path) -> (BTreeMap<(u32, u32), f32>, Vec<String>) {
    let mut log = Vec::new();
    let mut files: Vec<_> = std::fs::read_dir(dir).into_iter().flatten().flatten().map(|e| e.path()).filter(|p| p.extension().is_some_and(|x| x == "ess")).collect();
    files.sort();
    let mut each = Vec::new();
    for p in files {
        match std::fs::read(&p).map_err(|e| e.to_string()).and_then(|b| read_location_data(&b)) {
            Ok(m) => each.push((p.file_name().unwrap_or_default().to_string_lossy().into_owned(), m)),
            Err(e) => log.push(format!("seed: {}: location data not read ({e}): left out", p.display())),
        }
    }
    let (d, disputed) = location_data_consensus(&each);
    log.extend(disputed.iter().take(12).map(|d| format!("seed: {d}")));
    (d, log)
}

/// The switch: `SK_SEED_LOCATION_DATA=0` reads no location keyword data from the start saves (every value 0 on a seeded server, as
/// before round 223).
pub fn seed_location_data_on() -> bool {
    std::env::var("SK_SEED_LOCATION_DATA").map_or(true, |v| v != "0")
}

/// (mq-run round 226) The global variables' values (the save's global data table 1, type 3: UESP "Save File Format", "Global
/// Variables": a vsval count of (RefID global, f32 value)). Every GLOB the game has is there (940 in each qMQ302ay-cave save), so this is
/// the campaign's whole table, read strictly: the entry must end where its length says.
pub fn read_globals(bytes: &[u8]) -> Result<BTreeMap<u32, f32>, String> {
    let l = layout(bytes)?;
    let mut g = R { b: &l.d, o: (l.table[2] as usize).checked_sub(l.base).ok_or("global data 1 offset")? };
    for _ in 0..l.table[6] {
        let (t, n) = (g.u32()?, g.u32()? as usize);
        let chunk = g.take(n)?;
        if t != 3 {
            continue;
        }
        return global_vars(chunk, &l.ids);
    }
    Err("no global variables entry".into())
}

fn global_vars(chunk: &[u8], ids: &[u32]) -> Result<BTreeMap<u32, f32>, String> {
    let mut r = R { b: chunk, o: 0 };
    let mut out = BTreeMap::new();
    for _ in 0..vsval(&mut r)? {
        let k = r.take(3)?;
        let v = f32::from_bits(r.u32()?);
        out.insert(resolve(ids, k).ok_or("global's RefID not resolved")?, v);
    }
    if r.o != chunk.len() {
        return Err(format!("global variables: {} bytes left over", chunk.len() - r.o));
    }
    Ok(out)
}

/// The calendar's globals (GameYear 35, GameMonth 36, GameDay 37, GameHour 38, GameDaysPassed 39, TimeScale 3A): the server's world clock
/// keeps time (Model::global_value), so a save's are never seeded (they also differ per game: each save was made at its own moment).
pub fn calendar_global(g: u32) -> bool {
    (0x35..=0x3A).contains(&g)
}

/// Per key, the value most saves have (a save without the key votes None: not seeded); ties to the earlier save. The disputed keys
/// come back with their votes.
fn vote<K: Ord + Clone, V: Clone + std::fmt::Debug>(saves: &[(String, BTreeMap<K, V>)]) -> (BTreeMap<K, V>, Vec<(K, String)>) {
    let keys: std::collections::BTreeSet<K> = saves.iter().flat_map(|(_, m)| m.keys().cloned()).collect();
    let (mut out, mut disputed) = (BTreeMap::new(), Vec::new());
    for k in keys {
        let mut votes: Vec<(String, Option<V>, usize)> = Vec::new();
        for (_, m) in saves {
            let v = m.get(&k).cloned();
            let key = format!("{v:?}");
            match votes.iter_mut().find(|x| x.0 == key) {
                Some(x) => x.2 += 1,
                None => votes.push((key, v, 1)),
            }
        }
        votes.sort_by(|a, b| b.2.cmp(&a.2));
        if votes.len() > 1 {
            disputed.push((k.clone(), votes.iter().map(|(s, _, n)| format!("{s} x{n}")).collect::<Vec<_>>().join(", ")));
        }
        if let Some(v) = votes.swap_remove(0).1 {
            out.insert(k, v);
        }
    }
    (out, disputed)
}

/// Reads each `*.ess` of a directory with `read` (sorted by name; one that does not read is left out, and said).
fn each_save<T>(dir: &Path, what: &str, read: impl Fn(&[u8]) -> Result<T, String>, log: &mut Vec<String>) -> Vec<(String, T)> {
    let mut files: Vec<_> = std::fs::read_dir(dir).into_iter().flatten().flatten().map(|e| e.path()).filter(|p| p.extension().is_some_and(|x| x == "ess")).collect();
    files.sort();
    let mut each = Vec::new();
    for p in files {
        match std::fs::read(&p).map_err(|e| e.to_string()).and_then(|b| read(&b)) {
            Ok(m) => each.push((p.file_name().unwrap_or_default().to_string_lossy().into_owned(), m)),
            Err(e) => log.push(format!("seed: {}: {what} not read ({e}): left out", p.display())),
        }
    }
    each
}

/// `SK_SAVED_DEAD` (r951, 2026-12-22; default ON, `=0` off, as before): who is dead in the start saves is read from them at the seed and
/// is the server's own record (main.rs), not learnt later from a player's game (r791's reports): build 458's regions ran those corpses alive.
pub fn saved_dead_on() -> bool {
    std::env::var("SK_SAVED_DEAD").map_or(true, |v| v != "0")
}

/// `SK_LEGACY_STARTS_DEAD` (r1125, 12-29; default ON, `=0` off, as before): a checkpoint's `dead 0` without its `D 1` line does not raise a
/// character the game data places dead. Whole leg 05c (batch-1229-1019/1eb2e9a3, checkpoint of 12-18): 4 of 1504 started dead; 19 of
/// Ustengrav's corpses fought on the server while dead on every screen, 933 of the 1093 hits on the party, 14 downs.
pub fn legacy_starts_dead_on() -> bool {
    std::env::var("SK_LEGACY_STARTS_DEAD").map_or(true, |v| v != "0")
}

/// (r951) An actor's life state in its ACHR change form (Actor +0xC0 bits 21-24: 0 alive, 1 dying, 2 dead, 6 restrained, 7 bleeding out).
/// The engine writes it (`Actor::SaveGame` VR 0x1405FC0D0, then `ActorState`'s 0x1406453C0; docs/re/AI.md 33) after two parts of no fixed
/// length (the reference's and the process's), in a run of fixed fields: +0x270 u8 (0xFF), +0xE4 f32, +0x108 f32 (-1.0), ten more of 4
/// bytes, the base's weight f32, a RefID, then the state: u16 (14 bits), sit, fly, LIFE, knock, attack, five flags, weapon, flag, u8 (2
/// bits), three flags. The run is found by that shape. None: nowhere, or in two places that differ (that save then says nothing).
fn life_state(data: &[u8]) -> Option<u8> {
    const RUN: usize = 1 + 13 * 4 + 3;
    let mut found = None;
    for s in 8..data.len().saturating_sub(RUN + 17) {
        if data[s] != 0xFF || data[s + 5..s + 9] != [0, 0, 0x80, 0xBF] {
            continue;
        }
        let weight = f32::from_le_bytes(data[s + 49..s + 53].try_into().unwrap());
        let a = &data[s + RUN..s + RUN + 18];
        // (the largest value each byte's own bits hold)
        let most = [0x3F, 15, 7, 8, 7, 15, 1, 1, 1, 1, 1, 7, 1, 3, 1, 1, 1];
        if !(0.0..=100.0).contains(&weight) || a[1..].iter().zip(most).any(|(b, m)| *b > m) {
            continue;
        }
        match found {
            Some(l) if l != a[4] => return None,
            _ => found = Some(a[4]),
        }
    }
    found
}

/// (r951) Every placed actor of a save with a change form: form -> its life state (None: not found in its record).
pub fn read_life_states(bytes: &[u8]) -> Result<BTreeMap<u32, Option<u8>>, String> {
    let (recs, ids) = read_change_forms(bytes)?;
    Ok(recs.iter().filter(|r| r.2 == TYPE_ACHR).filter_map(|(rid, _, _, data)| Some((resolve(&ids, rid)?, life_state(data)))).filter(|x| x.0 != PLAYER && x.0 != 0).collect())
}

/// (r951) Who the start saves have dead: the actors most of them have dying or dead. A save with no record of one votes for the game data's
/// state (alive: the ones placed dead are starts_dead.txt's, not asked here); a record whose life state is not found says nothing; a tie is
/// the data's too. No save, the host's included, decides alone against the others. With a log of the ones they disagree on.
pub fn deaths_agreed(saves: &[(String, BTreeMap<u32, Option<u8>>)]) -> (Vec<u32>, Vec<String>) {
    let dead = |l: u8| l == 1 || l == 2;
    let some: std::collections::BTreeSet<u32> = saves.iter().flat_map(|(_, m)| m.iter().filter(|(_, l)| l.is_some_and(dead)).map(|(f, _)| *f)).collect();
    let (mut out, mut split) = (Vec::new(), Vec::new());
    for f in some {
        let votes: Vec<(&str, bool)> = saves.iter().filter_map(|(n, m)| match m.get(&f) {
            Some(None) => None,
            Some(Some(l)) => Some((n.as_str(), dead(*l))),
            None => Some((n.as_str(), false)),
        }).collect();
        let n = votes.iter().filter(|v| v.1).count();
        let is = 2 * n > votes.len();
        if is {
            out.push(f);
        }
        if n != saves.len() {
            split.push(format!("seed: {f:08X} is dead in {} of {} saves that say ({}): {}", n, votes.len(),
                votes.iter().filter(|v| v.1).map(|v| v.0).collect::<Vec<_>>().join(", "), if is { "dead" } else { "alive, as the game data has it" }));
        }
    }
    let mut log = vec![format!("seed: {} actors dead by the start saves' vote, {} they disagree on", out.len(), split.len())];
    log.extend(split.into_iter().take(40));
    (out, log)
}

impl Seeds {
    /// (r951) The saves' dead the server's record takes: not one its own checkpoint knows the state of (`ServerWorld::dead_known`, or dead
    /// there already), nor one its ledger has a word on (`ledger`: a kill, a resurrection), nor a created reference. State only: no kill, no
    /// credit, no loot, no stage (main.rs gives them to the ledger, which tells every game: the one whose save has it alive too).
    pub fn dead_to_take(&self, ledger: impl Fn(u32) -> bool, actor: impl Fn(u32) -> bool) -> Vec<u32> {
        let known = |f: u32| self.server.as_ref().is_some_and(|w| w.dead_known && w.actors.contains_key(&f));
        self.dead.iter().copied().filter(|&f| f < 0xFD00_0000 && f != PLAYER && !known(f) && !ledger(f) && actor(f)).collect()
    }
}

/// (r951) `deaths_agreed` of a directory's saves.
pub fn deaths_from_dir(dir: &Path) -> (Vec<u32>, Vec<String>) {
    let mut log = Vec::new();
    let each = each_save(dir, "life states", read_life_states, &mut log);
    let (dead, more) = deaths_agreed(&each);
    log.extend(more);
    (dead, log)
}

/// The start saves' globals agreed across the games' saves (majority, as `location_data_consensus`), the calendar's left out, with a log.
pub fn globals_from_dir(dir: &Path) -> (BTreeMap<u32, f32>, Vec<String>) {
    let mut log = Vec::new();
    let each = each_save(dir, "globals", read_globals, &mut log);
    let (mut g, disputed) = vote(&each);
    g.retain(|k, _| !calendar_global(*k));
    let disputed: Vec<_> = disputed.into_iter().filter(|(k, _)| !calendar_global(*k)).collect();
    log.push(format!("seed: {} globals the saves disagree on (the majority's taken)", disputed.len()));
    log.extend(disputed.iter().take(12).map(|(k, v)| format!("seed: global {k:08X}: {v}")));
    (g, log)
}

/// (r874) The world clock's start from the start saves: GameDaysPassed (0x39) and TimeScale (0x3A), the save being the server's own
/// input (never a game's report). Each game saved at its own moment, so the days are the saves' median (the middle save; of two, the
/// earlier), and the timescale the majority's. None when no save has GameDaysPassed.
pub fn calendar_from_dir(dir: &Path) -> (Option<(f64, f64)>, Vec<String>) {
    let mut log = Vec::new();
    let each = each_save(dir, "the calendar", read_globals, &mut log);
    (calendar_of(&each), log)
}

/// The vote of `calendar_from_dir` over each save's globals: (game days passed, timescale; 0 when no save has one).
pub fn calendar_of(each: &[(String, BTreeMap<u32, f32>)]) -> Option<(f64, f64)> {
    let mut days: Vec<f64> = each.iter().filter_map(|(_, g)| g.get(&0x39).map(|&d| d as f64)).filter(|d| d.is_finite() && *d >= 0.0).collect();
    if days.is_empty() {
        return None;
    }
    days.sort_by(|a, b| a.partial_cmp(b).unwrap_or(std::cmp::Ordering::Equal));
    let d = days[(days.len() - 1) / 2];
    let scales: Vec<(String, BTreeMap<u32, u32>)> =
        each.iter().map(|(n, g)| (n.clone(), g.get(&0x3A).map(|&v| (0x3Au32, v.to_bits())).into_iter().collect())).collect();
    let (s, _) = vote(&scales);
    Some((d, s.get(&0x3A).map_or(0.0, |&b| f32::from_bits(b) as f64)))
}

/// The switch: `SK_SEED_GLOBALS=0` seeds no globals from the start saves (the plugin's values, as before round 226).
pub fn seed_globals_on() -> bool {
    std::env::var("SK_SEED_GLOBALS").map_or(true, |v| v != "0")
}

/// (mq-run round 226) The player's factions: the player's base NPC_ (00000007) change form under CHANGE_ACTOR_BASE_FACTIONS (0x40) holds
/// the whole faction list as the game has it now, a vsval count of (RefID faction, i8 rank). Read off the qMQ302ay-cave saves (flags
/// 0x870 and 0x2000A78): the list starts the data, the plugin's four (0009E0C9, 000F2073, PlayerFaction 00000DB1, 0008F3E8: assault.txt
/// NF 00000007) first, then the ones the game's scripts added (Dawnguard's 04017EBD and 04031846, 0002C6C8) and a removed one at
/// rank -1 (Bjorn's 000B80FE). Strict: a form with the base data, form flags or attributes bits (0x1, 0x2, 0x4: data that might come
/// first, never seen here) reads nothing. None: the save has the plugin's list.
const TYPE_NPC: u8 = 9;
const PLAYER_NPC: u32 = 0x7;
const NPC_FACTIONS: u32 = 0x40;
pub fn read_player_factions(bytes: &[u8]) -> Result<Option<BTreeMap<u32, i32>>, String> {
    let (recs, ids) = read_change_forms(bytes)?;
    for (rid, flags, typ, data) in recs {
        if typ != TYPE_NPC || resolve(&ids, &rid) != Some(PLAYER_NPC) || flags & NPC_FACTIONS == 0 {
            continue;
        }
        if flags & 0x7 != 0 {
            return Err(format!("the player's NPC_ change flags {flags:08X}: data before the faction list not read"));
        }
        let mut r = R { b: &data, o: 0 };
        let mut out = BTreeMap::new();
        for _ in 0..vsval(&mut r)? {
            let f = resolve(&ids, r.take(3)?).ok_or("faction RefID not resolved")?;
            out.insert(f, r.u8()? as i8 as i32);
        }
        return Ok(Some(out));
    }
    Ok(None)
}

/// The start saves' player faction lists, each save's own (by file name), and the one most saves agree on per faction (a save without
/// the faction votes for not changed): the story's player is the party, whose record takes that one. With a log.
#[allow(clippy::type_complexity)]
pub fn player_factions_from_dir(dir: &Path) -> (BTreeMap<u32, i32>, Vec<(String, BTreeMap<u32, i32>)>, Vec<String>) {
    let mut log = Vec::new();
    let each: Vec<(String, BTreeMap<u32, i32>)> = each_save(dir, "player factions", read_player_factions, &mut log).into_iter().map(|(n, m)| (n, m.unwrap_or_default())).collect();
    let (agreed, disputed) = vote(&each);
    for (n, m) in &each {
        log.push(format!("seed: {n}'s player factions [{}]", m.iter().map(|(f, r)| format!("{f:08X}:{r}")).collect::<Vec<_>>().join(" ")));
    }
    log.extend(disputed.iter().map(|(k, v)| format!("seed: player faction {k:08X}: the saves disagree ({v})")));
    (agreed, each, log)
}

/// The switch: `SK_SEED_PLAYER_FACTIONS=0` seeds no player factions from the start saves.
pub fn seed_player_factions_on() -> bool {
    std::env::var("SK_SEED_PLAYER_FACTIONS").map_or(true, |v| v != "0")
}

/// (mq-run round 181) A script update registration a save holds: the object (a form, or a quest's alias), whether it counts game time
/// (RegisterFor[Single]UpdateGameTime: OnUpdateGameTime) or real time (RegisterFor[Single]Update: OnUpdate), single or repeating, and
/// what is left and the interval: real time in milliseconds, game time in thousandths of a game day (the engine's own units: Serana's
/// `RegisterForUpdateGameTime(24)` is 1000, Favor's 0.2 h is 8, BYOH's single 1 h is 41).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SavedTimer {
    pub form: u32,
    pub alias: i32,
    pub game: bool,
    pub single: bool,
    pub left: u32,
    pub interval: u32,
}

impl SavedTimer {
    /// The event the engine sends when it is due.
    pub fn event(&self) -> &'static str {
        if self.game {
            "OnUpdateGameTime"
        } else {
            "OnUpdate"
        }
    }
    /// What is left: game days (game time) or seconds (real time).
    pub fn left_units(&self) -> f64 {
        self.left as f64 / 1000.0
    }
    /// The interval (0 for a single update): game days or seconds.
    pub fn interval_units(&self) -> f64 {
        if self.single {
            0.0
        } else {
            self.interval as f64 / 1000.0
        }
    }
}

/// The Papyrus VM's chunk (global data type 1001) of an SSE/VR save, read as far as the update registrations, strictly: any count or id
/// that does not hold reads nothing (an error, never a guess). The layout is UESP's "Save File Format/Papyrus" with the SSE widths the
/// real saves show (string table indices u32, object and array ids u64, a script instance 20 bytes), read clean-room from that
/// description and checked against the gym's checkpoint saves (mq-run round 181: every section's ids and counts line up, through the
/// stack frames' opcodes to the "other data" part). After the VM's own part (`saveFileVersion` on), three (u32, u32) lists (the
/// Utility.Wait stacks: not read further), then the real-time update list and the game-time update list, each a u32 count of
/// 16-byte entries: u8 kind (0 repeating, 1 single), u32 left, u32 interval, then the object's handle as the script instance table has
/// it (u16 0, u16 alias or 0xFFFF for the form itself, RefID). Verified: Serana's repeating 24 h (DLC1SeranaLevelingScript OnInit)
/// reads (game days x 1000 + left) mod 1000 = 333 (the 08:00 of day 0 it was registered at) in all seven saves read, from 0.85 to
/// 14.85 game days: so `left` is what is left, not what passed.
pub fn read_timers(bytes: &[u8]) -> Result<Vec<SavedTimer>, String> {
    let l = layout(bytes)?;
    let (d, base, v) = (&l.d, l.base, l.table);
    let mut g = R { b: d, o: (v[5] as usize).checked_sub(base).ok_or("global data 3 offset")? };
    // (the table's count is one short: UESP's note; read until the Papyrus entry)
    let pap = loop {
        let (t, n) = (g.u32()?, g.u32()? as usize);
        if !(1000..=1005).contains(&t) {
            return Err(format!("global data 3: type {t} before Papyrus"));
        }
        let chunk = g.take(n)?;
        if t == 1001 {
            break chunk;
        }
    };
    papyrus_timers(pap, &l.ids)
}

/// (mq-run round 226) The save's Papyrus chunk (`read_timers`'s walk), with the quests' script variables.
pub fn read_papyrus(bytes: &[u8]) -> Result<Papyrus, String> {
    let l = layout(bytes)?;
    let (d, base, v) = (&l.d, l.base, l.table);
    let mut g = R { b: d, o: (v[5] as usize).checked_sub(base).ok_or("global data 3 offset")? };
    let pap = loop {
        let (t, n) = (g.u32()?, g.u32()? as usize);
        if !(1000..=1005).contains(&t) {
            return Err(format!("global data 3: type {t} before Papyrus"));
        }
        let chunk = g.take(n)?;
        if t == 1001 {
            break chunk;
        }
    };
    papyrus_chunk(pap, &l.ids)
}

fn papyrus_timers(b: &[u8], ids: &[u32]) -> Result<Vec<SavedTimer>, String> {
    let p = papyrus_chunk(b, ids)?;
    match p.tail_error {
        Some(e) => Err(e),
        None => Ok(p.timers),
    }
}

/// A script variable's value as a save has it: the kinds the server's VM takes. An object is the form (or a quest's alias) the
/// script instance table gives its handle; `NoObject` an object variable holding none.
#[derive(Clone, Debug, PartialEq)]
pub enum SavedVar {
    Int(i32),
    Float(f32),
    Bool(bool),
    Str(String),
    Object { ty: String, form: u32, alias: i32 },
    NoObject { ty: String },
}

/// One quest script instance's variables as a save has them (the form's own instance, not an alias's): names as the script declares
/// them (an auto property's `::Name_var`).
#[derive(Clone, Debug, PartialEq, Default)]
pub struct SavedScript {
    pub form: u32,
    pub script: String,
    pub vars: Vec<(String, SavedVar)>,
}

/// What `read_papyrus` read: the update registrations, the quests' script instances, and the variables it did not take (arrays,
/// null-typed values, objects the instance table does not name) and instances whose member count is not their script chain's.
#[derive(Clone, Debug, Default)]
pub struct Papyrus {
    pub timers: Vec<SavedTimer>,
    pub quest_scripts: Vec<SavedScript>,
    pub arrays_skipped: usize,
    pub unresolved_skipped: usize,
    pub nulls_skipped: usize,
    pub instances_mismatched: usize,
    /// the walk's fault after the instance and array data (None: it read to the end)
    pub tail_error: Option<String>,
}

/// A variable as the chunk stores it (string table indices, object handles), before resolving.
enum PVar {
    Null,
    Obj(u32, u64),
    Str(u32),
    Int(i32),
    Float(f32),
    Bool(bool),
    Array,
}

fn papyrus_chunk(b: &[u8], ids: &[u32]) -> Result<Papyrus, String> {
    let mut p = R { b, o: 0 };
    let version = p.u16()?;
    if version != 6 {
        return Err(format!("Papyrus version {version} (only 6, SSE/VR's, is read)"));
    }
    let nstr = p.u32()? as usize;
    let mut strs: Vec<String> = Vec::with_capacity(nstr.min(1 << 20));
    for _ in 0..nstr {
        let n = p.u16()? as usize;
        strs.push(String::from_utf8_lossy(p.take(n)?).into_owned());
    }
    let s = |p: &mut R| -> Result<(), String> {
        let i = p.u32()? as usize;
        if i < nstr {
            Ok(())
        } else {
            Err(format!("string index {i} of {nstr} at {}", p.o - 4))
        }
    };
    let count = |p: &mut R, each: usize| -> Result<usize, String> {
        let n = p.u32()? as usize;
        if n.saturating_mul(each) > p.b.len() - p.o {
            return Err(format!("count {n} at {} runs past the chunk", p.o - 4));
        }
        Ok(n)
    };
    let si = |p: &mut R| -> Result<u32, String> {
        let i = p.u32()?;
        if (i as usize) < nstr {
            Ok(i)
        } else {
            Err(format!("string index {i} of {nstr} at {}", p.o - 4))
        }
    };
    // the script table: name, parent, the members (name, type) the script itself declares
    let mut scripts: std::collections::HashMap<String, (String, Vec<u32>)> = std::collections::HashMap::new();
    for _ in 0..count(&mut p, 12)? {
        let (name, parent) = (si(&mut p)?, si(&mut p)?);
        let mut members = Vec::new();
        for _ in 0..count(&mut p, 8)? {
            members.push(si(&mut p)?);
            s(&mut p)?;
        }
        scripts.insert(strs[name as usize].to_lowercase(), (strs[parent as usize].to_lowercase(), members));
    }
    // a script's members as an instance stores them: its root ancestor's first (None: a script the table lacks up the chain)
    let chain = |script: &str| -> Option<(bool, Vec<u32>)> {
        let (mut cls, mut parts, mut quest) = (script.to_lowercase(), Vec::new(), false);
        for _ in 0..32 {
            if cls.is_empty() {
                break;
            }
            quest |= cls == "quest";
            let (parent, m) = scripts.get(&cls)?;
            parts.push(m.clone());
            cls = parent.clone();
        }
        Some((quest, parts.into_iter().rev().flatten().collect()))
    };
    // the script instance table: id (u64), script name, u16 0, i16 alias (-1: the form itself), RefID, u8
    let ninst = count(&mut p, 20)?;
    let mut handles: std::collections::HashMap<u64, (u32, i32)> = std::collections::HashMap::new();
    let mut quest_inst: std::collections::HashMap<u64, (u32, String, Vec<u32>)> = std::collections::HashMap::new();
    for _ in 0..ninst {
        let id = u64::from_le_bytes(p.take(8)?.try_into().unwrap());
        let name = si(&mut p)?;
        p.u16()?;
        let alias = p.u16()? as i16 as i32;
        let form = resolve(ids, p.take(3)?);
        p.u8()?;
        let Some(form) = form else { continue };
        handles.insert(id, (form, alias));
        let script = &strs[name as usize];
        if alias < 0 {
            if let Some((true, members)) = chain(script).filter(|c| !c.1.is_empty()) {
                quest_inst.insert(id, (form, script.clone(), members));
            }
        }
    }
    let nref = count(&mut p, 12)?;
    p.take(nref * 12)?;
    let mut arrays = Vec::new();
    for _ in 0..count(&mut p, 13)? {
        let id = p.take(8)?;
        let ty = p.u8()?;
        if ty == 1 {
            s(&mut p)?;
        } else if !(2..=5).contains(&ty) {
            return Err(format!("array element type {ty}"));
        }
        arrays.push((id, p.u32()? as usize));
    }
    p.u32()?; // (the next stack id)
    let nactive = count(&mut p, 5)?;
    p.take(nactive * 5)?;
    let pvar = |p: &mut R| -> Result<PVar, String> {
        Ok(match p.u8()? {
            0 => {
                p.u32()?;
                PVar::Null
            }
            1 => {
                let ty = si(p)?;
                PVar::Obj(ty, u64::from_le_bytes(p.take(8)?.try_into().unwrap()))
            }
            2 => PVar::Str(si(p)?),
            3 => PVar::Int(p.u32()? as i32),
            4 => PVar::Float(f32::from_bits(p.u32()?)),
            5 => PVar::Bool(p.u32()? != 0),
            11 => {
                si(p)?;
                p.take(8)?;
                PVar::Array
            }
            12..=15 => {
                p.take(8)?;
                PVar::Array
            }
            t => return Err(format!("variable type {t} at {}", p.o - 1)),
        })
    };
    let var = |p: &mut R| -> Result<(), String> { pvar(p).map(|_| ()) };
    let mut out = Papyrus::default();
    for _ in 0..ninst + nref {
        let id = u64::from_le_bytes(p.take(8)?.try_into().unwrap());
        let flag = p.u8()?;
        s(&mut p)?;
        p.u32()?;
        if flag & 4 != 0 {
            p.u32()?;
        }
        let n = count(&mut p, 5)?;
        let mut vals = Vec::with_capacity(n);
        for _ in 0..n {
            vals.push(pvar(&mut p)?);
        }
        let Some((form, script, members)) = quest_inst.get(&id) else { continue };
        if members.len() != vals.len() {
            out.instances_mismatched += 1;
            continue;
        }
        let mut sv = SavedScript { form: *form, script: script.clone(), vars: Vec::new() };
        for (m, v) in members.iter().zip(vals) {
            let val = match v {
                PVar::Int(i) => SavedVar::Int(i),
                PVar::Float(f) => SavedVar::Float(f),
                PVar::Bool(b) => SavedVar::Bool(b),
                PVar::Str(i) => SavedVar::Str(strs[i as usize].clone()),
                PVar::Obj(ty, 0) => SavedVar::NoObject { ty: strs[ty as usize].clone() },
                PVar::Obj(ty, h) => match handles.get(&h) {
                    Some(&(form, alias)) => SavedVar::Object { ty: strs[ty as usize].clone(), form, alias },
                    None => {
                        out.unresolved_skipped += 1;
                        continue;
                    }
                },
                PVar::Array => {
                    out.arrays_skipped += 1;
                    continue;
                }
                PVar::Null => {
                    out.nulls_skipped += 1;
                    continue;
                }
            };
            sv.vars.push((strs[*m as usize].clone(), val));
        }
        out.quest_scripts.push(sv);
    }
    for (id, n) in arrays {
        if p.take(8)? != id {
            return Err("array data out of order".into());
        }
        for _ in 0..n {
            var(&mut p)?;
        }
    }
    // (round 226) what follows the instance and array data (the stacks, messages, the VM's other data, the update lists): a fault
    // there leaves the variables read (`tail_error`), which `papyrus_timers` refuses
    let mut tail = |p: &mut R, timers: &mut Vec<SavedTimer>| -> Result<(), String> {
        // the running stacks: each frame carries its function's code (the opcodes' operand counts: UESP's table)
        const OPS: [&str; 36] = [
            "", "SII", "SFF", "SII", "SFF", "SII", "SFF", "SII", "SFF", "SII", "SA", "SI", "SF", "SA", "SA", "SAA", "SAA", "SAA", "SAA", "SAA", "L", "AL", "AL",
            "NSS*", "NS*", "NNS*", "A", "SQQ", "NSS", "NSA", "Su", "SS", "SSI", "SIA", "SSAI", "SSAI",
        ];
        let param = |p: &mut R| -> Result<u32, String> {
            match p.u8()? {
                0 => Ok(0),
                1 | 2 => s(p).map(|_| 0),
                3 => p.u32(),
                4 => p.u32().map(|_| 0),
                5 => p.u8().map(|_| 0),
                t => Err(format!("operand type {t} at {}", p.o - 1)),
            }
        };
        for _ in 0..nactive {
            p.take(6)?;
            var(p)?;
            let flag = p.u8()?;
            p.u8()?;
            if flag & 1 != 0 {
                p.u32()?;
            }
            match p.u8()? {
                k @ (1 | 3) => {
                    let n = count(p, 1)?;
                    match p.take(n)? {
                        b"QuestStage" => p.take(6).map(|_| ())?,
                        b"ScenePhaseResults" | b"SceneActionResults" => p.take(7).map(|_| ())?,
                        b"SceneResults" => p.take(3).map(|_| ())?,
                        b"TopicInfo" => {}
                        x => return Err(format!("stack owner {:?}", String::from_utf8_lossy(x))),
                    }
                    if k == 3 {
                        var(p)?;
                    }
                }
                2 => var(p)?,
                _ => {}
            }
            let frames = count(p, 30)?;
            for _ in 0..frames {
                let vars = p.u32()?;
                let (ff, ft) = (p.u8()?, p.u8()?);
                for _ in 0..3 {
                    s(p)?;
                }
                if ff & 1 == 0 && ft == 0 {
                    s(p)?;
                }
                p.take(2)?;
                s(p)?;
                s(p)?;
                p.take(5)?;
                for _ in 0..2 {
                    let n = p.u16()? as usize;
                    for _ in 0..n * 2 {
                        s(p)?;
                    }
                }
                for _ in 0..p.u16()? {
                    let op = p.u8()? as usize;
                    let shape = OPS.get(op).ok_or_else(|| format!("opcode {op} at {}", p.o - 1))?;
                    for c in shape.chars() {
                        if c == '*' {
                            if p.u8()? != 3 {
                                return Err("variadic count not an integer".into());
                            }
                            for _ in 0..p.u32()? {
                                param(p)?;
                            }
                        } else {
                            param(p)?;
                        }
                    }
                }
                p.u32()?;
                var(p)?;
                for _ in 0..vars {
                    var(p)?;
                }
            }
            if frames > 0 {
                p.u8()?;
            }
        }
        let message = |p: &mut R| -> Result<(), String> {
            p.u8()?;
            s(p)?;
            s(p)?;
            var(p)?;
            for _ in 0..count(p, 5)? {
                var(p)?;
            }
            Ok(())
        };
        for _ in 0..count(p, 1)? {
            if p.u8()? <= 2 {
                p.u32()?;
                if p.u8()? != 0 {
                    message(p)?;
                }
            }
        }
        for _ in 0..2 {
            for _ in 0..count(p, 5)? {
                p.u32()?;
                if p.u8()? != 0 {
                    message(p)?;
                }
            }
        }
        if p.u32()? != 0 {
            p.u32()?;
        }
        let n = count(p, 4)?;
        p.take(n * 4)?;
        let n = count(p, 8)?;
        p.take(n * 8)?;
        // the other data: the SkyrimVM's own lists
        let other = p.u16()?;
        if other != 5 {
            return Err(format!("other data version {other} (only 5 is read)"));
        }
        for _ in 0..3 {
            let n = count(p, 8)?;
            p.take(n * 8)?;
        }
        for game in [false, true] {
            for _ in 0..count(p, 16)? {
                let kind = p.u8()?;
                let (left, interval) = (p.u32()?, p.u32()?);
                let (hi, alias) = (p.u16()?, p.u16()?);
                let rid = p.take(3)?;
                if kind > 1 || hi != 0 {
                    return Err(format!("update entry kind {kind} handle {hi:04X}"));
                }
                let form = resolve(ids, rid).ok_or("update entry's object not resolved")?;
                timers.push(SavedTimer { form, alias: if alias == 0xFFFF { -1 } else { alias as i32 }, game, single: kind == 1, left, interval });
            }
        }
        Ok(())
    };
    let mut timers = Vec::new();
    out.tail_error = tail(&mut p, &mut timers).err();
    out.timers = timers;
    out.quest_scripts.sort_by(|a, b| (a.form, &a.script).cmp(&(b.form, &b.script)));
    Ok(out)
}

/// (mq-run round 226) The start saves' quest script variables agreed across the games' saves: per (quest, script, variable), the value
/// most saves have (a save without that instance votes for none: not seeded), with a log of what was skipped and disputed.
pub fn script_vars_from_dir(dir: &Path) -> (Vec<SavedScript>, Vec<String>) {
    let mut log = Vec::new();
    let each = each_save(dir, "Papyrus script variables", read_papyrus, &mut log);
    let mut maps = Vec::new();
    for (n, p) in &each {
        log.push(format!(
            "seed: {n}: {} quest script instances read{}; skipped {} array, {} null and {} unresolved object variables, {} instances whose member count is not their script's",
            p.quest_scripts.len(), p.tail_error.as_ref().map(|e| format!(" (the chunk's later part not read: {e})")).unwrap_or_default(), p.arrays_skipped, p.nulls_skipped, p.unresolved_skipped, p.instances_mismatched
        ));
        let m: BTreeMap<(u32, String, String), SavedVar> =
            p.quest_scripts.iter().flat_map(|sc| sc.vars.iter().map(move |(v, val)| ((sc.form, sc.script.clone(), v.clone()), val.clone()))).collect();
        maps.push((n.clone(), m));
    }
    let (agreed, disputed) = vote(&maps);
    log.push(format!("seed: {} quest script variables the saves disagree on (the majority's taken)", disputed.len()));
    log.extend(disputed.iter().take(12).map(|((f, s, v), d)| format!("seed: {f:08X} {s}.{v}: {d}")));
    let mut out: Vec<SavedScript> = Vec::new();
    for ((form, script, var), val) in agreed {
        match out.last_mut() {
            Some(sc) if sc.form == form && sc.script == script => sc.vars.push((var, val)),
            _ => out.push(SavedScript { form, script, vars: vec![(var, val)] }),
        }
    }
    (out, log)
}

/// The switch: `SK_SEED_SCRIPT_VARS=0` seeds no quest script variables from the start saves.
pub fn seed_script_vars_on() -> bool {
    std::env::var("SK_SEED_SCRIPT_VARS").map_or(true, |v| v != "0")
}

/// The registrations the saves agree on: per object and clock, the registration most saves have (a save without it votes for none),
/// ties to the earlier save (`quest_consensus`'s rule), with that save's time left. Returns them and a line per disagreement.
pub fn timer_consensus(saves: &[(String, Vec<SavedTimer>)]) -> (Vec<SavedTimer>, Vec<String>) {
    let mut keys: Vec<(u32, i32, bool)> = saves.iter().flat_map(|(_, v)| v.iter().map(|t| (t.form, t.alias, t.game))).collect();
    keys.sort_unstable();
    keys.dedup();
    let (mut out, mut disputed) = (Vec::new(), Vec::new());
    for k in keys {
        let votes: Vec<Option<&SavedTimer>> = saves.iter().map(|(_, v)| v.iter().find(|t| (t.form, t.alias, t.game) == k)).collect();
        let same = |a: Option<&SavedTimer>, b: Option<&SavedTimer>| a.map(|t| (t.single, t.interval)) == b.map(|t| (t.single, t.interval));
        let mut tally: Vec<(usize, usize)> = Vec::new();
        for (i, v) in votes.iter().enumerate() {
            match tally.iter_mut().find(|t| same(votes[t.0], *v)) {
                Some(t) => t.1 += 1,
                None => tally.push((i, 1)),
            }
        }
        let best = tally.iter().skip(1).fold(tally[0], |b, &t| if t.1 > b.1 { t } else { b });
        if tally.len() > 1 {
            let each: Vec<String> = votes.iter().zip(saves).map(|(v, (n, _))| format!("{n} {}", v.map_or("none".into(), |t| format!("{} {}", t.left, t.interval)))).collect();
            disputed.push(format!("update {:08X} alias {} {}: the saves disagree ({}): {}'s taken", k.0, k.1, if k.2 { "game" } else { "real" }, each.join("; "), saves[best.0].0));
        }
        if let Some(t) = votes[best.0] {
            out.push(t.clone());
        }
    }
    (out, disputed)
}

/// Every `*.ess` of a checkpoint directory's update registrations (sorted by name), agreed (`timer_consensus`), with the log lines. A
/// save whose Papyrus chunk does not read is left out (and said).
pub fn timers_from_dir(dir: &Path) -> (Vec<SavedTimer>, Vec<String>) {
    let mut log = Vec::new();
    let mut files: Vec<_> = std::fs::read_dir(dir).into_iter().flatten().flatten().map(|e| e.path()).filter(|p| p.extension().is_some_and(|x| x == "ess")).collect();
    files.sort();
    let mut each = Vec::new();
    for p in files {
        match std::fs::read(&p).map_err(|e| e.to_string()).and_then(|b| read_timers(&b)) {
            Ok(v) => {
                log.push(format!("seed: {}: {} script update registrations ({} game time)", p.display(), v.len(), v.iter().filter(|t| t.game).count()));
                each.push((p.file_name().unwrap_or_default().to_string_lossy().into_owned(), v));
            }
            Err(e) => log.push(format!("seed: {}: update registrations not read ({e}): left out", p.display())),
        }
    }
    let (t, disputed) = timer_consensus(&each);
    log.extend(disputed.iter().take(12).map(|d| format!("seed: {d}")));
    if disputed.len() > 12 {
        log.push(format!("seed: ... {} update registrations the saves disagree on in all", disputed.len()));
    }
    (t, log)
}

/// The change forms: (end offset, [(RefID, change flags, type, the data, inflated)]).
#[allow(clippy::type_complexity)]
fn change_forms(d: &[u8], start: usize, n: usize) -> Result<(usize, Vec<([u8; 3], u32, u8, Vec<u8>)>), String> {
    let mut r = R { b: d, o: start };
    let mut out = Vec::new();
    for _ in 0..n {
        let rid: [u8; 3] = r.take(3)?.try_into().unwrap();
        let flags = r.u32()?;
        let typ = r.u8()?;
        r.u8()?;
        let (l1, l2) = match typ >> 6 {
            0 => (r.u8()? as usize, r.u8()? as usize),
            1 => (r.u16()? as usize, r.u16()? as usize),
            _ => (r.u32()? as usize, r.u32()? as usize),
        };
        if typ & 63 > 48 {
            return Err("not a change form".into());
        }
        let raw = r.take(l1)?;
        let typ = typ & 63;
        if typ == TYPE_ACHR || typ == TYPE_QUST || typ == TYPE_LCTN || typ == TYPE_NPC {
            let data = if l2 > 0 { miniz_oxide::inflate::decompress_to_vec_zlib(raw).map_err(|_| "bad zlib change form".to_string())? } else { raw.to_vec() };
            out.push((rid, flags, typ, data));
        }
    }
    Ok((r.o, out))
}

/// The saves' agreed places (`consensus`), with what was read, for the log.
#[derive(Default, Debug)]
pub struct Seeds {
    pub places: BTreeMap<u32, Place>,
    pub saves: Vec<String>,
    /// references the saves disagree on (a line each, for the log)
    pub disputed: Vec<String>,
    /// (r879, savetruth.rs) the references the saves disagree on, or a save disagrees with the server's place: owed to every game at its load
    pub split: std::collections::BTreeSet<u32>,
    /// the seeded actors' placed reference (world.txt R): (its place, its base, its placed cell)
    pub placed: BTreeMap<u32, (Place, u32, u32)>,
    /// world.txt's cells: cell -> (worldspace, interior, grid x, grid y); and (worldspace, x, y) -> the exterior cell
    cells: BTreeMap<u32, (u32, bool, i32, i32)>,
    grid: BTreeMap<(u32, i32, i32), u32>,
    /// (r951) who the saves have dead, by their vote (`deaths_agreed`); empty with `SK_SAVED_DEAD=0`
    pub dead: Vec<u32>,
    /// (round 204) the checkpoint's server world, when it had one and it was read (its places are already in `places`)
    pub server: Option<ServerWorld>,
}

/// (mq-run round 204) The file the server writes into its campaign directory (beside sim.bin, on the same 10 s beat) and the gym's
/// checkpoint export copies: the server's world the story needs to resume as it was, read back by a seed load (`Seeds::from_dir`).
pub const SERVER_WORLD_FILE: &str = "server_world.txt";
/// Its switch: `SK_SEED_SERVER_WORLD=0` neither writes it nor reads it (the saves' vote alone, as before round 204).
pub const SERVER_WORLD_SWITCH: &str = "SK_SEED_SERVER_WORLD";
pub const SERVER_WORLD_VERSION: u32 = 1;

pub fn server_world_on() -> bool {
    std::env::var(SERVER_WORLD_SWITCH).map_or(true, |v| v != "0")
}

/// (12-14, Codex) Restore server-decided alias takes along with their running quests.
pub fn restore_alias_takes_on() -> bool {
    std::env::var("SK_RESTORE_ALIAS_TAKES").map_or(true, |v| v != "0")
}

/// One actor as the server has it.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct ServerActor {
    pub place: Place,
    /// the server knows its heading (the inn's sim drives it); the story knows only positions (a seed load takes a save's yaw)
    pub yaw_known: bool,
    pub enabled: bool,
    pub dead: bool,
}

/// `server_world.txt`: `v <version>`; `A <form> <space> <x> <y> <z> <yaw|-> <enabled 0|1> <dead 0|1>` per actor; `F <quest> <alias>
/// <reference>` per running quest's alias fill (hex forms, floats as Rust prints them: they read back exactly).
#[derive(Clone, Debug, Default, PartialEq)]
pub struct ServerWorld {
    pub version: u32,
    pub actors: BTreeMap<u32, ServerActor>,
    pub fills: Vec<(u32, i32, u32)>,
    /// T <quest> <alias> <base>. Transient reference numbers may differ after loading.
    pub taken: Vec<(u32, i32, u32)>,
    /// (r1025) `C <quest> <alias> <base> <space> <x> <y> <z> <enabled> <dead>`: each created actor a running quest's own alias holds, as the
    /// story had it. By (quest, alias), never by its run-time number: a load numbers it anew. A checkpoint written before has none.
    pub created: Vec<ServerCreated>,
    /// (r951) `D 1`: the server that wrote it had the start saves' dead in its record (`SK_SAVED_DEAD`), so its `dead 0` is knowledge. Without
    /// the line (every checkpoint before 2026-12-22) it only means that the server never heard of a death: the saves' vote is asked.
    pub dead_known: bool,
}

/// (r1025) A created actor of a running quest in the checkpoint's server world (`ServerWorld::created`).
#[derive(Clone, Debug, PartialEq)]
pub struct ServerCreated {
    pub quest: u32,
    pub alias: i32,
    pub base: u32,
    pub place: Place,
    pub enabled: bool,
    pub dead: bool,
}

impl ServerWorld {
    /// (r1125) The characters placed dead (starts_dead.txt's `SD` lines) this world has alive without knowing it (`dead_known`) are dead
    /// in it: before the story's own `starts_dead` and `apply_server_world_flags` read it. A world with `D 1` keeps its word. How many.
    pub fn placed_dead(&mut self, text: &str) -> usize {
        if self.dead_known {
            return 0;
        }
        let mut n = 0;
        for f in text.lines().filter_map(|l| u32::from_str_radix(l.strip_prefix("SD ")?.trim(), 16).ok()) {
            if let Some(a) = self.actors.get_mut(&f).filter(|a| !a.dead) {
                a.dead = true;
                n += 1;
            }
        }
        n
    }

    pub fn to_text(&self) -> String {
        let mut t = format!(
            "# the server's world at this moment (server-rs savefile.rs ServerWorld, mq-run round 204): a seed load takes these places over the saves'\nv {SERVER_WORLD_VERSION}\n"
        );
        if self.dead_known {
            t.push_str("D 1\n");
        }
        for (f, a) in &self.actors {
            let p = &a.place;
            let yaw = if a.yaw_known { format!("{}", p.yaw) } else { "-".into() };
            t.push_str(&format!("A {f:08X} {:08X} {} {} {} {yaw} {} {}\n", p.space, p.pos[0], p.pos[1], p.pos[2], a.enabled as u8, a.dead as u8));
        }
        for (q, a, base) in &self.taken {
            t.push_str(&format!("T {q:08X} {a} {base:08X}\n"));
        }
        for c in &self.created {
            let p = c.place.pos;
            t.push_str(&format!("C {:08X} {} {:08X} {:08X} {} {} {} {} {}\n", c.quest, c.alias, c.base, c.place.space, p[0], p[1], p[2], c.enabled as u8, c.dead as u8));
        }
        for (q, a, r) in &self.fills {
            t.push_str(&format!("F {q:08X} {a} {r:08X}\n"));
        }
        t
    }

    pub fn parse(text: &str) -> Result<ServerWorld, String> {
        let mut w = ServerWorld::default();
        let hex = |v: Option<&&str>| v.and_then(|v| u32::from_str_radix(v, 16).ok());
        for (i, l) in text.lines().enumerate() {
            let k: Vec<&str> = l.split_whitespace().collect();
            let bad = || format!("line {}: {l:?}", i + 1);
            match k.first().copied() {
                Some("v") => {
                    w.version = k.get(1).and_then(|v| v.parse().ok()).ok_or_else(bad)?;
                    if w.version != SERVER_WORLD_VERSION {
                        return Err(format!("version {} (this server reads {SERVER_WORLD_VERSION})", w.version));
                    }
                }
                Some("A") => {
                    let (Some(form), Some(space)) = (hex(k.get(1)), hex(k.get(2))) else { return Err(bad()) };
                    let n: Vec<f32> = k.iter().skip(3).take(3).filter_map(|v| v.parse().ok()).collect();
                    if n.len() != 3 || k.len() < 9 {
                        return Err(bad());
                    }
                    let yaw = k[6].parse::<f32>().ok();
                    let place = Place { space, pos: [n[0], n[1], n[2]], yaw: yaw.unwrap_or(0.0) };
                    w.actors.insert(form, ServerActor { place, yaw_known: yaw.is_some(), enabled: k[7] == "1", dead: k[8] == "1" });
                }
                Some("T") => {
                    let (Some(q), Some(a), Some(base)) = (hex(k.get(1)), k.get(2).and_then(|v| v.parse::<i32>().ok()), hex(k.get(3))) else { return Err(bad()) };
                    if k.len() != 4 || q == 0 || a < 0 || base == 0 {
                        return Err(bad());
                    }
                    w.taken.push((q, a, base));
                }
                Some("C") => {
                    let (Some(quest), Some(alias), Some(base), Some(space)) = (hex(k.get(1)), k.get(2).and_then(|v| v.parse::<i32>().ok()), hex(k.get(3)), hex(k.get(4))) else { return Err(bad()) };
                    let n: Vec<f32> = k.iter().skip(5).take(3).filter_map(|v| v.parse().ok()).filter(|v: &f32| v.is_finite()).collect();
                    if n.len() != 3 || k.len() != 10 {
                        return Err(bad());
                    }
                    w.created.push(ServerCreated { quest, alias, base, place: Place { space, pos: [n[0], n[1], n[2]], yaw: 0.0 }, enabled: k[8] == "1", dead: k[9] == "1" });
                }
                Some("F") => {
                    let (Some(q), Some(a), Some(r)) = (hex(k.get(1)), k.get(2).and_then(|v| v.parse().ok()), hex(k.get(3))) else { return Err(bad()) };
                    w.fills.push((q, a, r));
                }
                Some("D") => w.dead_known = k.get(1) == Some(&"1"),
                _ => {}
            }
        }
        if w.version == 0 {
            return Err("no version line".into());
        }
        Ok(w)
    }

    /// Written whole through a temporary file (a reader never sees half of it).
    pub fn write(&self, dir: &Path) -> std::io::Result<()> {
        let p = dir.join(SERVER_WORLD_FILE);
        let tmp = p.with_extension("txt.tmp");
        std::fs::write(&tmp, self.to_text())?;
        std::fs::rename(&tmp, &p)
    }
}

impl Seeds {
    pub fn get(&self, form: u32) -> Option<&Place> {
        self.places.get(&form)
    }

    pub fn is_empty(&self) -> bool {
        self.places.is_empty()
    }

    /// Actors a scene's fixture puts in `cell`'s region whatever the saves say (`--sim-drive`, `--sim-place`: the ragdoll kill scenes drive
    /// Embry in the inn, and bring every game's Embry in with `npcs.fetchAcross`): a seed elsewhere is dropped for them (their placed spot, as
    /// before), so the server never has them in two places. Returns the forms dropped.
    pub fn keep_in(&mut self, cell: u32, forms: &[u32]) -> Vec<u32> {
        let drop: Vec<u32> = forms.iter().copied().filter(|f| self.places.get(f).is_some_and(|p| p.space != cell)).collect();
        for f in &drop {
            self.places.remove(f);
            self.placed.remove(f);
        }
        drop
    }

    /// An actor's base (world.txt), 0 unknown.
    pub fn base(&self, form: u32) -> u32 {
        self.placed.get(&form).map_or(0, |p| p.1)
    }

    /// Where a place is in the world stream's terms: its bank cell (an interior's own, else the grid cell of its position in its worldspace)
    /// and the cell form it stands in (its conditions' GetInCell; 0 when world.txt has no cell at that grid square).
    pub fn key_of(&self, p: &Place) -> (sk_sim::cellbank::CellKey, u32) {
        use sk_sim::cellbank::CellKey;
        match self.cells.get(&p.space) {
            Some(&(_, true, _, _)) => (CellKey::interior(p.space), p.space),
            // (an exterior cell form: its worldspace's grid)
            Some(&(w, false, _, _)) => {
                let k = CellKey::at(w, p.pos);
                (k, self.grid.get(&(w, k.x, k.y)).copied().unwrap_or(p.space))
            }
            // (a worldspace)
            None => {
                let k = CellKey::at(p.space, p.pos);
                (k, self.grid.get(&(p.space, k.x, k.y)).copied().unwrap_or(0))
            }
        }
    }

    /// Is this space an interior cell?
    pub fn interior(&self, space: u32) -> bool {
        self.cells.get(&space).is_some_and(|c| c.1)
    }

    /// Every `*.ess` of a checkpoint directory (sorted), each read (a save that can't be read is logged and left out), agreed with world.txt's
    /// placed references (`world_txt`: R, T and C lines; None: every save's own word, a missing change form no vote).
    pub fn from_dir(dir: &Path, world_txt: Option<&str>) -> (Seeds, Vec<String>) {
        let mut log = Vec::new();
        let mut files: Vec<_> = std::fs::read_dir(dir).into_iter().flatten().flatten().map(|e| e.path()).filter(|p| p.extension().is_some_and(|x| x == "ess")).collect();
        files.sort();
        let mut each = Vec::new();
        for p in files {
            match std::fs::read(&p).map_err(|e| e.to_string()).and_then(|b| read_places(&b)) {
                Ok(m) => {
                    log.push(format!("seed: {}: {} moved actors", p.display(), m.len()));
                    each.push((p.file_name().unwrap_or_default().to_string_lossy().into_owned(), m));
                }
                Err(e) => log.push(format!("seed: {}: not read ({e}): left out", p.display())),
            }
        }
        // (mq-run round 204) the server's own places, written into the checkpoint at its export (`SERVER_WORLD_FILE`): taken over the vote
        let server = if !server_world_on() {
            log.push(format!("seed: {SERVER_WORLD_SWITCH}=0: the checkpoint's {SERVER_WORLD_FILE} is not read (the saves' vote)"));
            None
        } else {
            match std::fs::read_to_string(dir.join(SERVER_WORLD_FILE)) {
                Ok(t) => match ServerWorld::parse(&t) {
                    Ok(w) => Some(w),
                    Err(e) => {
                        log.push(format!("seed: {}: not read ({e}): the saves' vote", dir.join(SERVER_WORLD_FILE).display()));
                        None
                    }
                },
                Err(_) => None,
            }
        };
        let (s, more) = Seeds::from_saves_with(each, world_txt, server.as_ref());
        log.extend(more);
        (s, log)
    }

    /// `from_dir`'s work on saves already read: (name, its moved actors) each.
    pub fn from_saves(each: Vec<(String, BTreeMap<u32, Place>)>, world_txt: Option<&str>) -> (Seeds, Vec<String>) {
        Seeds::from_saves_with(each, world_txt, None)
    }

    /// `from_saves`, and (mq-run round 204) with the server's own places (`server`, the checkpoint's `SERVER_WORLD_FILE`): every actor the
    /// server wrote is where the server had it, whatever the saves say (the server is the authority; a save that disagrees is logged); an
    /// actor it did not write keeps the saves' vote. Without it (an old checkpoint) the vote, and each actor the saves disagree on is logged.
    pub fn from_saves_with(mut each: Vec<(String, BTreeMap<u32, Place>)>, world_txt: Option<&str>, server: Option<&ServerWorld>) -> (Seeds, Vec<String>) {
        let mut log = Vec::new();
        let forms: std::collections::BTreeSet<u32> =
            each.iter().flat_map(|(_, m)| m.keys().copied()).chain(server.iter().flat_map(|w| w.actors.keys().copied())).collect();
        let (cells, grid) = world_txt.map(cell_table).unwrap_or_default();
        let mut placed = BTreeMap::new();
        for l in world_txt.unwrap_or("").lines() {
            let Some(r) = l.strip_prefix("R ") else { continue };
            let w: Vec<&str> = r.split(' ').collect();
            let Some(form) = w.first().and_then(|v| u32::from_str_radix(v, 16).ok()).filter(|f| forms.contains(f)) else { continue };
            let (Some(base), Some(cell)) = (w.get(1).and_then(|v| u32::from_str_radix(v, 16).ok()), w.get(2).and_then(|v| u32::from_str_radix(v, 16).ok())) else { continue };
            let n: Vec<f32> = w.iter().skip(3).take(6).filter_map(|v| v.parse().ok()).collect();
            if n.len() < 3 {
                continue;
            }
            let space = match cells.get(&cell) {
                Some(&(_, true, _, _)) => cell,
                Some(&(world, false, _, _)) if world != 0 => world,
                _ => continue,
            };
            placed.insert(form, (Place { space, pos: [n[0], n[1], n[2]], yaw: n.get(5).copied().unwrap_or(0.0) }, base, cell));
        }
        // (an exterior space by its worldspace: a save that names an exterior cell form is counted in its world)
        for (_, m) in each.iter_mut() {
            for p in m.values_mut() {
                if let Some(&(w, false, _, _)) = cells.get(&p.space) {
                    p.space = w;
                }
            }
        }
        let home = |f: u32| placed.get(&f).map(|p| p.0);
        let mut s = consensus(each.clone(), &home);
        if let Some(w) = server {
            // (the vote's disputes the server settles are not disputes: its place stands)
            let settled: Vec<String> = w.actors.keys().map(|f| format!("{f:08X}:")).collect();
            s.disputed.retain(|d| !settled.iter().any(|k| d.starts_with(k.as_str())));
            let mut differ = 0;
            for (&form, a) in w.actors.iter().filter(|(&f, _)| f != PLAYER) {
                let mut p = a.place;
                let votes: Vec<(&str, Option<Place>)> = each.iter().map(|(n, m)| (n.as_str(), m.get(&form).copied().or(home(form)))).collect();
                if !a.yaw_known {
                    // (the story knows no heading: the yaw of a save that has it in the same space, else 0)
                    p.yaw = votes.iter().filter_map(|v| v.1).find(|v| v.space == p.space).map_or(0.0, |v| v.yaw);
                }
                let off = |v: &Place| v.space != p.space || ((v.pos[0] - p.pos[0]).powi(2) + (v.pos[1] - p.pos[1]).powi(2) + (v.pos[2] - p.pos[2]).powi(2)).sqrt() > 256.0;
                if votes.iter().any(|v| v.1.as_ref().is_some_and(off)) {
                    differ += 1;
                    s.split.insert(form); // (r879, savetruth.rs)
                    let each_: Vec<String> = votes
                        .iter()
                        .map(|(n, v)| match v {
                            Some(v) => format!("{n} {:08X} ({:.0}, {:.0}, {:.0})", v.space, v.pos[0], v.pos[1], v.pos[2]),
                            None => format!("{n} ?"),
                        })
                        .collect();
                    log.push(format!("seed: {form:08X}: the server's place {:08X} ({:.0}, {:.0}, {:.0}) taken over the saves ({})", p.space, p.pos[0], p.pos[1], p.pos[2], each_.join("; ")));
                }
                let at_home = home(form).is_some_and(|h| h.space == p.space && (h.pos[0] - p.pos[0]).abs() < 1.0 && (h.pos[1] - p.pos[1]).abs() < 1.0 && (h.pos[2] - p.pos[2]).abs() < 1.0);
                if at_home {
                    s.places.remove(&form);
                } else {
                    s.places.insert(form, p);
                }
            }
            log.push(format!(
                "seed: the server's places ({SERVER_WORLD_FILE} v{}, {} actors, {} alias fills) taken over the saves' vote: {differ} actors a save disagrees with; {} actors the server did not write keep the vote ({} of them disputed)",
                w.version,
                w.actors.len(),
                w.fills.len(),
                s.places.keys().filter(|f| !w.actors.contains_key(f)).count(),
                s.disputed.len()
            ));
            s.server = Some(w.clone());
        }
        s.placed = placed.into_iter().filter(|(f, _)| s.places.contains_key(f)).collect();
        s.cells = cells;
        s.grid = grid;
        // (round 204: every dispute is logged, each save's place and the choice, and counted, so a stale seed shows in the run's summary)
        log.extend(s.disputed.iter().map(|d| format!("seed: {d}")));
        if server.is_none() {
            log.push(format!(
                "seed: {} actors the saves disagree on, no server places in the checkpoint ({SERVER_WORLD_FILE}): the saves' vote taken{}",
                s.disputed.len(),
                if s.disputed.is_empty() { "" } else { " (a stale seed: each game's own engine moved them before the saves; re-export it from a chained run)" }
            ));
        }
        log.push(format!("seed: {} actors where the saves ({}) have them, not at their placed spots", s.places.len(), s.saves.join(", ")));
        (s, log)
    }
}

/// world.txt's C lines (`C <cell> <location> <world> <interior> <gx> <gy> ..`): cell -> (worldspace, interior, gx, gy), and the exterior grid.
#[allow(clippy::type_complexity)]
fn cell_table(world_txt: &str) -> (BTreeMap<u32, (u32, bool, i32, i32)>, BTreeMap<(u32, i32, i32), u32>) {
    let (mut cells, mut grid) = (BTreeMap::new(), BTreeMap::new());
    for l in world_txt.lines() {
        let Some(r) = l.strip_prefix("C ") else { continue };
        let w: Vec<&str> = r.split(' ').collect();
        let (Some(Ok(c)), Some(Ok(world)), Some(int)) = (w.first().map(|v| u32::from_str_radix(v, 16)), w.get(2).map(|v| u32::from_str_radix(v, 16)), w.get(3)) else { continue };
        let (gx, gy) = (w.get(4).and_then(|v| v.parse().ok()).unwrap_or(0), w.get(5).and_then(|v| v.parse().ok()).unwrap_or(0));
        let interior = *int == "1";
        cells.insert(c, (world, interior, gx, gy));
        if !interior && world != 0 {
            grid.insert((world, gx, gy), c);
        }
    }
    (cells, grid)
}

/// Per reference any save moved: the space most saves have it in (a save without its change form has it at its placed spot, `placed`;
/// a tie goes to the moved space, the first save's order breaking ties between moved spaces), and the position and yaw of the save
/// in that space (the medoid: one save's own place). Only references some save moved are returned; one whose agreed place is its placed spot is left out (nothing to seed).
pub fn consensus(saves: Vec<(String, BTreeMap<u32, Place>)>, placed: &dyn Fn(u32) -> Option<Place>) -> Seeds {
    let mut forms: Vec<u32> = saves.iter().flat_map(|(_, m)| m.keys().copied()).collect();
    forms.sort_unstable();
    forms.dedup();
    let mut seeds = Seeds { saves: saves.iter().map(|s| s.0.clone()).collect(), ..Default::default() };
    for form in forms.into_iter().filter(|&f| f != PLAYER) {
        let home = placed(form);
        let votes: Vec<Option<Place>> = saves.iter().map(|(_, m)| m.get(&form).copied().or(home)).collect();
        let mut tally: Vec<(u32, usize, bool)> = Vec::new(); // (space, saves, any of them moved)
        for (v, (_, m)) in votes.iter().zip(&saves) {
            let Some(v) = v else { continue };
            match tally.iter_mut().find(|t| t.0 == v.space) {
                Some(t) => {
                    t.1 += 1;
                    t.2 |= m.contains_key(&form);
                }
                None => tally.push((v.space, 1, m.contains_key(&form))),
            }
        }
        let mut best: Option<(u32, usize, bool)> = None;
        for &t in &tally {
            if best.is_none_or(|b| (t.1, t.2) > (b.1, b.2)) {
                best = Some(t);
            }
        }
        let Some((space, _, _)) = best else { continue };
        // (the medoid: the save's own place nearest the others, so the start is a spot the engine had, not a mix of three)
        let here: Vec<Place> = votes.iter().flatten().filter(|v| v.space == space).copied().collect();
        let d = |a: &Place, b: &Place| ((a.pos[0] - b.pos[0]).powi(2) + (a.pos[1] - b.pos[1]).powi(2) + (a.pos[2] - b.pos[2]).powi(2)).sqrt();
        let mut p = here[0];
        let mut best_sum = f32::INFINITY;
        for a in &here {
            let sum: f32 = here.iter().map(|b| d(a, b)).sum();
            if sum < best_sum {
                best_sum = sum;
                p = *a;
            }
        }
        let spread = here.iter().map(|q| ((q.pos[0] - p.pos[0]).powi(2) + (q.pos[1] - p.pos[1]).powi(2)).sqrt()).fold(0.0f32, f32::max);
        if tally.len() > 1 || spread > 256.0 {
            let each: Vec<String> = votes.iter().zip(&saves).map(|(v, (n, _))| match v {
                Some(v) => format!("{n} {:08X} ({:.0}, {:.0}, {:.0})", v.space, v.pos[0], v.pos[1], v.pos[2]),
                None => format!("{n} ?"),
            }).collect();
            seeds.split.insert(form); // (r879, savetruth.rs)
            seeds.disputed.push(format!("{form:08X}: the saves disagree ({}): {:08X} ({:.0}, {:.0}, {:.0}) taken", each.join("; "), p.space, p.pos[0], p.pos[1], p.pos[2]));
        }
        if home.is_some_and(|h| h.space == p.space && (h.pos[0] - p.pos[0]).abs() < 1.0 && (h.pos[1] - p.pos[1]).abs() < 1.0 && (h.pos[2] - p.pos[2]).abs() < 1.0) {
            continue;
        }
        seeds.places.insert(form, p);
    }
    seeds
}

/// A save file holding `refs` as moved references (headless tests: an uncompressed body, form version 78, a VR save's table layout).
pub fn test_save(refs: &[(u32, u8, u32, u32, [f32; 3], f32)]) -> Vec<u8> {
    // (form, type, change flags, space, pos, yaw); every form is a Skyrim.esm one (RefID kind 1)
    let rid = |f: u32| -> [u8; 3] {
        let v = 0x40_0000 | (f & 0x3F_FFFF);
        [(v >> 16) as u8, (v >> 8) as u8, v as u8]
    };
    let forms: Vec<(u32, u8, u32, Vec<u8>)> = refs
        .iter()
        .map(|&(form, typ, flags, space, pos, yaw)| {
            let mut data = Vec::new();
            data.extend_from_slice(&rid(space));
            for c in pos.iter().chain(&[0.0, 0.0, yaw]) {
                data.extend_from_slice(&c.to_le_bytes());
            }
            (form, typ, flags, data)
        })
        .collect();
    test_save_forms(&forms)
}

/// A save file holding these change forms: (form, type, change flags, the data as the engine writes it).
pub fn test_save_forms(forms: &[(u32, u8, u32, Vec<u8>)]) -> Vec<u8> {
    let rid = |f: u32| -> [u8; 3] {
        let v = 0x40_0000 | (f & 0x3F_FFFF);
        [(v >> 16) as u8, (v >> 8) as u8, v as u8]
    };
    let mut cfs = Vec::new();
    for (form, typ, flags, data) in forms {
        let (form, typ, flags) = (*form, *typ, *flags);
        cfs.extend_from_slice(&rid(form));
        cfs.extend_from_slice(&flags.to_le_bytes());
        cfs.push(typ | 0x40);
        cfs.push(74);
        cfs.extend_from_slice(&(data.len() as u16).to_le_bytes());
        cfs.extend_from_slice(&0u16.to_le_bytes());
        cfs.extend_from_slice(&data);
    }
    let mut hdr = Vec::new();
    hdr.extend_from_slice(&12u32.to_le_bytes()); // version
    hdr.extend_from_slice(&1u32.to_le_bytes()); // save number
    for s in ["Test", "Riverwood", "000.00.00", "NordRace"] {
        hdr.extend_from_slice(&(s.len() as u16).to_le_bytes());
        hdr.extend_from_slice(s.as_bytes());
        if s == "Test" {
            hdr.extend_from_slice(&1u32.to_le_bytes()); // level
        }
    }
    hdr.extend_from_slice(&0u16.to_le_bytes()); // sex
    hdr.extend_from_slice(&[0u8; 16]); // exp, filetime
    hdr.extend_from_slice(&0u32.to_le_bytes());
    hdr.extend_from_slice(&0u32.to_le_bytes()); // no screenshot
    hdr.extend_from_slice(&0u16.to_le_bytes()); // uncompressed
    let mut b = b"TESV_SAVEGAME".to_vec();
    b.extend_from_slice(&(hdr.len() as u32).to_le_bytes());
    b.extend_from_slice(&hdr);
    let at = b.len();
    // body: form version, plugin info (none), the location table, the change forms, an empty form id array
    let table_at = at + 1 + 4;
    let cf_at = table_at + 40;
    let g3_at = cf_at + cfs.len();
    let fid_at = g3_at;
    b.push(78);
    b.extend_from_slice(&0u32.to_le_bytes());
    for v in [fid_at, 0, 0, 0, cf_at, g3_at, 0, 0, 0, forms.len()] {
        b.extend_from_slice(&(v as u32).to_le_bytes());
    }
    b.extend_from_slice(&cfs);
    b.extend_from_slice(&0u32.to_le_bytes());
    b
}

#[cfg(test)]
mod tests {
    use super::*;

    const INN: u32 = 0x133C6;
    const TAMRIEL: u32 = 0x3C;

    /// (round 204) The server's world file reads back exactly; a seed from saves that disagree takes it, and without it the vote and a
    /// line per dispute plus the count.
    #[test]
    fn the_server_world_reads_back_exactly_and_a_seed_takes_it_over_the_vote() {
        let a = |space: u32, pos: [f32; 3], yaw_known: bool, dead: bool| ServerActor { place: Place { space, pos, yaw: if yaw_known { 1.2345679 } else { 0.0 } }, yaw_known, enabled: !dead, dead };
        let w = ServerWorld {
            version: SERVER_WORLD_VERSION,
            actors: BTreeMap::from([(0x1A677, a(0x46033, [31659.123, 4188.0625, -207.3], false, false)), (0x13486, a(INN, [-1261.7, 21.1, 0.0], true, true))]),
            fills: vec![(0x44C56, 8, 0xFD00_0001), (0x45923, 6, 0x198BA)],
            taken: vec![(0x39645, 11, 0x39647)],
            created: vec![ServerCreated { quest: 0x3372B, alias: 47, base: 0xAA7D6, place: Place { space: TAMRIEL, pos: [15671.25, -81493.1, 8203.0], yaw: 0.0 }, enabled: true, dead: false }],
            dead_known: true,
        };
        assert!(ServerWorld::parse("v 1\nT 00039645 -1 00039647\n").is_err());
        assert!(ServerWorld::parse("v 1\nT 00039645 11\n").is_err());
        assert!(ServerWorld::parse("v 1\nF 00039645 11 FD000075\n").unwrap().taken.is_empty());
        let back = ServerWorld::parse(&w.to_text()).unwrap();
        assert_eq!(back, w);
        assert!(ServerWorld::parse("v 2\n").is_err() && ServerWorld::parse("A 1 2 3\n").is_err());
        let one = |space, pos: [f32; 3]| BTreeMap::from([(0x1A677u32, Place { space, pos, yaw: 0.5 })]);
        let saves = || vec![("a.ess".to_string(), one(TAMRIEL, [76105.0, -65588.0, 10716.0])), ("b.ess".to_string(), one(TAMRIEL, [75346.0, -59300.0, 10371.0])), ("c.ess".to_string(), one(0x46033, [31600.0, 4100.0, -200.0]))];
        let (s, log) = Seeds::from_saves_with(saves(), None, Some(&w));
        assert_eq!(s.get(0x1A677).map(|p| (p.space, p.pos, p.yaw)), Some((0x46033, [31659.123, 4188.0625, -207.3], 0.5)), "{log:?}");
        assert_eq!(s.get(0x13486).map(|p| p.yaw), Some(1.2345679), "the sim's heading");
        assert!(log.iter().any(|l| l.starts_with("seed: 0001A677: the server's place 00046033")), "{log:?}");
        assert!(s.disputed.is_empty(), "{:?}", s.disputed);
        let (s, log) = Seeds::from_saves_with(saves(), None, None);
        assert_eq!(s.get(0x1A677).map(|p| p.space), Some(TAMRIEL));
        assert!(log.iter().any(|l| l.starts_with("seed: 0001A677: the saves disagree")), "{log:?}");
        assert!(log.iter().any(|l| l.starts_with("seed: 1 actors the saves disagree on, no server places")), "{log:?}");
    }

    /// (r951) an actor's record as `Actor::SaveGame` writes it: 40 bytes of the variable parts, the fixed run, the state, a tail
    fn achr(life: u8) -> Vec<u8> {
        let mut b = vec![0u8; 40];
        b.push(0xFF);
        b.extend(1.0f32.to_le_bytes());
        b.extend((-1.0f32).to_le_bytes());
        b.extend([0u8; 40]);
        b.extend(60.0f32.to_le_bytes());
        b.extend([0u8; 3]);
        b.extend([0x80, 0, 0, 0, life, 0, 0, 0, 1, 0, 0, 0, 0, 1, 0, 0, 0, 0]);
        b.extend([0u8; 30]);
        b
    }

    #[test]
    fn r951_an_actors_life_state_is_found_in_its_record() {
        for l in [0, 1, 2, 6, 7] {
            assert_eq!(life_state(&achr(l)), Some(l));
        }
        assert_eq!(life_state(&achr(9)), None, "no such life state: not the run");
        assert_eq!(life_state(&achr(2)[..90]), None, "cut short");
        assert_eq!(life_state(&[]), None);
        let two = |a, b| [achr(a), achr(b)].concat();
        assert_eq!((life_state(&two(2, 2)), life_state(&two(2, 0))), (Some(2), None), "two runs that differ: nothing is said");
    }

    #[test]
    fn r951_saves_that_disagree_on_a_death_are_the_servers_vote_and_no_save_decides_alone() {
        let save = |n: &str, l: &[(u32, Option<u8>)]| (n.to_string(), l.iter().copied().collect::<BTreeMap<_, _>>());
        const ALL: u32 = 0x105A35;
        const TWO: u32 = 0x105A36;
        const HOST_ONLY: u32 = 0xEC18B;
        const BOUND: u32 = 0x198BA;
        const UNREAD: u32 = 0x13486;
        let host = save("host.ess", &[(ALL, Some(2)), (TWO, Some(0)), (HOST_ONLY, Some(2)), (BOUND, Some(6)), (UNREAD, None)]);
        let bjorn = save("Bjorn.ess", &[(ALL, Some(2)), (TWO, Some(2)), (HOST_ONLY, Some(0)), (BOUND, Some(6)), (UNREAD, Some(2))]);
        let freya = save("Freya.ess", &[(ALL, Some(1)), (TWO, Some(2)), (UNREAD, Some(2))]);
        let (dead, log) = deaths_agreed(&[host.clone(), bjorn.clone(), freya.clone()]);
        assert_eq!(dead, vec![UNREAD, ALL, TWO], "the host's lone corpse is alive (a save with no record of it: alive), its lone living one is dead");
        assert!(log[0].contains("3 actors dead") && log.iter().any(|l| l.contains("000EC18B is dead in 1 of 3") && l.ends_with("alive, as the game data has it")), "{log:?}");
        assert_eq!(deaths_agreed(&[freya, bjorn, host.clone()]).0, dead, "whoever's save it is");
        assert!(deaths_agreed(&[host, save("Bjorn.ess", &[])]).0.is_empty(), "a tie is the game data's");
        assert!(deaths_agreed(&[]).0.is_empty());
    }

    #[test]
    fn r951_the_servers_own_record_wins_over_the_saves_dead() {
        let place = Place { space: TAMRIEL, pos: [0.0; 3], yaw: 0.0 };
        let world = |known| ServerWorld {
            version: SERVER_WORLD_VERSION,
            actors: BTreeMap::from([(0x105A35, ServerActor { place, yaw_known: false, enabled: true, dead: false })]),
            dead_known: known,
            ..Default::default()
        };
        for known in [false, true] {
            assert_eq!(ServerWorld::parse(&world(known).to_text()).unwrap(), world(known), "the line reads back");
        }
        let seeds = |server| Seeds { dead: vec![0x105A35, 0x105A36, 0xFF000867, 0x9B0DB, 0xB01], server, ..Default::default() };
        let take = |s: Seeds| s.dead_to_take(|f| f == 0x9B0DB, |f| f != 0xB01);
        assert_eq!(take(seeds(None)), vec![0x105A35, 0x105A36], "not a created one, not one the ledger has a word on, not an item");
        assert_eq!(take(seeds(Some(world(false)))), vec![0x105A35, 0x105A36], "an old checkpoint's `dead 0`: it never heard of the death");
        assert_eq!(take(seeds(Some(world(true)))), vec![0x105A36], "the server knew it alive: the saves' false death is not taken");
    }

    #[test]
    fn a_save_gives_each_moved_reference_its_space_position_and_yaw() {
        let b = test_save(&[
            (0x3550C, 1, 0x2000_0002, TAMRIEL, [23096.6, -44532.7, -47.1], 2.408),
            (0x13486, 1, 0x8200_0002, INN, [-1261.7, 21.1, 0.0], 1.783),
            (0x13485, 1, 0x0000_0020, INN, [1.0, 2.0, 3.0], 0.0), // inventory only: no place in its data
            (0xB01, 0, 0x0000_0002, INN, [1.0, 2.0, 3.0], 0.0), // a moved REFR (an item): not an actor
        ]);
        let m = read_places(&b).unwrap();
        assert_eq!(m.len(), 2, "{m:?}");
        assert_eq!(m[&0x3550C], Place { space: TAMRIEL, pos: [23096.6, -44532.7, -47.1], yaw: 2.408 });
        assert_eq!(m[&0x13486].space, INN);
    }

    /// A QUST change form as the gym's saves write it (round 28): u16 flags, then a vsval count of (u16 stage, u8 done) entries, then
    /// objectives and the rest (not read).
    fn qust(flags: u16, stages: &[(u16, u8)]) -> Vec<u8> {
        let mut d = flags.to_le_bytes().to_vec();
        d.push((stages.len() as u8) << 2); // (a one-byte vsval)
        for &(s, f) in stages {
            d.extend_from_slice(&s.to_le_bytes());
            d.push(f);
        }
        d.extend_from_slice(&[0, 0, 0, 0, 1]); // (no objectives, then runtime data: ignored)
        d
    }

    #[test]
    fn a_saves_quests_say_running_completed_already_run_and_the_stages_done() {
        const WEJS21: u32 = 0xE892E;
        const MQ101: u32 = 0x3372B;
        let b = test_save_forms(&[
            (WEJS21, TYPE_QUST, 0x9400_0002, qust(0x0005, &[(0, 1), (255, 0)])),
            (MQ101, TYPE_QUST, 0xAC00_0002, qust(0x0122, &[(0, 1), (2, 0), (10, 1), (1000, 1)])),
            (0x3550C, 1, 0x2000_0002, vec![0; 27]), // an actor: not a quest
        ]);
        let q = read_quests(&b).unwrap();
        assert_eq!(q.len(), 2, "{q:?}");
        assert!(q[&WEJS21].running() && !q[&WEJS21].already_run && q[&WEJS21].done() == vec![0]);
        assert!(!q[&MQ101].running() && q[&MQ101].completed() && q[&MQ101].already_run);
        assert_eq!(q[&MQ101].done(), vec![0, 10, 1000]);
        // the vote: two saves run it, one never changed it -> running
        let saves = vec![("a.ess".to_string(), q.clone()), ("b.ess".to_string(), BTreeMap::new()), ("c.ess".to_string(), q.clone())];
        let (agreed, disputed) = quest_consensus(&saves);
        assert!(agreed[&WEJS21].running());
        assert_eq!(disputed.len(), 2, "{disputed:?}");
        let saves = vec![("a.ess".to_string(), q), ("b.ess".to_string(), BTreeMap::new()), ("c.ess".to_string(), BTreeMap::new())];
        assert!(quest_consensus(&saves).0.is_empty(), "two of three never changed them: the plugin's state");
    }

    /// The gym's m8ck-cave saves (SK_SEED_SAVES): the wilderness encounters the ledger never listed run, MQ101 ran and stopped.
    #[test]
    fn the_gym_checkpoint_runs_its_wilderness_encounters_and_mq101_already_ran() {
        let Some(dir) = std::env::var_os("SK_SEED_SAVES") else {
            println!("SK_SEED_SAVES unset: skipped");
            return;
        };
        let (q, log) = quests_from_dir(Path::new(&dir));
        println!("{}", log.join("\n"));
        if !Path::new(&dir).to_string_lossy().contains("m8ck") {
            return;
        }
        // WEJS21 runs in all three saves, WERoad07 in two (Freya's never changed it); WE100 only in the host's: its own engine's
        // encounter, so the vote leaves it unstarted
        for we in [0xE892E, 0x105D15] {
            assert!(q.get(&we).is_some_and(|w| w.running() && w.done() == vec![0]), "{we:08X}: {:?}", q.get(&we));
        }
        assert!(!q.contains_key(&0xA17AE), "WE100: {:?}", q.get(&0xA17AE));
        let mq101 = &q[&0x3372B];
        assert!(!mq101.running() && mq101.already_run && mq101.done().contains(&1000), "{mq101:?}");
    }

    /// (r787) A QUST change form as the gym's saves write it, by its own change flags: u16 quest flags (0x2), the stages (0x80000000: a
    /// vsval count of (u16 stage, u8 done)), the objectives (0x20000000: a vsval count of (u32 index, u32 state)), then the aliases
    /// (0x10000000: a byte, a u32 count) and the rest, never read.
    fn qust_objectives(flags: u32, qflags: u16, stages: &[(u16, u8)], objectives: &[(u32, u32)]) -> Vec<u8> {
        let mut d = qflags.to_le_bytes().to_vec();
        if flags & QUEST_STAGES_FLAG != 0 {
            d.push((stages.len() as u8) << 2);
            for &(s, f) in stages {
                d.extend_from_slice(&s.to_le_bytes());
                d.push(f);
            }
        }
        if flags & QUEST_OBJECTIVES != 0 {
            d.push((objectives.len() as u8) << 2);
            for &(i, s) in objectives {
                d.extend_from_slice(&i.to_le_bytes());
                d.extend_from_slice(&s.to_le_bytes());
            }
        }
        if flags & 0x1000_0000 != 0 {
            d.extend_from_slice(&[0, 1, 0, 0, 0, 3, 0, 0, 0, 0, 0x41, 0x34, 0x82]); // (one alias: 3 -> 00013482)
        }
        d.extend_from_slice(&[0, 0, 0, 0, 1]);
        d
    }

    /// (r787) The objectives a save shows, by the layouts read off m8ck-cave and mqrun-01-mq102 (their flags): a running quest's shown
    /// ones as the plugin names them (displayed; completed or completed-displayed: completed), a dormant one left out, a stopped quest's
    /// none, a quest with no objectives change none, one with objectives and no stages read right after its flags, a state the engine
    /// has not: that quest left out and said; the vote over three saves.
    #[test]
    fn a_saves_objectives_are_its_running_quests_shown_ones() {
        const MQ102: u32 = 0x4E50D;
        const MQ102A: u32 = 0x2BF9C;
        const MQ101: u32 = 0x3372B;
        const NO_STAGES: u32 = 0x105A60;
        const ODD: u32 = 0xB6031;
        let b = test_save_forms(&[
            (MQ102, TYPE_QUST, 0xBC00_0002, qust_objectives(0xBC00_0002, 0x2921, &[(5, 1), (10, 1), (20, 0)], &[(10, 1), (20, 0), (30, 3), (40, 2), (50, 5)])),
            (MQ102A, TYPE_QUST, 0x9400_0002, qust_objectives(0x9400_0002, 0x0101, &[(3, 1), (30, 1)], &[])),
            (MQ101, TYPE_QUST, 0xAC00_0002, qust_objectives(0xAC00_0002, 0x0122, &[(1000, 1)], &[(70, 1), (75, 1)])),
            (NO_STAGES, TYPE_QUST, 0x3400_0002, qust_objectives(0x3400_0002, 0x2011, &[], &[(10, 1)])),
            (ODD, TYPE_QUST, 0xBC00_0002, qust_objectives(0xBC00_0002, 0x2101, &[(10, 1)], &[(10, 9)])),
            (0x3550C, 1, 0x2000_0002, vec![0; 27]), // an actor: not a quest
        ]);
        let (m, bad) = read_objectives(&b).unwrap();
        assert_eq!(m.get(&MQ102), Some(&vec![(10, "displayed"), (30, "completed"), (40, "completed"), (50, "failed")]), "{m:?}");
        assert!(!m.contains_key(&MQ102A), "no objectives change: nothing shown");
        assert!(!m.contains_key(&MQ101), "a stopped quest shows nothing");
        assert_eq!(m.get(&NO_STAGES), Some(&vec![(10, "displayed")]), "objectives right after the flags when there are no stages");
        assert!(!m.contains_key(&ODD) && bad.len() == 1 && bad[0].contains("000B6031"), "{bad:?}");
        // the stages read as before (read_quests keys them on 0x04000000, which every such form has)
        assert_eq!(read_quests(&b).unwrap()[&MQ102].done(), vec![5, 10]);
        // the vote: two of three saves show 10 alone -> 10
        let one = |v: Vec<(i32, &'static str)>| BTreeMap::from([(MQ102, v)]);
        let saves = vec![("a.ess".to_string(), one(vec![(10, "displayed")])), ("b.ess".to_string(), one(vec![(10, "completed")])), ("c.ess".to_string(), one(vec![(10, "displayed")]))];
        let (agreed, disputed) = vote(&saves);
        assert_eq!((agreed[&MQ102].clone(), disputed.len()), (vec![(10, "displayed")], 1));
    }

    /// (r787) The gym's m8ck-cave saves (SK_SEED_SAVES): all three show MQ102's objective 10 (its RiverwoodFriend alias: Alvor), and
    /// nothing of MQ102A (no objectives change) or the stopped MQ101 (70, 75 displayed there).
    #[test]
    fn the_gym_checkpoint_shows_mq102s_objective_10() {
        let Some(dir) = std::env::var_os("SK_SEED_SAVES") else {
            println!("SK_SEED_SAVES unset: skipped");
            return;
        };
        let (o, log) = objectives_from_dir(Path::new(&dir));
        println!("{}", log.join("\n"));
        if !Path::new(&dir).to_string_lossy().contains("m8ck") {
            return;
        }
        assert_eq!(o.get(&0x4E50D), Some(&vec![(10, "displayed")]), "{o:?}");
        assert!(!o.contains_key(&0x2BF9C) && !o.contains_key(&0x3372B), "{o:?}");
        assert!(log.iter().all(|l| !l.contains("disagree") && !l.contains("not read")), "{log:?}");
    }

    /// (r684) A valid LZ4 block of random sequences: literal runs and matches with every offset up to the output so far, overlapping
    /// (off < len: the run-length case) and long ones (lengths past 15 + 255, extension bytes), and the size it decodes to.
    fn random_lz4(seed: u64, seqs: usize) -> (Vec<u8>, usize) {
        let mut x = seed | 1;
        let mut next = move || {
            x ^= x << 13;
            x ^= x >> 7;
            x ^= x << 17;
            x
        };
        let (mut src, mut size) = (Vec::new(), 0usize);
        let ext = |src: &mut Vec<u8>, mut v: usize| {
            while v >= 255 {
                src.push(255);
                v -= 255;
            }
            src.push(v as u8);
        };
        for k in 0..seqs {
            let lit = [0usize, 1, 3, 14, 15, 16, 300][(next() % 7) as usize].max(if size == 0 { 1 } else { 0 });
            let last = k + 1 == seqs;
            let ml = if last { 0 } else { [4usize, 5, 18, 19, 20, 64, 600, 4000][(next() % 8) as usize] };
            let token = ((lit.min(15) as u8) << 4) | if last { 0 } else { (ml - 4).min(15) as u8 };
            src.push(token);
            if lit >= 15 {
                ext(&mut src, lit - 15);
            }
            for _ in 0..lit {
                src.push((next() % 7) as u8);
            }
            size += lit;
            if last {
                break;
            }
            let off = 1 + (next() as usize % size.min([1usize, 2, 3, 8, 70000][(next() % 5) as usize]));
            src.extend_from_slice(&[(off & 0xFF) as u8, (off >> 8) as u8]);
            if ml - 4 >= 15 {
                ext(&mut src, ml - 4 - 15);
            }
            size += ml;
        }
        (src, size)
    }

    /// The LZ4 match copy as it was before r684, a byte at a time (r721: production copies in slices only, `copy_match`): the
    /// reference the decoder is held to.
    fn copy_bytewise(out: &mut Vec<u8>, start: usize, ml: usize) {
        for k in 0..ml {
            let v = out[start + k];
            out.push(v);
        }
    }

    /// A save's layout as the byte-at-a-time copy decodes its body: the reference `layout_made` (and the memo) are held to.
    fn layout_bytewise(bytes: &[u8]) -> Result<Layout, String> {
        layout_of(body_with(bytes, |src, size| lz4_block_with(src, size, copy_bytewise))?)
    }

    /// (r684; r721: the only path) the slice copy (`lz4_block`) decodes every block to the bytes the byte-at-a-time copy makes.
    #[test]
    fn the_lz4_slice_copy_decodes_the_same_bytes_as_the_byte_copy() {
        let src = [0x35, b'a', b'b', b'c', 3, 0];
        assert_eq!(lz4_block(&src, 12).unwrap(), b"abcabcabcabc");
        assert_eq!(lz4_block_with(&src, 12, copy_bytewise).unwrap(), b"abcabcabcabc");
        for seed in 1..400u64 {
            let (src, size) = random_lz4(seed * 0x9E37_79B9, 3 + (seed % 40) as usize);
            let reference = lz4_block_with(&src, size, copy_bytewise).unwrap();
            assert_eq!(reference.len(), size, "seed {seed}: the generator's size");
            assert!(lz4_block(&src, size).unwrap() == reference, "seed {seed}: the slice copy differs");
        }
    }

    /// (r684) The layout memo: the same bytes give the kept value (made once), a changed byte is made again (the key is the content,
    /// not a name), at most `cap` are kept (the oldest goes), and an error is never kept.
    #[test]
    fn the_layout_memo_is_keyed_by_the_content_and_bounded() {
        static M: std::sync::Mutex<Vec<(u64, usize, std::sync::Arc<String>)>> = std::sync::Mutex::new(Vec::new());
        let made = std::cell::Cell::new(0);
        let get = |b: &[u8]| {
            memo_get_or(&M, b, 2, || {
                made.set(made.get() + 1);
                Ok(String::from_utf8_lossy(b).into_owned())
            })
            .unwrap()
        };
        let a1 = get(b"save one");
        let a2 = get(b"save one");
        assert!(std::sync::Arc::ptr_eq(&a1, &a2) && made.get() == 1, "the same bytes: kept, made once ({})", made.get());
        assert_eq!(*get(b"save onf"), "save onf");
        assert_eq!(made.get(), 2, "one byte changed: made again");
        get(b"save three");
        assert_eq!(made.get(), 3);
        get(b"save one");
        assert_eq!(made.get(), 4, "cap 2: the oldest was dropped, so it is made again");
        assert_eq!(M.lock().unwrap().len(), 2);
        assert!(memo_get_or(&M, b"bad", 2, || Err::<String, _>("no".into())).is_err());
        assert!(memo_get_or(&M, b"bad", 2, || Ok("made".to_string())).is_ok_and(|v| *v == "made"), "an error is not kept");
    }

    /// (r684; r721: the only path) a save's layout through the memo (`layout`) is the one made afresh with the byte-at-a-time copy,
    /// field for field, and a second read is the kept one; a save that differs in one byte is not given another's layout. The kept-or-
    /// made checks use a memo of the test's own: since r721 every test that reads a save shares `LAYOUTS` (cap 6) from its own thread.
    #[test]
    fn a_saves_kept_layout_is_the_layout_made_afresh() {
        let b = test_save_forms(&[(0x3372B, TYPE_QUST, 0xAC00_0002, qust(0x0122, &[(0, 1), (10, 1)])), (0x3550C, 1, 0x2000_0002, vec![7; 27])]);
        let reference = layout_bytewise(&b).unwrap();
        assert!(*layout(&b).unwrap() == reference, "the layout `layout` gives differs");
        static M: std::sync::Mutex<Vec<(u64, usize, std::sync::Arc<Layout>)>> = std::sync::Mutex::new(Vec::new());
        let kept = memo_get_or(&M, &b, LAYOUT_MEMO, || layout_made(&b)).unwrap();
        assert!(*kept == reference, "the kept layout differs");
        let again = memo_get_or(&M, &b, LAYOUT_MEMO, || Err("made again".into())).unwrap();
        assert!(std::sync::Arc::ptr_eq(&kept, &again), "the second read is the kept layout");
        let mut c = b.clone();
        *c.last_mut().unwrap() ^= 1;
        assert!(memo_get_or(&M, &c, LAYOUT_MEMO, || Err("made".into())).is_err(), "other bytes are made, never given the kept one");
    }

    /// (r684; r721: the only path) The real saves (SK_FASTSTART_SAVES: a checkpoint's folder, e.g. the gym's qMQ203ayy-cave): every
    /// save's layout is the one the byte-at-a-time copy makes, so every reader built on it (places, quests, location data, globals,
    /// factions, script variables, timers) is.
    #[test]
    fn the_real_saves_layouts_are_the_byte_copys() {
        let Some(dir) = std::env::var_os("SK_FASTSTART_SAVES").map(std::path::PathBuf::from) else {
            println!("SK_FASTSTART_SAVES unset: not checked");
            return;
        };
        let mut n = 0;
        for p in std::fs::read_dir(&dir).unwrap().flatten().map(|e| e.path()).filter(|p| p.extension().is_some_and(|x| x == "ess")) {
            let b = std::fs::read(&p).unwrap();
            let reference = layout_bytewise(&b).unwrap();
            assert!(layout_made(&b).unwrap() == reference, "{}: the layout differs from the byte copy's", p.display());
            n += 1;
        }
        assert!(n > 0, "no saves in {}", dir.display());
        println!("{n} real saves: the same layout as the byte copy's");
    }

    #[test]
    fn the_lz4_block_round_trips_a_literal_and_a_match() {
        // "abcabcabcabc": 3 literals then a match of 9 at offset 3
        let src = [0x35, b'a', b'b', b'c', 3, 0];
        assert_eq!(lz4_block(&src, 12).unwrap(), b"abcabcabcabc");
    }

    fn placed(f: u32) -> Option<Place> {
        match f {
            0x3550C => Some(Place { space: INN, pos: [-211.0, 203.1, 0.0], yaw: 2.408 }),
            0x13486 => Some(Place { space: INN, pos: [-1312.8, 18.3, 0.0], yaw: 1.783 }),
            _ => None,
        }
    }

    #[test]
    fn the_saves_vote_and_the_medoid_is_taken_with_no_save_the_authority() {
        let p = |s, x, y| Place { space: s, pos: [x, y, 0.0], yaw: 2.4 };
        // the m8ck-cave saves: Embry outside in all three, 170 units apart in Bjorn's
        let saves = vec![
            ("Bjorn.ess".into(), [(0x3550C, p(TAMRIEL, 23259.8, -44476.2))].into_iter().collect()),
            ("Freya.ess".into(), [(0x3550C, p(TAMRIEL, 23097.0, -44532.6))].into_iter().collect()),
            ("host.ess".into(), [(0x3550C, p(TAMRIEL, 23096.6, -44532.7))].into_iter().collect()),
        ];
        let s = consensus(saves, &placed);
        let e = s.get(0x3550C).unwrap();
        assert_eq!((e.space, e.pos[0], e.pos[1]), (TAMRIEL, 23097.0, -44532.6));
        assert!(s.disputed.is_empty(), "{:?}", s.disputed);
        // one save alone moved him: the two that didn't have him at his placed spot, and they win
        let saves = vec![
            ("a".into(), [(0x3550C, p(TAMRIEL, 23097.0, -44532.6))].into_iter().collect()),
            ("b".into(), BTreeMap::new()),
            ("c".into(), BTreeMap::new()),
        ];
        let s = consensus(saves, &placed);
        assert!(s.get(0x3550C).is_none(), "the placed spot wins 2 to 1: nothing to seed");
        assert_eq!(s.disputed.len(), 1, "{:?}", s.disputed);
    }

    #[test]
    fn a_scene_that_drives_an_npc_in_the_inn_keeps_it_there_and_the_player_is_never_seeded() {
        let p = |s, x, y| Place { space: s, pos: [x, y, 0.0], yaw: 2.4 };
        let save = || -> BTreeMap<u32, Place> { [(0x3550C, p(TAMRIEL, 23097.0, -44532.6)), (0x13486, p(INN, -1261.7, 21.1)), (PLAYER, p(TAMRIEL, 1.0, 2.0))].into_iter().collect() };
        let mut s = consensus(vec![("a".into(), save()), ("b".into(), save())], &placed);
        assert!(s.get(PLAYER).is_none(), "each game's own player");
        assert_eq!(s.keep_in(INN, &[0x3550C, 0x13486]), vec![0x3550C], "Embry's outside seed dropped (--sim-drive 3550C)");
        assert!(s.get(0x3550C).is_none() && s.get(0x13486).is_some(), "Orgnar's seed is in the inn: kept");
    }

    /// The gym's checkpoint saves, when this machine has them (SK_SEED_SAVES=<dir with host/Bjorn/Freya.ess>): Embry outside in Riverwood,
    /// Orgnar and Delphine in the inn.
    #[test]
    fn the_gym_checkpoint_has_embry_outside_and_orgnar_and_delphine_in_the_inn() {
        let Some(dir) = std::env::var_os("SK_SEED_SAVES") else {
            println!("SK_SEED_SAVES unset: skipped");
            return;
        };
        let world = std::env::var("SK_CATALOG").ok().and_then(|c| std::fs::read_to_string(Path::new(&c).join("world.txt")).ok());
        let (s, log) = Seeds::from_dir(Path::new(&dir), world.as_deref());
        println!("{}", log.join("\n"));
        assert_eq!(s.saves.len(), 3, "{log:?}");
        let e = s.get(0x3550C).expect("Embry moved");
        assert_eq!(e.space, TAMRIEL);
        assert!((e.pos[0] - 23097.0).abs() < 300.0 && (e.pos[1] + 44533.0).abs() < 300.0, "{e:?}");
        assert_eq!(s.get(0x13486).map(|p| p.space), Some(INN));
        assert_eq!(s.get(0x13485).map(|p| p.space), Some(INN));
        assert_eq!(s.get(0x1348A).map(|p| p.space), Some(TAMRIEL), "Sven outside");
        if world.is_some() {
            let (k, cell) = s.key_of(e);
            assert!(!k.is_interior() && cell != 0, "Embry's bank cell outside: {k:?} {cell:08X}");
            assert_eq!(s.placed[&0x3550C].2, INN, "placed in the inn");
            println!("Embry: placed {:?}, the saves' {e:?} in cell {cell:08X}", s.placed[&0x3550C].0);
        }
    }

    /// (mq-run round 181) The Papyrus chunk's update lists, from a chunk the test builds with the layout read off the real saves (an
    /// empty VM, then the other data: three empty wait lists, one real-time and one game-time entry). Synthetic: the real-save check is
    /// `the_checkpoint_saves_hold_their_update_registrations`. A wrong version, a count past the end or an unknown entry kind reads
    /// nothing.
    #[test]
    fn the_papyrus_update_lists_read_and_a_bad_chunk_reads_nothing() {
        let entry = |kind: u8, left: u32, interval: u32, alias: u16, rid: [u8; 3]| {
            let mut e = vec![kind];
            e.extend(left.to_le_bytes());
            e.extend(interval.to_le_bytes());
            e.extend(0u16.to_le_bytes());
            e.extend(alias.to_le_bytes());
            e.extend(rid);
            e
        };
        let chunk = |version: u16, kind: u8| {
            let mut b = version.to_le_bytes().to_vec();
            b.extend([0u8; 4 * 6]); // strings, scripts, instances, references, arrays, next stack id
            b.extend([0u8; 4]); // active stacks
            b.extend([0u8; 4 * 3]); // function messages, suspended stacks x2
            b.extend([0u8; 4 * 3]); // unknown (0: no second), unknowns0, queued unbinds
            b.extend(5u16.to_le_bytes());
            b.extend([0u8; 4 * 3]); // the wait lists
            b.extend(1u32.to_le_bytes());
            b.extend(entry(kind, 3142, 30000, 0xFFFF, [0x40, 0x2B, 0x6E])); // Skyrim.esm 00002B6E
            b.extend(1u32.to_le_bytes());
            b.extend(entry(0, 481, 1000, 3, [0x40, 0x0B, 0xF9]));
            b
        };
        let got = papyrus_timers(&chunk(6, 1), &[]).unwrap();
        assert_eq!(got, vec![
            SavedTimer { form: 0x2B6E, alias: -1, game: false, single: true, left: 3142, interval: 30000 },
            SavedTimer { form: 0xBF9, alias: 3, game: true, single: false, left: 481, interval: 1000 },
        ]);
        assert_eq!((got[0].event(), got[0].left_units(), got[0].interval_units()), ("OnUpdate", 3.142, 0.0));
        assert_eq!((got[1].event(), got[1].left_units(), got[1].interval_units()), ("OnUpdateGameTime", 0.481, 1.0));
        assert!(papyrus_timers(&chunk(5, 1), &[]).is_err(), "another version");
        assert!(papyrus_timers(&chunk(6, 2), &[]).is_err(), "an unknown kind");
        let c = chunk(6, 1);
        assert!(papyrus_timers(&c[..c.len() - 5], &[]).is_err(), "cut short");
        let mut big = chunk(6, 1);
        big[2] = 0xFF; // a string count past the chunk
        assert!(papyrus_timers(&big, &[]).is_err());
        // the saves vote; a tie goes to the earlier save; a registration one save of three has is not taken
        let t = |left| SavedTimer { form: 0x2B74, alias: -1, game: true, single: false, left, interval: 1000 };
        let lone = SavedTimer { form: 0xCA209, alias: -1, game: true, single: false, left: 5, interval: 8 };
        let (agreed, log) = timer_consensus(&[("Bjorn.ess".into(), vec![t(480)]), ("Freya.ess".into(), vec![t(485)]), ("host.ess".into(), vec![t(481), lone])]);
        assert_eq!(agreed, vec![t(480)], "{log:?}");
        assert_eq!(log.len(), 1);
    }

    /// (mq-run round 181) The real checkpoint saves' update lists (SK_TIMER_SAVES: a directory of a checkpoint's host/Bjorn/Freya .ess,
    /// e.g. the gym's mqrun-01-mq102; skipped without it). Each reads whole; DLC1SeranaLevelingScript's RegisterForUpdateGameTime(24)
    /// (02002B74 here, the Dawnguard form) is a repeating 1000 with 480..485 left; BYOH's RegisterForSingleUpdateGameTime(1) a single 41.
    #[test]
    fn the_checkpoint_saves_hold_their_update_registrations() {
        let Ok(dir) = std::env::var("SK_TIMER_SAVES") else { return };
        let (agreed, log) = timers_from_dir(Path::new(&dir));
        for l in &log {
            println!("{l}");
        }
        for t in &agreed {
            println!("{t:?}");
        }
        assert!(log.iter().filter(|l| l.contains("not read")).count() == 0, "{log:?}");
        let serana = agreed.iter().find(|t| t.form == 0x0200_2B74 && t.game).expect("Serana's leveling update");
        assert!(!serana.single && serana.interval == 1000 && (470..=500).contains(&serana.left), "{serana:?}");
        let byoh = agreed.iter().find(|t| t.form == 0x0300_4291 && t.game).expect("BYOH's adoption update");
        assert!(byoh.single && byoh.interval == 41, "{byoh:?}");
    }

    /// (mq-run round 223) The location keyword data as the qMQ302ay-cave saves hold it (the bytes of host.ess's change forms for
    /// Winterhold 0001676B, Hjaalmarch 0001676E and 00016772): CWOwner 2, 1, and two values on the third; a location without the
    /// KEYWORDDATA change flag gives none.
    #[test]
    fn location_keyword_data_from_a_save() {
        let hex = |s: &str| (0..s.len()).step_by(2).map(|i| u8::from_str_radix(&s[i..i + 2], 16).unwrap()).collect::<Vec<u8>>();
        let save = test_save_forms(&[
            (0x1676B, TYPE_LCTN, LOCATION_KEYWORDDATA, hex("0442a45600000040")),
            (0x1676E, TYPE_LCTN, LOCATION_KEYWORDDATA, hex("0442a4560000803f")),
            (0x16772, TYPE_LCTN, LOCATION_KEYWORDDATA, hex("0842a4560000803f4cba990000803f")),
            (0x16770, TYPE_LCTN, 0x8000_0000, hex("0442a45600000040")),
        ]);
        let d = read_location_data(&save).unwrap();
        assert_eq!(d.get(&(0x1676B, 0x2A456)), Some(&2.0));
        assert_eq!(d.get(&(0x1676E, 0x2A456)), Some(&1.0));
        assert_eq!(d.get(&(0x16772, 0x2A456)), Some(&1.0));
        assert_eq!(d.get(&(0x16772, 0x0CBA99)), Some(&1.0));
        assert_eq!(d.len(), 4, "{d:?}");
        // the saves' vote: two of three say 2, the third has nothing (0)
        let one: BTreeMap<(u32, u32), f32> = [((0x1676B, 0x2A456), 2.0)].into_iter().collect();
        let (agreed, disputed) = location_data_consensus(&[("a".into(), one.clone()), ("b".into(), one), ("c".into(), BTreeMap::new())]);
        assert_eq!(agreed.get(&(0x1676B, 0x2A456)), Some(&2.0));
        assert_eq!(disputed.len(), 1);
    }

    /// (mq-run round 226) The global variables entry (UESP "Global Variables": vsval count, (RefID, f32)); left-over bytes read nothing.
    #[test]
    fn global_variables_read_and_a_bad_entry_reads_nothing() {
        let mut e = vec![2 << 2, 0x42, 0x3A, 0x43];
        e.extend(1.0f32.to_le_bytes());
        e.extend([0x40, 0x00, 0x39]);
        e.extend(14.5f32.to_le_bytes());
        let g = global_vars(&e, &[]).unwrap();
        assert_eq!(g.get(&0x23A43), Some(&1.0));
        assert_eq!(g.get(&0x39), Some(&14.5));
        assert!(calendar_global(0x39) && !calendar_global(0x23A43));
        e.push(0);
        assert!(global_vars(&e, &[]).is_err(), "left over");
        assert!(global_vars(&e[..e.len() - 3], &[]).is_err(), "cut short");
    }

    /// (r874) The world clock's start from the saves: the median save's GameDaysPassed, the majority's TimeScale; none without the day.
    #[test]
    fn r874_the_calendar_is_the_median_save_day_and_the_majority_timescale() {
        let g = |d: Option<f32>, s: Option<f32>| -> BTreeMap<u32, f32> { d.map(|d| (0x39, d)).into_iter().chain(s.map(|s| (0x3A, s))).collect() };
        let each = vec![("a".to_string(), g(Some(1.52), Some(20.0))), ("b".to_string(), g(Some(1.50), Some(20.0))), ("c".to_string(), g(Some(1.55), Some(30.0)))];
        let (d, s) = calendar_of(&each).unwrap();
        assert!((d - 1.52).abs() < 1e-6 && s == 20.0, "{d} {s}");
        assert_eq!(calendar_of(&[("a".to_string(), g(None, Some(20.0)))]), None);
        let (d, s) = calendar_of(&[("a".to_string(), g(Some(2.0), None))]).unwrap();
        assert!(d == 2.0 && s == 0.0);
    }

    /// (mq-run round 226) The player's faction list (NPC_ 00000007, CHANGE_ACTOR_BASE_FACTIONS): Bjorn's bytes with the form-id-array
    /// refs left out (the synthetic save has none): the plugin's four, Dawnguard's, and 000B80FE removed (-1); base data bits read nothing.
    #[test]
    fn the_player_factions_read_from_the_npc_change_form() {
        let hex = |s: &str| (0..s.len()).step_by(2).map(|i| u8::from_str_radix(&s[i..i + 2], 16).unwrap()).collect::<Vec<u8>>();
        let data = hex("1849e0c9004f207300400db10048f3e8004b80feff42c6c8000c412fcd412fcc5031d3");
        let f = read_player_factions(&test_save_forms(&[(0x7, TYPE_NPC, 0x0200_0A78, data.clone())])).unwrap().unwrap();
        let want: BTreeMap<u32, i32> = [(0x9E0C9, 0), (0xF2073, 0), (0xDB1, 0), (0x8F3E8, 0), (0xB80FE, -1), (0x2C6C8, 0)].into_iter().collect();
        assert_eq!(f, want);
        assert_eq!(read_player_factions(&test_save_forms(&[(0x7, TYPE_NPC, 0x10, data.clone())])).unwrap(), None, "no faction change");
        assert_eq!(read_player_factions(&test_save_forms(&[(0x8, TYPE_NPC, 0x40, data.clone())])).unwrap(), None, "another NPC");
        assert!(read_player_factions(&test_save_forms(&[(0x7, TYPE_NPC, 0x42, data)])).is_err(), "base data first");
        // the vote: two of three have 0002C6C8, one removed 000B80FE
        let one: BTreeMap<u32, i32> = [(0x2C6C8, 0)].into_iter().collect();
        let two: BTreeMap<u32, i32> = [(0x2C6C8, 0), (0xB80FE, -1)].into_iter().collect();
        let (agreed, disputed) = vote(&[("a".into(), one), ("b".into(), two), ("c".into(), BTreeMap::new())]);
        assert_eq!(agreed.into_iter().collect::<Vec<_>>(), vec![(0x2C6C8, 0)]);
        assert_eq!(disputed.len(), 2);
    }

    /// (mq-run round 226) The Papyrus chunk's script table, instance table and instance data, built with the layout the real saves read
    /// (CWScript's own members after Form's and Quest's none): a quest's Int, object (the instance table's form), String and Float read,
    /// an array skipped and counted; an instance whose member count is not its script's is left out.
    #[test]
    fn quest_script_variables_read_from_the_papyrus_chunk() {
        let chunk = |members: u32| {
            let strs = ["Form", "", "Quest", "cwscript", "::playerAllegiance_var", "Int", "::CWPlayerAllegiance_var", "GlobalVariable", "::Name_var", "String", "::f_var", "Float", "::arr_var", "Int[]", "Hello"];
            let idx = |t: &str| strs.iter().position(|x| *x == t).unwrap() as u32;
            let mut b = 6u16.to_le_bytes().to_vec();
            b.extend((strs.len() as u32).to_le_bytes());
            for t in strs {
                b.extend((t.len() as u16).to_le_bytes());
                b.extend(t.as_bytes());
            }
            let script = |b: &mut Vec<u8>, name: &str, parent: &str, m: &[(&str, &str)]| {
                b.extend(idx(name).to_le_bytes());
                b.extend(idx(parent).to_le_bytes());
                b.extend((m.len() as u32).to_le_bytes());
                for (n, t) in m {
                    b.extend(idx(n).to_le_bytes());
                    b.extend(idx(t).to_le_bytes());
                }
            };
            b.extend(4u32.to_le_bytes());
            script(&mut b, "Form", "", &[]);
            script(&mut b, "Quest", "Form", &[]);
            script(&mut b, "GlobalVariable", "Form", &[]);
            script(&mut b, "cwscript", "Quest", &[("::playerAllegiance_var", "Int"), ("::CWPlayerAllegiance_var", "GlobalVariable"), ("::Name_var", "String"), ("::f_var", "Float"), ("::arr_var", "Int[]")]);
            let inst = |b: &mut Vec<u8>, id: u64, name: &str, rid: [u8; 3]| {
                b.extend(id.to_le_bytes());
                b.extend(idx(name).to_le_bytes());
                b.extend(0u16.to_le_bytes());
                b.extend((-1i16).to_le_bytes());
                b.extend(rid);
                b.push(0);
            };
            b.extend(2u32.to_le_bytes());
            inst(&mut b, 100, "cwscript", [0x41, 0x9E, 0x53]);
            inst(&mut b, 200, "GlobalVariable", [0x42, 0x3A, 0x43]);
            b.extend([0u8; 4 * 3]); // references, arrays, next stack id
            b.extend([0u8; 4]); // active stacks
            let data = |b: &mut Vec<u8>, id: u64, ty: &str, vars: &[u8], n: u32| {
                b.extend(id.to_le_bytes());
                b.push(0);
                b.extend(idx(ty).to_le_bytes());
                b.extend(0u32.to_le_bytes());
                b.extend(n.to_le_bytes());
                b.extend(vars);
            };
            let mut vars = vec![3];
            vars.extend(1i32.to_le_bytes());
            vars.push(1);
            vars.extend(idx("GlobalVariable").to_le_bytes());
            vars.extend(200u64.to_le_bytes());
            vars.push(2);
            vars.extend(idx("Hello").to_le_bytes());
            vars.push(4);
            vars.extend(2.5f32.to_le_bytes());
            vars.push(15);
            vars.extend(7u64.to_le_bytes());
            data(&mut b, 100, "cwscript", &vars[..if members == 5 { vars.len() } else { vars.len() - 9 }], members);
            data(&mut b, 200, "GlobalVariable", &[], 0);
            b.extend([0u8; 4 * 3]); // function messages, suspended stacks x2
            b.extend([0u8; 4 * 3]); // unknown, unknowns0, queued unbinds
            b.extend(5u16.to_le_bytes());
            b.extend([0u8; 4 * 3]); // the wait lists
            b.extend([0u8; 4 * 2]); // no update registrations
            b
        };
        let p = papyrus_chunk(&chunk(5), &[]).unwrap();
        assert_eq!(p.quest_scripts, vec![SavedScript {
            form: 0x19E53,
            script: "cwscript".into(),
            vars: vec![
                ("::playerAllegiance_var".into(), SavedVar::Int(1)),
                ("::CWPlayerAllegiance_var".into(), SavedVar::Object { ty: "GlobalVariable".into(), form: 0x23A43, alias: -1 }),
                ("::Name_var".into(), SavedVar::Str("Hello".into())),
                ("::f_var".into(), SavedVar::Float(2.5)),
            ],
        }]);
        assert_eq!((p.arrays_skipped, p.instances_mismatched), (1, 0));
        let q = papyrus_chunk(&chunk(4), &[]).unwrap();
        assert_eq!((q.quest_scripts.len(), q.instances_mismatched), (0, 1));
    }

    /// (mq-run round 226) The real seed saves (SK_SEED_SAVES_DIR), read against tests/data/qmq302ay-seed-state.txt, which an independent
    /// decoder (Python, the same UESP layout) wrote from the same three saves: every agreed global, each save's player factions and every
    /// CWScript variable read the same.
    #[test]
    fn seed_state_from_the_seed_saves_matches_the_fixture() {
        let Ok(dir) = std::env::var("SK_SEED_SAVES_DIR") else { return };
        let dir = Path::new(&dir);
        let fixture = include_str!("../tests/data/qmq302ay-seed-state.txt");
        let hex = |s: &str| u32::from_str_radix(s, 16).unwrap();
        let (g, log) = globals_from_dir(dir);
        let (_, each, flog) = player_factions_from_dir(dir);
        let (sc, slog) = script_vars_from_dir(dir);
        assert!(log.iter().chain(&flog).chain(&slog).all(|l| !l.contains("left out")), "{log:?} {flog:?} {slog:?}");
        for l in slog.iter().filter(|l| l.contains("instances read") || l.contains("disagree")) {
            println!("{l}");
        }
        let cw = sc.iter().find(|s| s.form == 0x19E53 && s.script.eq_ignore_ascii_case("cwscript")).expect("CWScript");
        let (mut ng, mut nf, mut nv) = (0, 0, 0);
        for l in fixture.lines().filter(|l| !l.starts_with('#')) {
            let f: Vec<&str> = l.split_whitespace().collect();
            match f[0] {
                "G" => {
                    assert_eq!(g.get(&hex(f[1])), Some(&f[2].parse::<f32>().unwrap()), "{l}");
                    ng += 1;
                }
                "F" => {
                    let m = &each.iter().find(|e| e.0 == f[1]).expect(l).1;
                    assert_eq!(m.get(&hex(f[2])), Some(&f[3].parse::<i32>().unwrap()), "{l}");
                    nf += 1;
                }
                _ => {
                    let got = &cw.vars.iter().find(|v| v.0 == f[3]).unwrap_or_else(|| panic!("{l}")).1;
                    let want = match f[4] {
                        "I" => SavedVar::Int(f[5].parse().unwrap()),
                        "F" => SavedVar::Float(f[5].parse().unwrap()),
                        "B" => SavedVar::Bool(f[5] == "1"),
                        "S" => SavedVar::Str(f.get(5).unwrap_or(&"").to_string()),
                        "N" => SavedVar::NoObject { ty: f[5].into() },
                        _ => SavedVar::Object { ty: f[5].into(), form: hex(f[6]), alias: f[7].parse().unwrap() },
                    };
                    assert_eq!(got, &want, "{l}");
                    nv += 1;
                }
            }
        }
        assert_eq!(g.len(), ng);
        assert_eq!(cw.vars.len(), nv);
        assert_eq!(each.iter().map(|e| e.1.len()).sum::<usize>(), nf);
    }

    /// The real seed saves, when this Mac has them (SK_SEED_SAVES_DIR): Hjaalmarch 1 and Winterhold 2 agreed.
    #[test]
    fn location_keyword_data_from_the_seed_saves() {
        let Ok(dir) = std::env::var("SK_SEED_SAVES_DIR") else { return };
        let (d, log) = location_data_from_dir(Path::new(&dir));
        assert_eq!(d.get(&(0x1676E, 0x2A456)), Some(&1.0), "{log:?}");
        assert_eq!(d.get(&(0x1676B, 0x2A456)), Some(&2.0), "{log:?}");
    }
}
