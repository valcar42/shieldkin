//! Bethesda BSA archives (v104 Skyrim LE, v105 Skyrim SE/VR), read from the player's own Data folder (tools/re/bsa.py is the reference). Files are read by
//! seeking, never loaded whole: the mesh archives are gigabytes. The directory (folder and file records, names) is read once at open.
use std::collections::BTreeMap;
use std::fs::File;
use std::io::{BufReader, Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};
use std::sync::Mutex;

pub struct Bsa {
    path: PathBuf,
    version: u32,
    flags: u32,
    /// lower-case `folder\name` -> (size field, offset)
    files: BTreeMap<String, (u32, u32)>,
    file: Mutex<File>,
}

#[derive(Debug)]
pub struct BsaError(pub String);

fn u32le(b: &[u8], o: usize) -> u32 {
    u32::from_le_bytes([b[o], b[o + 1], b[o + 2], b[o + 3]])
}

impl Bsa {
    pub fn open(path: &Path) -> Result<Bsa, BsaError> {
        let e = |m: String| BsaError(format!("{}: {m}", path.display()));
        let f = File::open(path).map_err(|x| e(x.to_string()))?;
        let mut r = BufReader::with_capacity(1 << 20, f.try_clone().map_err(|x| e(x.to_string()))?);
        let mut h = [0u8; 36];
        r.read_exact(&mut h).map_err(|x| e(x.to_string()))?;
        if &h[0..4] != b"BSA\0" {
            return Err(e("not a BSA".into()));
        }
        let (version, off, flags, folders, nfiles) = (u32le(&h, 4), u32le(&h, 8), u32le(&h, 12), u32le(&h, 16), u32le(&h, 20));
        if version != 104 && version != 105 {
            return Err(e(format!("unsupported BSA version {version}")));
        }
        let rec = if version == 105 { 24 } else { 16 };
        r.seek(SeekFrom::Start(off as u64)).map_err(|x| e(x.to_string()))?;
        let mut counts = Vec::with_capacity(folders as usize);
        let mut buf = vec![0u8; rec];
        for _ in 0..folders {
            r.read_exact(&mut buf).map_err(|x| e(x.to_string()))?;
            counts.push(u32le(&buf, 8));
        }
        let mut entries: Vec<(String, u32, u32)> = Vec::with_capacity(nfiles as usize);
        for count in counts {
            let mut name = String::new();
            if flags & 1 != 0 {
                let mut n = [0u8; 1];
                r.read_exact(&mut n).map_err(|x| e(x.to_string()))?;
                let mut s = vec![0u8; n[0] as usize];
                r.read_exact(&mut s).map_err(|x| e(x.to_string()))?;
                name = String::from_utf8_lossy(&s).trim_end_matches('\0').to_string();
            }
            for _ in 0..count {
                let mut b = [0u8; 16];
                r.read_exact(&mut b).map_err(|x| e(x.to_string()))?;
                entries.push((name.clone(), u32le(&b, 8), u32le(&b, 12)));
            }
        }
        let mut files = BTreeMap::new();
        if flags & 2 != 0 {
            for (folder, size, offset) in entries {
                let mut s = Vec::new();
                loop {
                    let mut c = [0u8; 1];
                    r.read_exact(&mut c).map_err(|x| e(x.to_string()))?;
                    if c[0] == 0 {
                        break;
                    }
                    s.push(c[0]);
                }
                let name = String::from_utf8_lossy(&s).to_string();
                files.insert(format!("{folder}\\{name}").to_lowercase(), (size, offset));
            }
        }
        Ok(Bsa { path: path.to_path_buf(), version, flags, files, file: Mutex::new(f) })
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    pub fn len(&self) -> usize {
        self.files.len()
    }

    pub fn contains(&self, key: &str) -> bool {
        self.files.contains_key(&key.to_lowercase())
    }

    pub fn keys(&self) -> impl Iterator<Item = &String> {
        self.files.keys()
    }

    /// The file's bytes (decompressed); `key` is `folder\name`, any case.
    pub fn read(&self, key: &str) -> Option<Vec<u8>> {
        let &(size, offset) = self.files.get(&key.to_lowercase())?;
        let compressed = (self.flags & 4 != 0) ^ (size & 0x4000_0000 != 0);
        let n = (size & 0x3FFF_FFFF) as usize;
        let mut data = vec![0u8; n];
        {
            let mut f = self.file.lock().unwrap();
            f.seek(SeekFrom::Start(offset as u64)).ok()?;
            f.read_exact(&mut data).ok()?;
        }
        if self.flags & 0x100 != 0 && !data.is_empty() {
            let skip = 1 + data[0] as usize;
            data.drain(..skip.min(data.len()));
        }
        if !compressed {
            return Some(data);
        }
        if data.len() < 4 {
            return None;
        }
        let out_len = u32le(&data, 0) as usize;
        let body = &data[4..];
        if self.version == 104 {
            miniz_oxide::inflate::decompress_to_vec_zlib(body).ok()
        } else {
            lz4_frame(body, out_len)
        }
    }
}

/// One LZ4 block (sequences of literals and back-references).
pub fn lz4_block(src: &[u8], out_len: usize, out: &mut Vec<u8>) -> Option<()> {
    let target = out.len() + out_len;
    let mut i = 0;
    while i < src.len() {
        let token = src[i];
        i += 1;
        let mut lit = (token >> 4) as usize;
        if lit == 15 {
            loop {
                let b = *src.get(i)?;
                i += 1;
                lit += b as usize;
                if b != 255 {
                    break;
                }
            }
        }
        out.extend_from_slice(src.get(i..i + lit)?);
        i += lit;
        if i >= src.len() || out.len() >= target {
            break;
        }
        let off = *src.get(i)? as usize | (*src.get(i + 1)? as usize) << 8;
        i += 2;
        let mut ml = (token & 15) as usize;
        if ml == 15 {
            loop {
                let b = *src.get(i)?;
                i += 1;
                ml += b as usize;
                if b != 255 {
                    break;
                }
            }
        }
        ml += 4;
        let start = out.len().checked_sub(off)?;
        for k in 0..ml {
            let b = out[start + k];
            out.push(b);
        }
    }
    Some(())
}

/// An LZ4 frame (magic 184D2204), as the SE/VR archives use.
pub fn lz4_frame(data: &[u8], out_len: usize) -> Option<Vec<u8>> {
    if data.len() < 7 || u32le(data, 0) != 0x184D_2204 {
        return None;
    }
    let flg = data[4];
    let mut i = 6 + if flg & 0x08 != 0 { 8 } else { 0 } + if flg & 0x01 != 0 { 4 } else { 0 } + 1;
    let mut out = Vec::with_capacity(out_len);
    while i + 4 <= data.len() {
        let size = u32le(data, i);
        i += 4;
        if size == 0 {
            break;
        }
        let (raw, n) = (size & 0x8000_0000 != 0, (size & 0x7FFF_FFFF) as usize);
        let block = data.get(i..i + n)?;
        i += n;
        if raw {
            out.extend_from_slice(block);
        } else {
            lz4_block(block, out_len.saturating_sub(out.len()), &mut out)?;
        }
        if flg & 0x10 != 0 {
            i += 4;
        }
    }
    Some(out)
}

/// The game's archives in the order a path is resolved (loose files in `Data/` first, then these), as the extract stage of tools/nav/geometry.py searches them.
pub struct Archives {
    data: PathBuf,
    archives: Vec<Bsa>,
}

const FIRST: [&str; 4] = ["Skyrim_VR - Main.bsa", "Skyrim - Patch.bsa", "Skyrim - Meshes1.bsa", "Skyrim - Meshes0.bsa"];

impl Archives {
    pub fn open(data: &Path) -> Archives {
        let mut names: Vec<String> = FIRST.iter().filter(|a| data.join(a).exists()).map(|s| s.to_string()).collect();
        let mut rest: Vec<String> = std::fs::read_dir(data)
            .map(|d| d.filter_map(|e| e.ok()?.file_name().to_str().map(String::from)).filter(|n| n.to_lowercase().ends_with(".bsa") && !names.contains(n)).collect())
            .unwrap_or_default();
        rest.sort();
        names.extend(rest);
        let archives = names.iter().filter_map(|n| Bsa::open(&data.join(n)).ok()).collect();
        Archives { data: data.to_path_buf(), archives }
    }

    /// `path` as the game names it (`meshes\architecture\x.nif`, any case or slash): the loose file, else the first archive that has it.
    pub fn read(&self, path: &str) -> Option<Vec<u8>> {
        let key = path.to_lowercase().replace('/', "\\");
        let loose = self.data.join(key.replace('\\', "/"));
        if let Ok(b) = std::fs::read(&loose) {
            return Some(b);
        }
        // (the Data folder may be case-sensitive: try the on-disk spelling of each component)
        self.archives.iter().find(|a| a.contains(&key)).and_then(|a| a.read(&key))
    }

    pub fn archive_count(&self) -> usize {
        self.archives.len()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_lz4_block_with_an_overlapping_copy() {
        // literal "ab", then a match of offset 2 length 6 (overlapping), then a last literal "c"
        let src = [0x22, b'a', b'b', 2, 0, 0x10, b'c'];
        let mut out = Vec::new();
        lz4_block(&src, 9, &mut out).unwrap();
        assert_eq!(out, b"ababababc");
    }

    #[test]
    fn an_lz4_frame_round_trips_a_stored_block() {
        let payload = b"stored";
        let mut f = vec![0x04, 0x22, 0x4D, 0x18, 0x60, 0x40, 0x00];
        f.extend_from_slice(&(payload.len() as u32 | 0x8000_0000).to_le_bytes());
        f.extend_from_slice(payload);
        f.extend_from_slice(&0u32.to_le_bytes());
        assert_eq!(lz4_frame(&f, 6).unwrap(), payload);
    }
}
