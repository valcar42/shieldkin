//! (r708) The test runners' cache of world.txt's parse (`Model::load_world`'s line loop). The server's real-data tests load the story
//! about 400 times a proof, and each load parsed the catalogue's 110 MB world.txt as text again: 2.1-2.5 of a story load's 2.4-2.8 CPU
//! seconds on this Mac (r708's phase timing; under the Mac's usual load that is 10-35 s of wall time a load).
//!
//! **Off unless `SK_WORLD_CACHE=<dir>`**: tools/test/run.py sets it for the cargo test runs it makes. The server, the gym and the
//! model gym never set it: a gym server is a brand-new process that reads nothing cached from disk (r684's faster start kept that).
//!
//! The rule: a load sees exactly the data the parse gives, and a miss IS the parse.
//! - What is kept: the line loop's whole outcome (`Model::parse_world_lines`: the `WorldData` it filled, the NS skills and the XE
//!   pairs it collected), for a world that was empty before it (as `runtime::load_files` has it). Everything after the loop (the
//!   indexes, the skills onto the NPCs, the enable parents) runs as before on what is read back.
//! - An entry is used only when its whole key matches: world.txt's path (canonical), size and 128-bit content hash (the file is read
//!   and hashed on every load: a changed file is a new key, whatever its time stamp) and the parser's sources (`WORLD_SOURCES`: any
//!   edit of them is a new key; strtof is in lib.rs). The file carries its payload's length and hash as well. (r721: the key's
//!   SK_FAST_START field went with that switch; strtof has one path.)
//! - Anything else is a miss, parsed as before: no entry, another key, a short, corrupt or unreadable file, a world that was not
//!   empty, a world.txt under `MIN_BYTES` (the tests' small fixtures), a value the format cannot hold exactly (then nothing is
//!   written). Before an entry is written, what it reads back re-encodes to the same bytes.
//! - Safe across threads and processes: an entry is written whole to a temporary file and renamed into place; one writer per key at
//!   a time (a `.writing` marker); the newest `KEEP` entries stay.
//!
//! Why not share the parsed model in the process instead: the model holds `Rc`s (not `Send`; libtest runs each test on a thread of
//! its own), and Papyrus arrays are shared `Rc<RefCell<..>>`s (a property array one test's script changed would be changed in the next
//! test's world too). Each load here builds fresh maps and fresh arrays from bytes nobody writes to. (dialogue.txt, the next biggest
//! text, costs ~0.15 CPU seconds a load in its two parses: not worth a cache.)
use super::model::{CellData, Npc, Ref, Relationship, WorldData};
use super::vm::{Handle, Value, T};
use sk_sim::ai::conditions::{Item, Text, Vendor};
use std::cell::RefCell;
use std::collections::{BTreeMap, BTreeSet};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::rc::Rc;

/// The file layout's own number (the sources' hash covers the code that writes it too).
const FORMAT: u32 = 1;
const MAGIC: &[u8; 4] = b"SKWC";
/// A world.txt smaller than this is parsed as before and not kept: the tests' fixtures are a few KB.
pub const MIN_BYTES: u64 = 4 << 20;
/// Entries kept in the directory, the newest by modification time (a hit refreshes it).
const KEEP: usize = 6;

/// The code the line loop's outcome depends on: the loop and its helpers (model.rs), strtof (lib.rs), the values (vm.rs),
/// this file and sk-sim's conditions (a vendor's FVC lines). An edit of any of them is a new key.
const WORLD_SOURCES: [&[u8]; 5] =
    [include_bytes!("model.rs"), include_bytes!("lib.rs"), include_bytes!("vm.rs"), include_bytes!("worldcache.rs"), include_bytes!("../../sk-sim/src/ai/conditions.rs")];

/// What the line loop gives: the world it filled, the NS lines' skills and the XE lines' (child, parent, opposite) pairs.
pub type Parsed = (WorldData, BTreeMap<u32, [u8; 18]>, Vec<(u32, u32, bool)>);

/// SK_WORLD_CACHE: the cache's directory; unset, empty or `0`: off (every load parses, as before).
pub fn dir() -> Option<PathBuf> {
    // (r708) the test runners' world.txt cache: tools/test/run.py sets it for its cargo runs; the server and the gym never do
    let d = std::env::var("SK_WORLD_CACHE").ok()?;
    (!d.is_empty() && d != "0").then(|| PathBuf::from(d))
}

fn sources_hash(sources: &[&[u8]]) -> u64 {
    let mut h = xxhash_rust::xxh3::Xxh3::new();
    for s in sources {
        h.update(&(s.len() as u64).to_le_bytes());
        h.update(s);
    }
    h.digest()
}

/// What an entry was made from.
#[derive(Clone, Debug, PartialEq)]
pub struct Key {
    pub kind: String,
    pub path: String,
    pub size: u64,
    pub content: u128,
    pub parser: u64,
}

impl Key {
    /// The key of world.txt at `path` whose bytes are `bytes`, for this build's parser.
    pub fn of(path: &str, bytes: &[u8]) -> Key {
        Key::with("world", &WORLD_SOURCES, path, bytes)
    }

    fn with(kind: &str, sources: &[&[u8]], path: &str, bytes: &[u8]) -> Key {
        let path = std::fs::canonicalize(path).map_or_else(|_| path.to_string(), |p| p.to_string_lossy().into_owned());
        Key { kind: kind.into(), path, size: bytes.len() as u64, content: xxhash_rust::xxh3::xxh3_128(bytes), parser: sources_hash(sources) }
    }

    fn bytes(&self) -> Vec<u8> {
        let mut e = Vec::new();
        let Key { kind, path, size, content, parser } = self;
        let _ = (kind.put(&mut e), path.put(&mut e), size.put(&mut e), content.put(&mut e), parser.put(&mut e));
        e
    }

    /// The entry's file in `dir`.
    pub fn file(&self, dir: &Path) -> PathBuf {
        dir.join(format!("{}-{:016x}.skwc", self.kind, xxhash_rust::xxh3::xxh3_64(&self.bytes())))
    }
}

/// Whether `w` holds nothing (`WorldData::default()`): only then is the line loop's outcome a function of the file alone.
pub fn is_empty(w: &WorldData) -> bool {
    if !w.types.is_empty() || !w.refs.is_empty() {
        return false;
    }
    let (mut a, mut b) = (Vec::new(), Vec::new());
    w.put(&mut a).is_some() && WorldData::default().put(&mut b).is_some() && a == b
}

/// The entry for `key` in `dir`, read back: None (a miss) unless the file is there, whole, and made from exactly `key`.
pub fn get(dir: &Path, key: &Key) -> Option<Parsed> {
    get_entry(dir, key)
}

/// Keeps the line loop's outcome for `key` in `dir`. Best effort: nothing is written when the outcome does not read back
/// exactly, when another writer has the key, or on any file error.
pub fn put(dir: &Path, key: &Key, world: &WorldData, ns: &BTreeMap<u32, [u8; 18]>, pairs: &Vec<(u32, u32, bool)>) {
    let mut e = Vec::with_capacity(64 << 20);
    if world.put(&mut e).is_some() && ns.put(&mut e).is_some() && pairs.put(&mut e).is_some() {
        let _ = put_payload::<Parsed>(dir, key, e);
    }
}

/// The entry for `key` in `dir`, decoded as `X`: None unless the file is there, whole, and made from exactly `key`.
fn get_entry<X: Wire>(dir: &Path, key: &Key) -> Option<X> {
    let path = key.file(dir);
    let b = std::fs::read(&path).ok()?;
    let mut r = Rd { b: &b, p: 0 };
    if r.take(4)? != MAGIC || u32::get(&mut r)? != FORMAT {
        return None;
    }
    let n = u32::get(&mut r)? as usize;
    if r.take(n)? != key.bytes().as_slice() {
        return None;
    }
    let (len, hash) = (u64::get(&mut r)?, u64::get(&mut r)?);
    let payload = r.take(b.len() - r.p)?;
    if payload.len() as u64 != len || xxhash_rust::xxh3::xxh3_64(payload) != hash {
        return None;
    }
    let mut p = Rd { b: payload, p: 0 };
    let out = X::get(&mut p)?;
    if p.p != payload.len() {
        return None;
    }
    // (a hit keeps the entry among the newest `KEEP`; best effort)
    let _ = std::fs::File::options().append(true).open(&path).and_then(|f| f.set_modified(std::time::SystemTime::now()));
    Some(out)
}

/// Writes `payload` (an `X`'s bytes) as the entry for `key` in `dir`, only when it reads back as an `X` that encodes to the same bytes.
fn put_payload<X: Wire>(dir: &Path, key: &Key, payload: Vec<u8>) -> Option<()> {
    let mut r = Rd { b: &payload, p: 0 };
    let back = X::get(&mut r)?;
    let mut again = Vec::with_capacity(payload.len());
    back.put(&mut again)?;
    if r.p != payload.len() || again != payload {
        return None;
    }
    drop((back, again));
    std::fs::create_dir_all(dir).ok()?;
    let fin = key.file(dir);
    let marker = fin.with_extension("skwc.writing");
    if std::fs::File::options().write(true).create_new(true).open(&marker).is_err() {
        // another writer has it, unless its marker is older than 10 minutes (a writer that died)
        let age = std::fs::metadata(&marker).and_then(|m| m.modified()).ok().and_then(|t| t.elapsed().ok());
        if age.is_some_and(|a| a.as_secs() < 600) {
            return None;
        }
        let _ = std::fs::remove_file(&marker);
        std::fs::File::options().write(true).create_new(true).open(&marker).ok()?;
    }
    let tmp = fin.with_extension(format!("skwc.{}.tmp", std::process::id()));
    let mut head = Vec::new();
    head.extend_from_slice(MAGIC);
    let kb = key.bytes();
    let _ = (FORMAT.put(&mut head), (kb.len() as u32).put(&mut head));
    head.extend_from_slice(&kb);
    let _ = ((payload.len() as u64).put(&mut head), xxhash_rust::xxh3::xxh3_64(&payload).put(&mut head));
    let written = std::fs::File::create(&tmp).and_then(|mut f| f.write_all(&head).and_then(|_| f.write_all(&payload))).is_ok() && std::fs::rename(&tmp, &fin).is_ok();
    let _ = std::fs::remove_file(&tmp);
    let _ = std::fs::remove_file(&marker);
    if written {
        prune(dir);
    }
    written.then_some(())
}

/// Keeps the newest `KEEP` entries; a temporary file over an hour old (a writer that died) goes too.
fn prune(dir: &Path) {
    let Ok(rd) = std::fs::read_dir(dir) else { return };
    let mut entries: Vec<(std::time::SystemTime, PathBuf)> = Vec::new();
    for e in rd.flatten() {
        let name = e.file_name().to_string_lossy().into_owned();
        let Some(t) = e.metadata().ok().and_then(|m| m.modified().ok()) else { continue };
        if !name.starts_with("world-") {
            continue;
        }
        if name.ends_with(".skwc") {
            entries.push((t, e.path()));
        } else if name.ends_with(".tmp") && t.elapsed().is_ok_and(|a| a.as_secs() > 3600) {
            let _ = std::fs::remove_file(e.path());
        }
    }
    entries.sort_by(|a, b| b.0.cmp(&a.0));
    for (_, p) in entries.into_iter().skip(KEEP) {
        let _ = std::fs::remove_file(p);
    }
}

/// A reader over an entry's bytes: every read is bounds-checked (None past the end).
struct Rd<'a> {
    b: &'a [u8],
    p: usize,
}

impl<'a> Rd<'a> {
    fn take(&mut self, n: usize) -> Option<&'a [u8]> {
        let s = self.b.get(self.p..self.p.checked_add(n)?)?;
        self.p += n;
        Some(s)
    }
    fn arr<const N: usize>(&mut self) -> Option<[u8; N]> {
        self.take(N)?.try_into().ok()
    }
    fn left(&self) -> usize {
        self.b.len() - self.p
    }
}

/// A value's exact bytes (little-endian, counts as u32) and back. `put` is None for a value the format cannot hold exactly.
/// Every struct is written field by field from a destructuring that names every field: a field added to one is a compile error here
/// until it is written and read.
trait Wire: Sized {
    fn put(&self, e: &mut Vec<u8>) -> Option<()>;
    fn get(r: &mut Rd) -> Option<Self>;
}

macro_rules! wire_num {
    ($($t:ty),*) => {$(
        impl Wire for $t {
            fn put(&self, e: &mut Vec<u8>) -> Option<()> {
                e.extend_from_slice(&self.to_le_bytes());
                Some(())
            }
            fn get(r: &mut Rd) -> Option<Self> {
                Some(<$t>::from_le_bytes(r.arr()?))
            }
        }
    )*};
}
wire_num!(u8, u16, u32, i32, u64, u128);

impl Wire for f32 {
    fn put(&self, e: &mut Vec<u8>) -> Option<()> {
        self.to_bits().put(e)
    }
    fn get(r: &mut Rd) -> Option<Self> {
        Some(f32::from_bits(u32::get(r)?))
    }
}

impl Wire for bool {
    fn put(&self, e: &mut Vec<u8>) -> Option<()> {
        (*self as u8).put(e)
    }
    fn get(r: &mut Rd) -> Option<Self> {
        match u8::get(r)? {
            0 => Some(false),
            1 => Some(true),
            _ => None,
        }
    }
}

impl Wire for usize {
    fn put(&self, e: &mut Vec<u8>) -> Option<()> {
        (*self as u64).put(e)
    }
    fn get(r: &mut Rd) -> Option<Self> {
        usize::try_from(u64::get(r)?).ok()
    }
}

fn put_len(n: usize, e: &mut Vec<u8>) -> Option<()> {
    u32::try_from(n).ok()?.put(e)
}

impl Wire for String {
    fn put(&self, e: &mut Vec<u8>) -> Option<()> {
        put_len(self.len(), e)?;
        e.extend_from_slice(self.as_bytes());
        Some(())
    }
    fn get(r: &mut Rd) -> Option<Self> {
        let n = u32::get(r)? as usize;
        std::str::from_utf8(r.take(n)?).ok().map(str::to_string)
    }
}

impl<X: Wire> Wire for Vec<X> {
    fn put(&self, e: &mut Vec<u8>) -> Option<()> {
        put_len(self.len(), e)?;
        self.iter().try_for_each(|x| x.put(e))
    }
    fn get(r: &mut Rd) -> Option<Self> {
        let n = u32::get(r)? as usize;
        let mut v = Vec::with_capacity(n.min(r.left()));
        for _ in 0..n {
            v.push(X::get(r)?);
        }
        Some(v)
    }
}

impl<X: Wire> Wire for Option<X> {
    fn put(&self, e: &mut Vec<u8>) -> Option<()> {
        match self {
            None => 0u8.put(e),
            Some(x) => {
                1u8.put(e)?;
                x.put(e)
            }
        }
    }
    fn get(r: &mut Rd) -> Option<Self> {
        match u8::get(r)? {
            0 => Some(None),
            1 => Some(Some(X::get(r)?)),
            _ => None,
        }
    }
}

impl<X: Wire, const N: usize> Wire for [X; N] {
    fn put(&self, e: &mut Vec<u8>) -> Option<()> {
        self.iter().try_for_each(|x| x.put(e))
    }
    fn get(r: &mut Rd) -> Option<Self> {
        let mut v = Vec::with_capacity(N);
        for _ in 0..N {
            v.push(X::get(r)?);
        }
        v.try_into().ok()
    }
}

impl<A: Wire, B: Wire> Wire for (A, B) {
    fn put(&self, e: &mut Vec<u8>) -> Option<()> {
        self.0.put(e)?;
        self.1.put(e)
    }
    fn get(r: &mut Rd) -> Option<Self> {
        Some((A::get(r)?, B::get(r)?))
    }
}

impl<A: Wire, B: Wire, C: Wire> Wire for (A, B, C) {
    fn put(&self, e: &mut Vec<u8>) -> Option<()> {
        self.0.put(e)?;
        self.1.put(e)?;
        self.2.put(e)
    }
    fn get(r: &mut Rd) -> Option<Self> {
        Some((A::get(r)?, B::get(r)?, C::get(r)?))
    }
}

impl<K: Wire + Ord, V: Wire> Wire for BTreeMap<K, V> {
    fn put(&self, e: &mut Vec<u8>) -> Option<()> {
        put_len(self.len(), e)?;
        self.iter().try_for_each(|(k, v)| {
            k.put(e)?;
            v.put(e)
        })
    }
    fn get(r: &mut Rd) -> Option<Self> {
        // (written in key order: the map is built from the sorted run in one pass)
        Some(Vec::<(K, V)>::get(r)?.into_iter().collect())
    }
}

impl<K: Wire + Ord> Wire for BTreeSet<K> {
    fn put(&self, e: &mut Vec<u8>) -> Option<()> {
        put_len(self.len(), e)?;
        self.iter().try_for_each(|k| k.put(e))
    }
    fn get(r: &mut Rd) -> Option<Self> {
        Some(Vec::<K>::get(r)?.into_iter().collect())
    }
}

impl<X: Wire> Wire for Rc<X> {
    fn put(&self, e: &mut Vec<u8>) -> Option<()> {
        (**self).put(e)
    }
    fn get(r: &mut Rd) -> Option<Self> {
        Some(Rc::new(X::get(r)?))
    }
}

impl Wire for Ref {
    fn put(&self, e: &mut Vec<u8>) -> Option<()> {
        let Ref { base, cell, pos, rot, links } = self;
        base.put(e)?;
        cell.put(e)?;
        pos.put(e)?;
        rot.put(e)?;
        links.put(e)
    }
    fn get(r: &mut Rd) -> Option<Self> {
        Some(Ref { base: Wire::get(r)?, cell: Wire::get(r)?, pos: Wire::get(r)?, rot: Wire::get(r)?, links: Wire::get(r)? })
    }
}

impl Wire for CellData {
    fn put(&self, e: &mut Vec<u8>) -> Option<()> {
        let CellData { location, world, interior, grid, persistent } = self;
        location.put(e)?;
        world.put(e)?;
        interior.put(e)?;
        grid.put(e)?;
        persistent.put(e)
    }
    fn get(r: &mut Rd) -> Option<Self> {
        Some(CellData { location: Wire::get(r)?, world: Wire::get(r)?, interior: Wire::get(r)?, grid: Wire::get(r)?, persistent: Wire::get(r)? })
    }
}

impl Wire for Npc {
    fn put(&self, e: &mut Vec<u8>) -> Option<()> {
        let Npc { level, race, crime_faction, flags, voice, tmpl, tmpl_flags, calc_min, calc_max, ai, skills } = self;
        level.put(e)?;
        race.put(e)?;
        crime_faction.put(e)?;
        flags.put(e)?;
        voice.put(e)?;
        tmpl.put(e)?;
        tmpl_flags.put(e)?;
        calc_min.put(e)?;
        calc_max.put(e)?;
        ai.put(e)?;
        skills.put(e)
    }
    fn get(r: &mut Rd) -> Option<Self> {
        Some(Npc {
            level: Wire::get(r)?,
            race: Wire::get(r)?,
            crime_faction: Wire::get(r)?,
            flags: Wire::get(r)?,
            voice: Wire::get(r)?,
            tmpl: Wire::get(r)?,
            tmpl_flags: Wire::get(r)?,
            calc_min: Wire::get(r)?,
            calc_max: Wire::get(r)?,
            ai: Wire::get(r)?,
            skills: Wire::get(r)?,
        })
    }
}

impl Wire for Relationship {
    fn put(&self, e: &mut Vec<u8>) -> Option<()> {
        let Relationship { a, b, association, rank } = self;
        a.put(e)?;
        b.put(e)?;
        association.put(e)?;
        rank.put(e)
    }
    fn get(r: &mut Rd) -> Option<Self> {
        Some(Relationship { a: Wire::get(r)?, b: Wire::get(r)?, association: Wire::get(r)?, rank: Wire::get(r)? })
    }
}

impl Wire for Handle {
    fn put(&self, e: &mut Vec<u8>) -> Option<()> {
        let Handle { form, alias } = self;
        form.put(e)?;
        alias.put(e)
    }
    fn get(r: &mut Rd) -> Option<Self> {
        Some(Handle { form: Wire::get(r)?, alias: Wire::get(r)? })
    }
}

impl Wire for T {
    fn put(&self, e: &mut Vec<u8>) -> Option<()> {
        let n: u8 = match self {
            T::None => 0,
            T::Int => 1,
            T::Float => 2,
            T::Bool => 3,
            T::Str => 4,
            T::Object => 5,
            T::Array => 6,
        };
        n.put(e)
    }
    fn get(r: &mut Rd) -> Option<Self> {
        Some(match u8::get(r)? {
            0 => T::None,
            1 => T::Int,
            2 => T::Float,
            3 => T::Bool,
            4 => T::Str,
            5 => T::Object,
            6 => T::Array,
            _ => return None,
        })
    }
}

impl Wire for Value {
    fn put(&self, e: &mut Vec<u8>) -> Option<()> {
        let Value { t, i, f, b, s, h, ty, arr } = self;
        t.put(e)?;
        i.put(e)?;
        f.put(e)?;
        b.put(e)?;
        s.put(e)?;
        h.put(e)?;
        ty.put(e)?;
        // (an array is a fresh `Rc` when read back, as each parse makes its own)
        arr.as_ref().map(|a| a.borrow().clone()).put(e)
    }
    fn get(r: &mut Rd) -> Option<Self> {
        Some(Value {
            t: Wire::get(r)?,
            i: Wire::get(r)?,
            f: Wire::get(r)?,
            b: Wire::get(r)?,
            s: Wire::get(r)?,
            h: Wire::get(r)?,
            ty: Wire::get(r)?,
            arr: Option::<Vec<Value>>::get(r)?.map(|v| Rc::new(RefCell::new(v))),
        })
    }
}

impl Wire for Item {
    fn put(&self, e: &mut Vec<u8>) -> Option<()> {
        let Item { op_flags, value_bits, func, p1, p2, run_on, reference, p3, text } = self;
        // the text is written as its string: only when that gives back the very same text (all 64 bytes)
        if Text::new(text.as_str()) != Some(*text) {
            return None;
        }
        op_flags.put(e)?;
        value_bits.put(e)?;
        func.put(e)?;
        p1.put(e)?;
        p2.put(e)?;
        run_on.put(e)?;
        reference.put(e)?;
        p3.put(e)?;
        text.as_str().to_string().put(e)
    }
    fn get(r: &mut Rd) -> Option<Self> {
        Some(Item {
            op_flags: Wire::get(r)?,
            value_bits: Wire::get(r)?,
            func: Wire::get(r)?,
            p1: Wire::get(r)?,
            p2: Wire::get(r)?,
            run_on: Wire::get(r)?,
            reference: Wire::get(r)?,
            p3: Wire::get(r)?,
            text: Text::new(&String::get(r)?)?,
        })
    }
}

impl Wire for Vendor {
    fn put(&self, e: &mut Vec<u8>) -> Option<()> {
        let Vendor { start, end, radius, chest, loc_type, loc_value, conds } = self;
        start.put(e)?;
        end.put(e)?;
        radius.put(e)?;
        chest.put(e)?;
        loc_type.put(e)?;
        loc_value.put(e)?;
        conds.put(e)
    }
    fn get(r: &mut Rd) -> Option<Self> {
        Some(Vendor { start: Wire::get(r)?, end: Wire::get(r)?, radius: Wire::get(r)?, chest: Wire::get(r)?, loc_type: Wire::get(r)?, loc_value: Wire::get(r)?, conds: Wire::get(r)? })
    }
}

impl Wire for WorldData {
    fn put(&self, e: &mut Vec<u8>) -> Option<()> {
        let WorldData {
            types,
            refs,
            cells,
            exterior_cells,
            world_location,
            keywords,
            lists,
            npcs,
            globals,
            parent_location,
            ref_types,
            npc_factions,
            race_flags,
            vendors,
            race_spells,
            relationships,
            associations,
            faction_relations,
            values,
            spells,
            scene_quests,
            owners,
            load_order,
            activate_parents,
            scripts,
            primitives,
            initially_disabled,
            light_flags,
            enable_children,
            enable_parent,
            cell_scripted,
            props,
            info_quests,
            info_fragments,
            package_fragments,
            package_quests,
            fragment_props,
        } = self;
        types.put(e)?;
        refs.put(e)?;
        cells.put(e)?;
        exterior_cells.put(e)?;
        world_location.put(e)?;
        keywords.put(e)?;
        lists.put(e)?;
        npcs.put(e)?;
        globals.put(e)?;
        parent_location.put(e)?;
        ref_types.put(e)?;
        npc_factions.put(e)?;
        race_flags.put(e)?;
        vendors.put(e)?;
        race_spells.put(e)?;
        relationships.put(e)?;
        associations.put(e)?;
        faction_relations.put(e)?;
        values.put(e)?;
        spells.put(e)?;
        scene_quests.put(e)?;
        owners.put(e)?;
        load_order.put(e)?;
        activate_parents.put(e)?;
        scripts.put(e)?;
        primitives.put(e)?;
        initially_disabled.put(e)?;
        light_flags.put(e)?;
        enable_children.put(e)?;
        enable_parent.put(e)?;
        cell_scripted.put(e)?;
        props.put(e)?;
        info_quests.put(e)?;
        info_fragments.put(e)?;
        package_fragments.put(e)?;
        package_quests.put(e)?;
        fragment_props.put(e)
    }
    fn get(r: &mut Rd) -> Option<Self> {
        // (a struct expression's fields are evaluated in the order written: the order `put` wrote them)
        Some(WorldData {
            types: Wire::get(r)?,
            refs: Wire::get(r)?,
            cells: Wire::get(r)?,
            exterior_cells: Wire::get(r)?,
            world_location: Wire::get(r)?,
            keywords: Wire::get(r)?,
            lists: Wire::get(r)?,
            npcs: Wire::get(r)?,
            globals: Wire::get(r)?,
            parent_location: Wire::get(r)?,
            ref_types: Wire::get(r)?,
            npc_factions: Wire::get(r)?,
            race_flags: Wire::get(r)?,
            vendors: Wire::get(r)?,
            race_spells: Wire::get(r)?,
            relationships: Wire::get(r)?,
            associations: Wire::get(r)?,
            faction_relations: Wire::get(r)?,
            values: Wire::get(r)?,
            spells: Wire::get(r)?,
            scene_quests: Wire::get(r)?,
            owners: Wire::get(r)?,
            load_order: Wire::get(r)?,
            activate_parents: Wire::get(r)?,
            scripts: Wire::get(r)?,
            primitives: Wire::get(r)?,
            initially_disabled: Wire::get(r)?,
            light_flags: Wire::get(r)?,
            enable_children: Wire::get(r)?,
            enable_parent: Wire::get(r)?,
            cell_scripted: Wire::get(r)?,
            props: Wire::get(r)?,
            info_quests: Wire::get(r)?,
            info_fragments: Wire::get(r)?,
            package_fragments: Wire::get(r)?,
            package_quests: Wire::get(r)?,
            fragment_props: Wire::get(r)?,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::{lines_of, Model};
    use std::fmt::Write as _;

    /// Every line type world_export.py writes, and some it does not (an unknown tag, an empty line, a short R line, the detection
    /// export's NS words, an FVC before its FV), a latin-1 byte and a CRLF line.
    fn sample_world() -> Vec<u8> {
        let mut t = concat!(
            "T 00000100 LCTN\nT 00000101 LCTN\nL 00000101 00000100\nK 00000100 00000900,00000901\nT 00000200 WRLD\n",
            "C 00000300 00000101 00000200 0\nC 00000302 00000101 00000000 1\nC 00000303 00000101 00000200 0 5 -11 0\nC 00000304 00000000 00000200 0 7 7 1\n",
            "T 00000400 REFR\nR 00000400 00000500 00000300 100 100 0 0 0 0 00000000:00000401\n",
            "T 00000401 REFR\nR 00000401 00000500 00000300 1.5 -2.25 3e2\n",
            "T 00000402 REFR\nR 00000402 00000501 00000303 1 2 3 0.5 0.25 -0 0000ABCD:00000401 00000000:00000400\nRT 00000402 00000600,00000601\n",
            "T 00000403 REFR\nR 00000403 00000501 00000302 -50000 50000 0 0 0 0\nD 00000403\nXA 00000402 00000400\nXE 00000401 00000400 1\nXE 00000403 00000402 0\n",
            "T 00000410 ACHR\nR 00000410 00000700 00000300 10 10 0 0 0 0\nT 00000411 ACHR\nR 00000411 00000701 00000303 20 20 0 0 0 0\n",
            "T 00000700 NPC_\nT 00000701 NPC_\n",
            "NS 00000700 10 11 12 13 14 15 16 17 18 19 20 21 22 23 24 25 26 27 1 2 3\nNS 00000701 lockpicking=40 sneak=12\n",
            "N 00000700 5 00000750 00000000 3 00000800 00000000 0\nN 00000701 -1 00000751 00000960 2048\nNX 00000700 1 50 1 2 3 4\n",
            "NF 00000700 00000960:0,00000961:-1\nRC 00000750 4\nRS 00000750 00000A00,00000A01\nRL 00000700 00000701 4 00000950\n",
            "AT 00000950 1 ParentChild\nFR 00000960 00000961:1,00000962:-2\nT 00000510 MISC\nV 00000510 25\nO 0 Test.esm\nO 2 Third.esp\n",
            "SP 00000700 00000A00\nT 00000B00 SCEN\nSQ 00000B00 00000999\nOW 00000400 00000960\nF 00000850 00000800,00000802\nG 00000C00 3.5\n",
            "FVC 00000961 006a01180000803f3b00000028880d003c0000000000000000000000ffffffff\nFV 00000961 0 24 0 00000000 00000000 -1 00000000\n",
            "FV 00000960 8 20 1000 00000A10 00000A11 2 00000302\nFVC 00000960 0092f8170000803f3b00000028880d00140000000000000000000000ffffffff\n",
            "LG 00000B10 256 255 200 100 2 0\nXP 00000403 10 20 30 1 2.0\nXP 00000402 5 0 0 2 1\nXP 00000401 1 1 1 0 1\n",
            "S 00000400 SomeScript\nS 00000400 OtherScript\nP 00000400 SomeScript Prop1 obj 00000401 -1\n",
            "P 00000400 SomeScript Prop2 objs 00000401:0 00000402:3\nP 00000400 SomeScript Prop3 int -42\nP 00000400 OtherScript Prop4 float 1.25\n",
            "P 00000400 OtherScript Prop5 bool 1\nP 00000401 SomeScript Prop6 str hello%20world  twice\nP 00000401 SomeScript Prop7 what 1\n",
            "ZZ 00000400 an unknown line\n\nT 00000D00 KYWD\r\n",
        )
        .as_bytes()
        .to_vec();
        t.extend_from_slice(b"P 00000401 SomeScript Name str Caf\xe9\n");
        t
    }

    fn scratch(name: &str) -> PathBuf {
        static N: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
        let d = std::env::temp_dir().join(format!("sk_worldcache_{}_{}_{name}", std::process::id(), N.fetch_add(1, std::sync::atomic::Ordering::SeqCst)));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        d
    }

    fn load(path: &Path, cache: Option<(&Path, u64)>) -> Model {
        let mut m = Model::default();
        m.load_world_with(path.to_str().unwrap(), cache).unwrap();
        m
    }

    /// Everything `load_world` leaves in the model: the world (every field), the indexes it builds, the references' states, the
    /// globals and the events. Streamed into a hash (the real world's text would be hundreds of MB).
    fn digest(m: &Model) -> (u128, usize) {
        struct H(xxhash_rust::xxh3::Xxh3, usize);
        impl std::fmt::Write for H {
            fn write_str(&mut self, s: &str) -> std::fmt::Result {
                self.0.update(s.as_bytes());
                self.1 += s.len();
                Ok(())
            }
        }
        let mut h = H(xxhash_rust::xxh3::Xxh3::new(), 0);
        write!(
            h,
            "{:?}|{:?}|{:?}|{:?}|{:?}|{:?}|{:?}|{:?}|{:?}|{:?}|{:?}|{:?}|{:?}|{:?}",
            m.world,
            m.refs,
            m.globals,
            m.placed_by_base,
            m.refs_by_base,
            m.refs_by_ref_type,
            m.npcs_by_faction,
            m.actors,
            m.locations,
            m.ref_types_in_location,
            m.persistent_location,
            m.relationships_of,
            m.voices,
            m.events
        )
        .unwrap();
        (h.0.digest128(), h.1)
    }

    /// `a` with its one `from` replaced by `to` (bytes: the sample holds a latin-1 byte, which a `String` round trip would change)
    fn replaced(a: &[u8], from: &str, to: &str) -> Vec<u8> {
        let i = a.windows(from.len()).position(|w| w == from.as_bytes()).expect("the sample has it");
        [&a[..i], to.as_bytes(), &a[i + from.len()..]].concat()
    }

    fn key_of(path: &Path) -> Key {
        Key::of(path.to_str().unwrap(), &std::fs::read(path).unwrap())
    }

    #[test]
    fn a_cached_load_is_the_parse_field_for_field() {
        let d = scratch("same");
        let (world, cache) = (d.join("world.txt"), d.join("cache"));
        std::fs::write(&world, sample_world()).unwrap();
        let parsed = load(&world, None);
        // the sample fills every part of the world the line loop fills, so nothing passes for being empty on both sides
        let w = &parsed.world;
        let filled = [
            ("types", w.types.len()),
            ("refs", w.refs.len()),
            ("cells", w.cells.len()),
            ("exterior_cells", w.exterior_cells.len()),
            ("keywords", w.keywords.len()),
            ("lists", w.lists.len()),
            ("npcs", w.npcs.len()),
            ("globals", w.globals.len()),
            ("parent_location", w.parent_location.len()),
            ("ref_types", w.ref_types.len()),
            ("npc_factions", w.npc_factions.len()),
            ("race_flags", w.race_flags.len()),
            ("vendors", w.vendors.len()),
            ("race_spells", w.race_spells.len()),
            ("relationships", w.relationships.len()),
            ("associations", w.associations.len()),
            ("faction_relations", w.faction_relations.len()),
            ("values", w.values.len()),
            ("spells", w.spells.len()),
            ("scene_quests", w.scene_quests.len()),
            ("owners", w.owners.len()),
            ("load_order", w.load_order.len()),
            ("activate_parents", w.activate_parents.len()),
            ("scripts", w.scripts.len()),
            ("primitives", w.primitives.len()),
            ("initially_disabled", w.initially_disabled.len()),
            ("light_flags", w.light_flags.len()),
            ("enable_children", w.enable_children.len()),
            ("cell_scripted", w.cell_scripted.len()),
            ("props", w.props.len()),
        ];
        let empty: Vec<&str> = filled.iter().filter(|f| f.1 == 0).map(|f| f.0).collect();
        assert!(empty.is_empty(), "the sample leaves these empty: {empty:?}");
        assert!(w.npcs[&0x700].skills.is_some() && w.vendors[&0x961].conds.len() == 1 && w.vendors[&0x960].conds.len() == 1, "NS skills and both FVC orders");
        assert_eq!(w.props[&0x401]["somescript"]["name"].s, "Caf\u{e9}", "a latin-1 byte is one char");

        let key = key_of(&world);
        assert!(get(&cache, &key).is_none(), "no entry yet");
        let first = load(&world, Some((&cache, 0)));
        assert!(key.file(&cache).exists(), "the miss kept its outcome");
        let entry = get(&cache, &key).expect("the entry reads back");
        let second = load(&world, Some((&cache, 0)));
        assert_eq!(digest(&first), digest(&parsed), "a miss is the parse");
        assert_eq!(digest(&second), digest(&parsed), "a hit is the parse: every field of the world, its indexes and states");

        // and the loop's own outcome, before anything is built on it
        let mut w0 = WorldData::default();
        let (ns0, pairs0) = Model::parse_world_lines(&mut w0, &lines_of(&sample_world()));
        assert_eq!(format!("{:?}", entry), format!("{:?}", (w0, ns0, pairs0)), "the entry is the line loop's outcome");
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn a_changed_world_txt_is_never_served_from_a_stale_entry() {
        let d = scratch("changed");
        let (world, cache) = (d.join("world.txt"), d.join("cache"));
        let a = sample_world();
        std::fs::write(&world, &a).unwrap();
        let when = std::fs::metadata(&world).unwrap().modified().unwrap();
        let old = load(&world, Some((&cache, 0)));
        assert_eq!(old.world.values[&0x510], 25);
        // the same size and the same time stamp, one byte different
        let b = replaced(&a, "V 00000510 25", "V 00000510 26");
        assert_eq!(a.len(), b.len());
        std::fs::write(&world, &b).unwrap();
        std::fs::File::options().append(true).open(&world).unwrap().set_modified(when).unwrap();
        assert_eq!(std::fs::metadata(&world).unwrap().modified().unwrap(), when);
        let new = load(&world, Some((&cache, 0)));
        assert_eq!(new.world.values[&0x510], 26, "the changed file is read, not the entry of the old one");
        assert_eq!(digest(&new), digest(&load(&world, None)), "the changed file loads as its parse");
        assert!(get(&cache, &key_of(&world)).is_some(), "and is kept under its own key");
        // the old file's entry is still there, and is served only for the old bytes
        std::fs::write(&world, &a).unwrap();
        assert_eq!(load(&world, Some((&cache, 0))).world.values[&0x510], 25);
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn a_corrupt_short_or_foreign_entry_is_a_miss() {
        let d = scratch("bad");
        let (world, cache) = (d.join("world.txt"), d.join("cache"));
        std::fs::write(&world, sample_world()).unwrap();
        let parsed = digest(&load(&world, None));
        let key = key_of(&world);
        let _ = load(&world, Some((&cache, 0)));
        let file = key.file(&cache);
        let good = std::fs::read(&file).unwrap();
        // a byte flipped in the payload
        let mut bad = good.clone();
        *bad.last_mut().unwrap() ^= 0x40;
        std::fs::write(&file, &bad).unwrap();
        assert!(get(&cache, &key).is_none(), "a flipped byte: a miss");
        assert_eq!(digest(&load(&world, Some((&cache, 0)))), parsed, "and the load is the parse");
        assert_eq!(std::fs::read(&file).unwrap(), good, "which writes the entry again");
        // a short file
        std::fs::write(&file, &good[..good.len() / 2]).unwrap();
        assert!(get(&cache, &key).is_none(), "a short file: a miss");
        assert_eq!(digest(&load(&world, Some((&cache, 0)))), parsed);
        // another parser, another file: the good bytes under their names are not served (r721: SK_FAST_START's key field went with it)
        for other in [Key { parser: key.parser ^ 1, ..key.clone() }, Key { path: "/elsewhere/world.txt".into(), ..key.clone() }] {
            std::fs::write(other.file(&cache), &good).unwrap();
            assert!(get(&cache, &other).is_none(), "an entry made for another key: {other:?}");
        }
        // a world that was not empty before: parsed (as it was), nothing read
        let mut m = Model::default();
        m.world.globals.insert(0xC01, 1.0);
        m.load_world_with(world.to_str().unwrap(), Some((&cache, 0))).unwrap();
        let mut n = Model::default();
        n.world.globals.insert(0xC01, 1.0);
        n.load_world_with(world.to_str().unwrap(), None).unwrap();
        assert_eq!(digest(&m), digest(&n), "a world with something in it is parsed into");
        // a world.txt under the size floor: parsed, no entry
        let small = d.join("small");
        let _ = load(&world, Some((&small, u64::MAX)));
        assert!(!small.exists(), "nothing kept for a file under the floor");
        // a missing file: the parse's error
        let missing = d.join("none.txt");
        let mut m = Model::default();
        assert_eq!(m.load_world_with(missing.to_str().unwrap(), Some((&cache, 0))), Model::default().load_world_with(missing.to_str().unwrap(), None));
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn the_entries_kept_are_the_newest() {
        let d = scratch("prune");
        let cache = d.join("cache");
        for k in 0..KEEP + 3 {
            let world = d.join(format!("world{k}.txt"));
            std::fs::write(&world, replaced(&sample_world(), "V 00000510 25", &format!("V 00000510 {:02}", 10 + k))).unwrap();
            let _ = load(&world, Some((&cache, 0)));
        }
        let n = std::fs::read_dir(&cache).unwrap().flatten().filter(|e| e.file_name().to_string_lossy().ends_with(".skwc")).count();
        assert_eq!(n, KEEP);
        let newest = d.join(format!("world{}.txt", KEEP + 2));
        assert!(get(&cache, &key_of(&newest)).is_some() && get(&cache, &key_of(&d.join("world0.txt"))).is_none());
        let _ = std::fs::remove_dir_all(&d);
    }

    /// The real catalogue (SK_CATALOG, else ~/.cache/sk-allq/catalog; Bethesda data never ships with the repo): a hit loads exactly
    /// what the parse loads. "not checked" without it (SK_REQUIRE_INPUTS=1: a failure).
    #[test]
    fn the_real_catalogue_loads_the_same_from_the_cache() {
        let dir = std::env::var("SK_CATALOG").map(PathBuf::from).ok().or_else(|| Some(PathBuf::from(std::env::var("HOME").ok()?).join(".cache/sk-allq/catalog")));
        let Some(world) = dir.map(|d| d.join("world.txt")).filter(|p| p.exists()) else {
            assert!(std::env::var("SK_REQUIRE_INPUTS").map_or(true, |v| v.is_empty() || v == "0"), "no catalogue world.txt (SK_CATALOG) and SK_REQUIRE_INPUTS is set");
            println!("not checked: no catalogue world.txt (SK_CATALOG, else ~/.cache/sk-allq/catalog)");
            return;
        };
        let d = scratch("real");
        let cache = d.join("cache");
        let parsed = digest(&load(&world, None));
        let _ = load(&world, Some((&cache, MIN_BYTES)));
        assert!(get(&cache, &key_of(&world)).is_some(), "the real world.txt is kept");
        let hit = digest(&load(&world, Some((&cache, MIN_BYTES))));
        assert_eq!(hit, parsed, "the cached load of {} is its parse", world.display());
        assert!(parsed.1 > 50_000_000, "the digest covered the whole world ({} bytes of text)", parsed.1);
        let _ = std::fs::remove_dir_all(&d);
    }
}
