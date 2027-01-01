//! The realm journal (docs/design/realm.md "Persistence"): an append-only, hash-chained text file that is the realm's
//! database for R0/R1. Accounts, characters and every gold movement are lines in it; replaying it rebuilds the realm.
//!
//! - **One line is one record and one atomic change.** `<seq> <kind> <field>... h=<chain>`: `seq` counts from 1 with no
//!   gaps; fields are `key=value` with values escaped (no spaces or newlines); `chain` is the first 16 hex digits of
//!   SHA-256(previous chain + the line before ` h=`), so an edited, removed or reordered line breaks the chain.
//! - **Durable before it is true.** `append` writes the line and fsyncs it (`sync_data`) before returning; callers change
//!   their in-memory state and answer the game only after that. A reply therefore always means "on disk".
//! - **A torn last line is dropped** (a crash mid-write: the line has no newline): nothing was
//!   answered for it, so the game retries and the change happens once. The file is truncated back to the last good line.
//! - **Damage anywhere else fails closed**: the realm doesn't start (an operator restores a backup) rather than serve a
//!   history that has been altered.
//! - **A failed write poisons the journal**: every later append is refused until a restart (which drops the torn tail),
//!   so a half-written line can never be followed by a good one.

use super::sha256::{hex, sha256};
use std::fs::{File, OpenOptions};
use std::io::{self, Write};
use std::path::{Path, PathBuf};

/// The chain value before the first line.
const GENESIS: &str = "0000000000000000";

#[derive(Debug, Clone, PartialEq)]
pub struct Record {
    pub seq: u64,
    pub kind: String,
    pub fields: Vec<(String, String)>, // decoded values
}

impl Record {
    pub fn get(&self, key: &str) -> Option<&str> {
        self.fields.iter().find(|(k, _)| k == key).map(|(_, v)| v.as_str())
    }
    pub fn num(&self, key: &str) -> Option<i64> {
        self.get(key)?.parse().ok()
    }
}

#[derive(Debug)]
pub struct OpenReport {
    pub records: Vec<Record>,
    /// Bytes of a torn final line that were dropped (0 = the file was clean).
    pub torn_bytes: usize,
}

pub struct Journal {
    path: Option<PathBuf>,
    file: Option<File>,
    next_seq: u64,
    chain: String,
    poisoned: bool,
    /// Tests: the next append writes only this many bytes of its line and then fails (a crash or a full disk mid-write).
    #[cfg(test)]
    pub fail_after: Option<usize>,
}

pub fn enc(s: &str) -> String {
    let mut o = String::new();
    for b in s.bytes() {
        if b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.' | b':' | b'/' | b',') {
            o.push(b as char);
        } else {
            o.push_str(&format!("%{b:02X}"));
        }
    }
    if o.is_empty() {
        o.push('%');
    }
    o
}

pub fn dec(s: &str) -> String {
    if s == "%" {
        return String::new();
    }
    let b = s.as_bytes();
    let mut out = Vec::new();
    let mut i = 0;
    while i < b.len() {
        if b[i] == b'%' && i + 3 <= b.len() {
            if let Some(v) = std::str::from_utf8(&b[i + 1..i + 3]).ok().and_then(|h| u8::from_str_radix(h, 16).ok()) {
                out.push(v);
                i += 3;
                continue;
            }
        }
        out.push(b[i]);
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

fn link(prev: &str, body: &str) -> String {
    let mut m = prev.as_bytes().to_vec();
    m.push(b'|');
    m.extend(body.as_bytes());
    hex(&sha256(&m))[..16].to_string()
}

/// Parses one line; `Err` says why it is not a good line after `prev`/`expect_seq`.
fn parse(line: &str, prev: &str, expect_seq: u64) -> Result<(Record, String), String> {
    let (body, h) = line.rsplit_once(" h=").ok_or("no chain")?;
    let want = link(prev, body);
    if h != want {
        return Err(format!("chain {h} != {want}"));
    }
    let mut t = body.split(' ');
    let seq: u64 = t.next().and_then(|s| s.parse().ok()).ok_or("no sequence number")?;
    if seq != expect_seq {
        return Err(format!("sequence {seq}, expected {expect_seq}"));
    }
    let kind = t.next().filter(|k| !k.is_empty()).ok_or("no kind")?.to_string();
    let mut fields = Vec::new();
    for f in t {
        let (k, v) = f.split_once('=').ok_or_else(|| format!("field '{f}' has no '='"))?;
        fields.push((k.to_string(), dec(v)));
    }
    Ok((Record { seq, kind, fields }, want))
}

impl Journal {
    /// A journal that keeps nothing on disk (tests, and a realm run without a directory).
    pub fn memory() -> Journal {
        Journal {
            path: None,
            file: None,
            next_seq: 1,
            chain: GENESIS.into(),
            poisoned: false,
            #[cfg(test)]
            fail_after: None,
        }
    }

    /// Opens (or creates) the journal at `path` and returns every good record in order.
    pub fn open(path: &Path) -> io::Result<(Journal, OpenReport)> {
        let bytes = match std::fs::read(path) {
            Ok(b) => b,
            Err(e) if e.kind() == io::ErrorKind::NotFound => Vec::new(),
            Err(e) => return Err(e),
        };
        let mut records = Vec::new();
        let mut chain = GENESIS.to_string();
        let mut good_len = 0usize; // bytes of the file that are whole, good lines
        let mut torn_bytes = 0usize;
        let mut at = 0usize;
        while at < bytes.len() {
            let end = bytes[at..].iter().position(|&b| b == b'\n').map(|p| at + p);
            let text = String::from_utf8_lossy(&bytes[at..end.unwrap_or(bytes.len())]).into_owned();
            let parsed = if end.is_none() { Err("no newline (torn)".to_string()) } else { parse(&text, &chain, records.len() as u64 + 1) };
            match parsed {
                Ok((r, h)) => {
                    records.push(r);
                    chain = h;
                    at = end.unwrap() + 1;
                    good_len = at;
                }
                // Only a line the write never finished (no newline) is torn. A whole line that doesn't fit the chain was
                // altered, wherever it is: a removed line makes the next one fail, the last one too.
                Err(why) if end.is_none() => {
                    torn_bytes = bytes.len() - at;
                    eprintln!("realm journal: dropped a torn last line ({torn_bytes} bytes: {why})");
                    break;
                }
                Err(why) => {
                    return Err(io::Error::new(
                        io::ErrorKind::InvalidData,
                        format!("{}: line {} is damaged ({why}); the realm won't start on an altered history (restore a backup)", path.display(), records.len() + 1),
                    ));
                }
            }
        }
        if torn_bytes > 0 {
            let f = OpenOptions::new().write(true).open(path)?;
            f.set_len(good_len as u64)?;
            f.sync_all()?;
        }
        if let Some(dir) = path.parent().filter(|d| !d.as_os_str().is_empty()) {
            std::fs::create_dir_all(dir)?;
        }
        let file = OpenOptions::new().create(true).append(true).open(path)?;
        let next_seq = records.len() as u64 + 1;
        Ok((
            Journal {
                path: Some(path.to_path_buf()),
                file: Some(file),
                next_seq,
                chain,
                poisoned: false,
                #[cfg(test)]
                fail_after: None,
            },
            OpenReport { records, torn_bytes },
        ))
    }

    pub fn path(&self) -> Option<&Path> {
        self.path.as_deref()
    }

    pub fn next_seq(&self) -> u64 {
        self.next_seq
    }

    pub fn poisoned(&self) -> bool {
        self.poisoned
    }

    /// Writes one record durably and returns it (with its sequence number). Nothing in memory may change before this
    /// returns `Ok`.
    pub fn append(&mut self, kind: &str, fields: &[(&str, String)]) -> io::Result<Record> {
        if self.poisoned {
            return Err(io::Error::other("the realm journal failed a write earlier; restart the server"));
        }
        debug_assert!(kind.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-'));
        let seq = self.next_seq;
        let mut body = format!("{seq} {kind}");
        for (k, v) in fields {
            body.push(' ');
            body.push_str(k);
            body.push('=');
            body.push_str(&enc(v));
        }
        let h = link(&self.chain, &body);
        let line = format!("{body} h={h}\n");
        if let Some(f) = self.file.as_mut() {
            #[cfg(test)]
            if let Some(n) = self.fail_after.take() {
                let _ = f.write_all(&line.as_bytes()[..n.min(line.len())]);
                let _ = f.sync_data();
                self.poisoned = true;
                return Err(io::Error::other("injected write failure"));
            }
            if let Err(e) = f.write_all(line.as_bytes()).and_then(|_| f.sync_data()) {
                self.poisoned = true;
                return Err(e);
            }
        }
        self.next_seq += 1;
        self.chain = h;
        Ok(Record { seq, kind: kind.to_string(), fields: fields.iter().map(|(k, v)| (k.to_string(), v.clone())).collect() })
    }
}

#[cfg(test)]
pub(crate) fn tmp(tag: &str) -> PathBuf {
    let d = std::env::temp_dir().join(format!("sk-realm-{tag}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&d);
    std::fs::create_dir_all(&d).unwrap();
    d.join("realm.journal")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn records_come_back_in_order_with_their_fields_escaped() {
        let p = tmp("j-order");
        {
            let (mut j, rep) = Journal::open(&p).unwrap();
            assert!(rep.records.is_empty());
            j.append("note", &[("text", "a b\nc h=evil".into()), ("n", "7".into())]).unwrap();
            j.append("note", &[("text", String::new())]).unwrap();
        }
        let (j, rep) = Journal::open(&p).unwrap();
        assert_eq!(rep.records.len(), 2);
        assert_eq!(rep.records[0].get("text"), Some("a b\nc h=evil"));
        assert_eq!(rep.records[0].num("n"), Some(7));
        assert_eq!(rep.records[1].get("text"), Some(""));
        assert_eq!(j.next_seq(), 3);
        let _ = std::fs::remove_dir_all(p.parent().unwrap());
    }

    #[test]
    fn a_torn_last_line_is_dropped_and_the_file_truncated() {
        let p = tmp("j-torn");
        {
            let (mut j, _) = Journal::open(&p).unwrap();
            j.append("note", &[("n", "1".into())]).unwrap();
        }
        let good = std::fs::read(&p).unwrap();
        let mut f = OpenOptions::new().append(true).open(&p).unwrap();
        f.write_all(b"2 note n=2 h=00").unwrap(); // a crash mid-line
        drop(f);
        let (mut j, rep) = Journal::open(&p).unwrap();
        assert_eq!((rep.records.len(), rep.torn_bytes), (1, 15));
        assert_eq!(std::fs::read(&p).unwrap(), good);
        j.append("note", &[("n", "2".into())]).unwrap(); // and the chain carries on from the good line
        drop(j);
        assert_eq!(Journal::open(&p).unwrap().1.records.len(), 2);
        let _ = std::fs::remove_dir_all(p.parent().unwrap());
    }

    #[test]
    fn an_altered_or_removed_line_stops_the_realm_from_opening() {
        let p = tmp("j-alter");
        {
            let (mut j, _) = Journal::open(&p).unwrap();
            for n in 0..3 {
                j.append("gold", &[("amount", (100 + n).to_string())]).unwrap();
            }
        }
        let text = std::fs::read_to_string(&p).unwrap();
        std::fs::write(&p, text.replace("amount=100", "amount=900")).unwrap();
        assert!(Journal::open(&p).is_err());
        let lines: Vec<&str> = text.lines().collect();
        std::fs::write(&p, format!("{}\n{}\n", lines[0], lines[2])).unwrap(); // the middle one removed
        assert!(Journal::open(&p).is_err());
        let _ = std::fs::remove_dir_all(p.parent().unwrap());
    }

    #[test]
    fn a_failed_write_poisons_the_journal_until_a_restart() {
        let p = tmp("j-poison");
        let (mut j, _) = Journal::open(&p).unwrap();
        j.append("note", &[("n", "1".into())]).unwrap();
        j.fail_after = Some(5);
        assert!(j.append("note", &[("n", "2".into())]).is_err());
        assert!(j.poisoned());
        assert!(j.append("note", &[("n", "3".into())]).is_err());
        drop(j);
        let (_, rep) = Journal::open(&p).unwrap();
        assert_eq!(rep.records.len(), 1);
        assert!(rep.torn_bytes > 0);
        let _ = std::fs::remove_dir_all(p.parent().unwrap());
    }
}
