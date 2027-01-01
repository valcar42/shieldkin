//! Bethesda plugin files (.esm/.esp, TES5 format), from the publicly documented format: records,
//! groups, subrecords, compressed records, load-order form ids, script attachments (VMAD) and
//! conditions (CTDA). A port of tools/re/quest_catalog.py's reader; the outputs are checked byte for
//! byte against the Python reference.

use super::pyfmt;
use std::collections::HashMap;
use std::hash::Hash;
use std::path::Path;

/// A map that iterates in first-insertion order and keeps that position when a key is overwritten
/// (Python dict semantics: a later plugin overriding a form keeps the form where it first appeared).
pub struct OMap<K, V> {
    index: HashMap<K, usize>,
    items: Vec<(K, V)>,
}

impl<K: Hash + Eq + Clone, V> OMap<K, V> {
    pub fn new() -> Self {
        OMap { index: HashMap::new(), items: Vec::new() }
    }
    pub fn insert(&mut self, k: K, v: V) {
        match self.index.get(&k) {
            Some(&i) => self.items[i].1 = v,
            None => {
                self.index.insert(k.clone(), self.items.len());
                self.items.push((k, v));
            }
        }
    }
    pub fn entry_or(&mut self, k: K, default: impl FnOnce() -> V) -> &mut V {
        let i = match self.index.get(&k) {
            Some(&i) => i,
            None => {
                self.index.insert(k.clone(), self.items.len());
                self.items.push((k, default()));
                self.items.len() - 1
            }
        };
        &mut self.items[i].1
    }
    pub fn iter(&self) -> impl Iterator<Item = &(K, V)> {
        self.items.iter()
    }
    pub fn values(&self) -> impl Iterator<Item = &V> {
        self.items.iter().map(|(_, v)| v)
    }
    pub fn into_items(self) -> Vec<(K, V)> {
        self.items
    }
    pub fn len(&self) -> usize {
        self.items.len()
    }
    pub fn is_empty(&self) -> bool {
        self.items.is_empty()
    }
}

impl<K: Hash + Eq + Clone, V> Default for OMap<K, V> {
    fn default() -> Self {
        Self::new()
    }
}

pub fn u16_at(d: &[u8], o: usize) -> u16 {
    u16::from_le_bytes([d[o], d[o + 1]])
}
pub fn i16_at(d: &[u8], o: usize) -> i16 {
    i16::from_le_bytes([d[o], d[o + 1]])
}
pub fn u32_at(d: &[u8], o: usize) -> u32 {
    u32::from_le_bytes(d[o..o + 4].try_into().unwrap())
}
pub fn i32_at(d: &[u8], o: usize) -> i32 {
    i32::from_le_bytes(d[o..o + 4].try_into().unwrap())
}
pub fn f32_at(d: &[u8], o: usize) -> f32 {
    f32::from_le_bytes(d[o..o + 4].try_into().unwrap())
}

/// Bytes -> text the way Python's `decode("latin1")` does (every byte is a character).
pub fn latin1(d: &[u8]) -> String {
    d.iter().map(|&b| b as char).collect()
}

/// `bytes.rstrip(b"\0").decode("latin1")`.
pub fn zstring(d: &[u8]) -> String {
    let end = d.iter().rposition(|&b| b != 0).map_or(0, |p| p + 1);
    latin1(&d[..end])
}

/// Python's strict `decode("cp1252")`: Err for the five bytes cp1252 leaves undefined.
pub fn cp1252(d: &[u8]) -> Result<String, String> {
    const HIGH: [u32; 32] = [
        0x20AC, 0, 0x201A, 0x0192, 0x201E, 0x2026, 0x2020, 0x2021, 0x02C6, 0x2030, 0x0160, 0x2039, 0x0152, 0, 0x017D, 0, 0, 0x2018, 0x2019,
        0x201C, 0x201D, 0x2022, 0x2013, 0x2014, 0x02DC, 0x2122, 0x0161, 0x203A, 0x0153, 0, 0x017E, 0x0178,
    ];
    d.iter()
        .map(|&b| match b {
            0x80..=0x9F => match HIGH[(b - 0x80) as usize] {
                0 => Err(format!("'charmap' codec can't decode byte 0x{b:02x}")),
                c => Ok(char::from_u32(c).unwrap()),
            },
            _ => Ok(b as char),
        })
        .collect()
}

/// Subrecords of a record's data, honouring XXXX (a 32-bit size for the next subrecord).
pub fn subrecords(data: &[u8]) -> Vec<([u8; 4], &[u8])> {
    let mut out = Vec::new();
    let (mut p, mut big) = (0usize, None::<usize>);
    while p + 6 <= data.len() {
        let st: [u8; 4] = data[p..p + 4].try_into().unwrap();
        let mut sl = u16_at(data, p + 4) as usize;
        if &st == b"XXXX" {
            big = Some(u32_at(data, p + 6) as usize);
            p += 6 + sl;
            continue;
        }
        if let Some(b) = big.take() {
            sl = b;
        }
        let end = (p + 6 + sl).min(data.len());
        out.push((st, &data[p + 6..end]));
        p += 6 + sl;
    }
    out
}

/// A record handed to a walk: its type, flags, file-local form id and (decompressed) data, plus the
/// cell and worldspace of the group it sits in (runtime ids, 0 if none).
pub struct Record<'a> {
    pub typ: [u8; 4],
    pub flags: u32,
    pub fid: u32,
    pub data: std::borrow::Cow<'a, [u8]>,
    pub cell: u32,
    pub world: u32,
}

pub struct Plugin {
    pub name: String,
    buf: Vec<u8>,
    masters: Vec<String>,
    records_off: usize,
    order: Vec<String>,
}

impl Plugin {
    pub fn open(path: &Path, order: &[String]) -> std::io::Result<Plugin> {
        let buf = std::fs::read(path)?;
        let hsize = u32_at(&buf, 4) as usize;
        let (mut masters, mut p, end) = (Vec::new(), 24usize, 24 + hsize);
        while p < end {
            let sl = u16_at(&buf, p + 4) as usize;
            if &buf[p..p + 4] == b"MAST" {
                masters.push(zstring(&buf[p + 6..p + 6 + sl]));
            }
            p += 6 + sl;
        }
        let name = path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
        Ok(Plugin { name, buf, masters, records_off: end, order: order.to_vec() })
    }

    /// File-local form id -> runtime id (the high byte indexes this plugin's master list).
    pub fn runtime_id(&self, fid: u32) -> u32 {
        let idx = (fid >> 24) as usize;
        let owner = self.masters.get(idx).unwrap_or(&self.name);
        match self.order.iter().position(|o| o == owner) {
            Some(pos) => ((pos as u32) << 24) | (fid & 0xFFFFFF),
            None => fid,
        }
    }

    /// A condition parameter: a form id is mapped like runtime_id; a plain number (whose high byte
    /// isn't one of this plugin's master indices, e.g. -1) is left alone.
    pub fn runtime_param(&self, v: u32) -> u32 {
        if (v >> 24) as usize <= self.masters.len() {
            self.runtime_id(v)
        } else {
            v
        }
    }

    /// Visits every record (depth first, file order); compressed records are inflated.
    pub fn walk(&self, f: &mut dyn FnMut(Record)) -> Result<(), String> {
        self.walk_range(self.records_off, self.buf.len(), 0, 0, f)
    }

    fn walk_range(&self, mut off: usize, end: usize, cell: u32, world: u32, f: &mut dyn FnMut(Record)) -> Result<(), String> {
        let b = &self.buf;
        while off < end {
            let typ: [u8; 4] = b[off..off + 4].try_into().unwrap();
            let size = u32_at(b, off + 4) as usize;
            if &typ == b"GRUP" {
                let (label, gtype) = (u32_at(b, off + 8), i32_at(b, off + 12));
                let (mut c, mut w) = (cell, world);
                if matches!(gtype, 6 | 8 | 9 | 10) {
                    c = self.runtime_id(label); // cell children: the label is the cell
                } else if gtype == 1 {
                    w = self.runtime_id(label); // world children: the label is the worldspace
                }
                self.walk_range(off + 24, off + size, c, w, f)?;
                off += size;
                continue;
            }
            let (flags, fid) = (u32_at(b, off + 8), u32_at(b, off + 12));
            let raw = &b[off + 24..off + 24 + size];
            let data = if flags & 0x40000 != 0 {
                std::borrow::Cow::Owned(
                    miniz_oxide::inflate::decompress_to_vec_zlib(&raw[4..]).map_err(|e| format!("{}: record {fid:08X}: {e:?}", self.name))?,
                )
            } else {
                std::borrow::Cow::Borrowed(raw)
            };
            f(Record { typ, flags, fid, data, cell, world });
            off += 24 + size;
        }
        Ok(())
    }
}

/// Little-endian reader for VMAD; every read fails cleanly on a short buffer.
pub struct VReader<'a> {
    b: &'a [u8],
    pub p: usize,
}

impl<'a> VReader<'a> {
    pub fn new(b: &'a [u8]) -> Self {
        VReader { b, p: 0 }
    }
    fn take(&mut self, n: usize) -> Result<&'a [u8], String> {
        if self.p + n > self.b.len() {
            return Err("unpack requires a buffer of more bytes".into());
        }
        let s = &self.b[self.p..self.p + n];
        self.p += n;
        Ok(s)
    }
    pub fn u8(&mut self) -> Result<u8, String> {
        Ok(self.take(1)?[0])
    }
    pub fn i8(&mut self) -> Result<i8, String> {
        Ok(self.take(1)?[0] as i8)
    }
    pub fn u16(&mut self) -> Result<u16, String> {
        Ok(u16_at(self.take(2)?, 0))
    }
    pub fn i16(&mut self) -> Result<i16, String> {
        Ok(i16_at(self.take(2)?, 0))
    }
    pub fn u32(&mut self) -> Result<u32, String> {
        Ok(u32_at(self.take(4)?, 0))
    }
    pub fn i32(&mut self) -> Result<i32, String> {
        Ok(i32_at(self.take(4)?, 0))
    }
    pub fn f32(&mut self) -> Result<f32, String> {
        Ok(f32_at(self.take(4)?, 0))
    }
    /// A u16-length string. (Python slices past the end silently, then fails on the next fixed read;
    /// a short string here is taken as what's left.)
    pub fn wstr(&mut self) -> Result<String, String> {
        let n = self.u16()? as usize;
        let end = (self.p + n).min(self.b.len());
        let s = cp1252(&self.b[self.p..end])?;
        self.p += n;
        Ok(s)
    }
    pub fn at_end(&self) -> bool {
        self.p >= self.b.len()
    }
}

/// A script property value, as the plugin stores it.
pub enum PropValue {
    Obj(Option<u32>, i16), // (runtime form, alias)
    Str(String),
    Int(i32),
    Float(f32),
    Bool(bool),
    Objs(Vec<(Option<u32>, i16)>),
    Unsupported(u8),
}

pub struct Script {
    pub name: String,
    pub props: Vec<(String, PropValue)>,
}

fn vmad_object(r: &mut VReader, pl: &Plugin, fmt: i16) -> Result<(Option<u32>, i16), String> {
    let (fid, alias) = if fmt == 1 {
        let (f, a, _) = (r.u32()?, r.i16()?, r.u16()?);
        (f, a)
    } else {
        let (_, a, f) = (r.u16()?, r.i16()?, r.u32()?);
        (f, a)
    };
    Ok(((fid != 0).then(|| pl.runtime_id(fid)), alias))
}

pub fn vmad_scripts(r: &mut VReader, pl: &Plugin, version: i16, fmt: i16) -> Result<Vec<Script>, String> {
    let mut scripts = Vec::new();
    for _ in 0..r.u16()? {
        let mut sc = Script { name: r.wstr()?, props: Vec::new() };
        if version >= 4 {
            r.u8()?;
        }
        for _ in 0..r.u16()? {
            let (name, t) = (r.wstr()?, r.u8()?);
            if version >= 4 {
                r.u8()?;
            }
            let v = match t {
                1 => {
                    let (f, a) = vmad_object(r, pl, fmt)?;
                    PropValue::Obj(f, a)
                }
                2 => PropValue::Str(r.wstr()?),
                3 => PropValue::Int(r.i32()?),
                4 => PropValue::Float(r.f32()?),
                5 => PropValue::Bool(r.u8()? != 0),
                11 => PropValue::Objs((0..r.u32()?).map(|_| vmad_object(r, pl, fmt)).collect::<Result<_, _>>()?),
                12 => {
                    for _ in 0..r.u32()? {
                        r.wstr()?;
                    }
                    PropValue::Unsupported(12)
                }
                13 | 14 => {
                    for _ in 0..r.u32()? {
                        r.u32()?;
                    }
                    PropValue::Unsupported(t)
                }
                15 => {
                    for _ in 0..r.u32()? {
                        r.u8()?;
                    }
                    PropValue::Unsupported(15)
                }
                _ => return Err(format!("VMAD property type {t}")),
            };
            // (a repeated name replaces the earlier value in place, like a Python dict)
            match sc.props.iter_mut().find(|(n, _)| *n == name) {
                Some(slot) => slot.1 = v,
                None => sc.props.push((name, v)),
            }
        }
        scripts.push(sc);
    }
    Ok(scripts)
}

/// A property value in the bindings' text syntax (tools/re/quest_catalog.py bind_value).
pub fn bind_value(v: &PropValue) -> String {
    let form = |f: &Option<u32>| f.map_or("0".to_string(), |f| format!("{f:08X}"));
    match v {
        PropValue::Obj(f, a) => format!("obj {} {a}", form(f)),
        PropValue::Str(s) => format!("str {}", s.replace('%', "%25").replace(' ', "%20").replace('\n', "%0A")),
        PropValue::Int(i) => format!("int {i}"),
        PropValue::Float(x) => format!("float {}", pyfmt::repr(*x as f64)),
        PropValue::Bool(b) => format!("bool {}", *b as u8),
        PropValue::Objs(v) => format!("objs {}", v.iter().map(|(f, a)| format!("{}:{a}", form(f))).collect::<Vec<_>>().join(" ")),
        PropValue::Unsupported(t) => format!("unsupported {t}"),
    }
}

/// One condition (CTDA) in the bindings' text form: func op or aliases value p1 p2 run_on ref p3.
pub fn ctda_fields(pl: &Plugin, d: &[u8]) -> String {
    let opflags = d[0];
    let func = u16_at(d, 8);
    let use_global = opflags & 0x04 != 0;
    let aliases = opflags & 0x02 != 0;
    let value = if use_global { format!("G:{:08X}", pl.runtime_id(u32_at(d, 4))) } else { pyfmt::g(f32_at(d, 4) as f64) };
    let (p1, p2, run_on, rf, p3) = (u32_at(d, 12), u32_at(d, 16), u32_at(d, 20), u32_at(d, 24), i32_at(d, 28));
    let p1 = if aliases { p1 } else { pl.runtime_param(p1) };
    let rf = if rf != 0 && run_on == 2 { format!("{:08X}", pl.runtime_id(rf)) } else { "0".into() };
    format!("{func} {} {} {} {value} {p1:08X} {:08X} {run_on} {rf} {p3}", opflags >> 5, opflags & 1, aliases as u8, pl.runtime_param(p2))
}
