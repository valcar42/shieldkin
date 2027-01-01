// SIM_HASH: xxh3 over this crate's source tree (sorted paths and contents), its Cargo.toml, the workspace Cargo.lock
// and `rustc -V`. The target is deliberately left out: the Linux server and the Windows plugin built from one commit
// with one toolchain must agree, and anything else must not (replication.md §1e, risk R12).
use std::path::{Path, PathBuf};

fn walk(dir: &Path, out: &mut Vec<PathBuf>) {
    let mut entries: Vec<_> = std::fs::read_dir(dir).unwrap().map(|e| e.unwrap().path()).collect();
    entries.sort();
    for p in entries {
        if p.is_dir() {
            walk(&p, out);
        } else if p.extension().is_some_and(|e| e == "rs") {
            out.push(p);
        }
    }
}

fn main() {
    let root = PathBuf::from(std::env::var("CARGO_MANIFEST_DIR").unwrap());
    let mut files = Vec::new();
    walk(&root.join("src"), &mut files);
    files.push(root.join("Cargo.toml"));
    files.push(root.join("build.rs"));
    let lock = root.join("../Cargo.lock");
    if lock.exists() {
        files.push(lock);
    }
    let mut h = xxhash_rust::xxh3::Xxh3::new();
    for f in &files {
        let rel = f.strip_prefix(&root).unwrap_or(f).to_string_lossy().replace('\\', "/");
        h.update(rel.as_bytes());
        h.update(&[0]);
        // normalize line endings so a Windows checkout hashes like a Unix one
        let text = std::fs::read(f).unwrap();
        let text: Vec<u8> = text.into_iter().filter(|&b| b != b'\r').collect();
        h.update(&(text.len() as u64).to_le_bytes());
        h.update(&text);
        println!("cargo:rerun-if-changed={}", f.display());
    }
    println!("cargo:rerun-if-changed={}", root.join("src").display());
    let rustc = std::env::var("RUSTC").unwrap_or_else(|_| "rustc".into());
    let ver = std::process::Command::new(rustc).arg("-V").output().map(|o| o.stdout).unwrap_or_default();
    h.update(&ver);
    let out = PathBuf::from(std::env::var("OUT_DIR").unwrap()).join("sim_hash.rs");
    std::fs::write(out, format!("0x{:016x}u64", h.digest())).unwrap();
}
