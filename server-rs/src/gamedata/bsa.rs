//! Bethesda BSA archives (v104 Skyrim LE, v105 Skyrim SE/VR), from the publicly documented format
//! (port of tools/re/bsa.py). Used to pull the compiled Papyrus scripts the server runs.

use super::esm::{cp1252, u32_at};
use std::path::Path;

/// One LZ4 block (sequences of literals + back-references).
fn lz4_block(src: &[u8], out: &mut Vec<u8>, out_len: usize) -> Result<(), String> {
    let start_len = out.len();
    let mut i = 0usize;
    let bad = || "corrupt LZ4 block".to_string();
    while i < src.len() {
        let token = src[i];
        i += 1;
        let mut lit = (token >> 4) as usize;
        if lit == 15 {
            loop {
                let b = *src.get(i).ok_or_else(bad)?;
                i += 1;
                lit += b as usize;
                if b != 255 {
                    break;
                }
            }
        }
        out.extend_from_slice(src.get(i..i + lit).ok_or_else(bad)?);
        i += lit;
        if i >= src.len() || out.len() - start_len >= out_len {
            break;
        }
        let off = (*src.get(i).ok_or_else(bad)? as usize) | ((*src.get(i + 1).ok_or_else(bad)? as usize) << 8);
        i += 2;
        let mut ml = (token & 15) as usize;
        if ml == 15 {
            loop {
                let b = *src.get(i).ok_or_else(bad)?;
                i += 1;
                ml += b as usize;
                if b != 255 {
                    break;
                }
            }
        }
        ml += 4;
        let from = out.len().checked_sub(off).filter(|_| off > 0).ok_or_else(bad)?;
        for k in 0..ml {
            out.push(out[from + k]); // may overlap: byte by byte
        }
    }
    Ok(())
}

/// An LZ4 frame (magic 184D2204), as SSE/VR archives use.
fn lz4_frame(data: &[u8], out_len: usize) -> Result<Vec<u8>, String> {
    if data.len() < 7 || u32_at(data, 0) != 0x184D2204 {
        return Err("not an LZ4 frame".into());
    }
    let flg = data[4];
    let mut i = 6 + if flg & 0x08 != 0 { 8 } else { 0 } + if flg & 0x01 != 0 { 4 } else { 0 } + 1; // content size, dict id, header checksum
    let mut out = Vec::with_capacity(out_len);
    while i + 4 <= data.len() {
        let size = u32_at(data, i) as usize;
        i += 4;
        if size == 0 {
            break;
        }
        let (raw, n) = (size & 0x8000_0000 != 0, size & 0x7FFF_FFFF);
        let block = data.get(i..i + n).ok_or("truncated LZ4 frame")?;
        i += n;
        if raw {
            out.extend_from_slice(block);
        } else {
            let remaining = out_len.saturating_sub(out.len());
            lz4_block(block, &mut out, remaining)?;
        }
        if flg & 0x10 != 0 {
            i += 4; // block checksum
        }
    }
    Ok(out)
}

pub struct Bsa {
    buf: Vec<u8>,
    version: u32,
    flags: u32,
    /// "folder\\name" (lower-case) -> (size field, offset), in archive order
    pub files: Vec<(String, u32, u32)>,
}

impl Bsa {
    pub fn open(path: &Path) -> Result<Bsa, String> {
        let buf = std::fs::read(path).map_err(|e| format!("{}: {e}", path.display()))?;
        if buf.len() < 36 || &buf[..4] != b"BSA\0" {
            return Err(format!("{}: not a BSA", path.display()));
        }
        let (version, off, flags, folders) = (u32_at(&buf, 4), u32_at(&buf, 8) as usize, u32_at(&buf, 12), u32_at(&buf, 16) as usize);
        if version != 104 && version != 105 {
            return Err(format!("{}: unsupported BSA v{version}", path.display()));
        }
        let rec = if version == 105 { 24 } else { 16 };
        let mut p = off;
        let counts: Vec<usize> = (0..folders)
            .map(|_| {
                let c = u32_at(&buf, p + 8) as usize;
                p += rec;
                c
            })
            .collect();
        let mut entries = Vec::new();
        for count in counts {
            let mut folder = String::new();
            if flags & 1 != 0 {
                let n = buf[p] as usize;
                folder = cp1252(&buf[p + 1..p + n])?;
                p += 1 + n;
            }
            for _ in 0..count {
                entries.push((folder.clone(), u32_at(&buf, p + 8), u32_at(&buf, p + 12)));
                p += 16;
            }
        }
        let mut names = Vec::new();
        if flags & 2 != 0 {
            for _ in 0..entries.len() {
                let e = p + buf[p..].iter().position(|&b| b == 0).ok_or("unterminated file name")?;
                names.push(cp1252(&buf[p..e])?);
                p = e + 1;
            }
        }
        let files = entries
            .into_iter()
            .enumerate()
            .map(|(i, (folder, size, offset))| (format!("{folder}\\{}", names.get(i).map_or("", |s| s.as_str())).to_lowercase(), size, offset))
            .collect();
        Ok(Bsa { buf, version, flags, files })
    }

    pub fn read(&self, size: u32, offset: u32) -> Result<Vec<u8>, String> {
        let compressed = (self.flags & 4 != 0) ^ (size & 0x4000_0000 != 0);
        let n = (size & 0x3FFF_FFFF) as usize;
        let mut data = self.buf.get(offset as usize..offset as usize + n).ok_or("file outside the archive")?;
        if self.flags & 0x100 != 0 {
            data = &data[1 + data[0] as usize..]; // embedded file name
        }
        if !compressed {
            return Ok(data.to_vec());
        }
        let out_len = u32_at(data, 0) as usize;
        let body = &data[4..];
        if self.version == 104 {
            miniz_oxide::inflate::decompress_to_vec_zlib(body).map_err(|e| format!("{e:?}"))
        } else {
            lz4_frame(body, out_len)
        }
    }

    /// The archive's files whose name ends with `suffix` (e.g. ".pex"), with their contents.
    pub fn files_with_suffix(&self, suffix: &str) -> impl Iterator<Item = (&str, Result<Vec<u8>, String>)> + '_ {
        let suffix = suffix.to_lowercase();
        self.files.iter().filter(move |(n, _, _)| n.ends_with(&suffix)).map(|(n, s, o)| (n.as_str(), self.read(*s, *o)))
    }
}
