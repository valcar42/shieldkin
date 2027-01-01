//! The plugin's C ABI for baking cells from the player's own game install (docs/design/world-stream.md "The client side"; header client/src/sim/sk_bake.h).
//! One worker thread opens the install (the plugin indexes are cached in `cache_dir`), then bakes the sites of the cells asked for, one site at a time, and keeps the
//! cell files in `cache_dir/bank2/`. The calls never block on the bake: `sk_bake_request` queues, `sk_bake_status` reads. A cell the install cannot give (a missing
//! DLC or mod, or no collision there) is `unbuildable`: the game reports it to the server and stays unpredicted in that space.
use crate::bake::{bake_site, site_of, Install};
use crate::cellbank::{Bank, CellData, CellKey};
use std::collections::{BTreeMap, BTreeSet};
use std::ffi::CStr;
use std::os::raw::c_char;
use std::panic::{catch_unwind, AssertUnwindSafe};
use std::path::PathBuf;
use std::sync::mpsc::{channel, Sender};
use std::sync::{Arc, Mutex, OnceLock};

pub const BAKE_UNKNOWN: i32 = 0;
pub const BAKE_BUILDING: i32 = 1;
pub const BAKE_READY: i32 = 2;
pub const BAKE_UNBUILDABLE: i32 = 3;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum St {
    Building,
    Ready(u64),
    Unbuildable,
}

struct Baker {
    tx: Sender<Option<CellKey>>,
    status: Arc<Mutex<BTreeMap<CellKey, St>>>,
    worker: Option<std::thread::JoinHandle<()>>,
}

fn slot() -> &'static Mutex<Option<Baker>> {
    static S: OnceLock<Mutex<Option<Baker>>> = OnceLock::new();
    S.get_or_init(|| Mutex::new(None))
}

unsafe fn text(p: *const c_char) -> Option<String> {
    if p.is_null() {
        None
    } else {
        CStr::from_ptr(p).to_str().ok().map(String::from)
    }
}

fn worker(data: PathBuf, cache: PathBuf, rx: std::sync::mpsc::Receiver<Option<CellKey>>, status: Arc<Mutex<BTreeMap<CellKey, St>>>) {
    let bank_dir = cache.join("bank2");
    let _ = std::fs::create_dir_all(&bank_dir);
    let mut install: Option<Result<Install, String>> = None;
    let mut models = BTreeMap::new();
    let mut baked_sites: BTreeSet<CellKey> = BTreeSet::new();
    while let Ok(Some(key)) = rx.recv() {
        if matches!(status.lock().unwrap().get(&key), Some(St::Ready(_)) | Some(St::Unbuildable)) {
            continue;
        }
        // a cell file kept from an earlier run
        let path = Bank::path_of(&bank_dir, &key);
        if let Some(c) = std::fs::read(&path).ok().and_then(|b| CellData::decode(&b).ok()) {
            if c.key == key {
                status.lock().unwrap().insert(key, St::Ready(c.identity()));
                continue;
            }
        }
        let site = site_of(&key);
        let first = crate::bake::site_cells(&site).into_iter().next().unwrap_or(key);
        if baked_sites.contains(&first) {
            // the site was baked and this cell is not in it
            status.lock().unwrap().insert(key, St::Unbuildable);
            continue;
        }
        let inst = install.get_or_insert_with(|| Install::open(&data, Some(&cache.join("index"))));
        let result = match inst {
            Ok(i) => catch_unwind(AssertUnwindSafe(|| bake_site(i, &site, &mut models))).map_err(|_| "panic".to_string()),
            Err(e) => Err(e.clone()),
        };
        baked_sites.insert(first);
        let mut st = status.lock().unwrap();
        match result {
            Ok(cells) => {
                for (k, c) in &cells {
                    if std::fs::write(Bank::path_of(&bank_dir, k), c.encode()).is_ok() {
                        st.insert(*k, St::Ready(c.identity()));
                    }
                }
                if !cells.contains_key(&key) {
                    st.insert(key, St::Unbuildable);
                }
            }
            Err(_) => {
                for k in crate::bake::site_cells(&site) {
                    st.insert(k, St::Unbuildable);
                }
                st.insert(key, St::Unbuildable);
            }
        }
    }
}

/// Start the worker. `data_dir`: the game's Data folder; `cache_dir`: where the plugin indexes and the baked cells are kept. 0 started, 1 already running, -1 bad arguments.
#[no_mangle]
pub unsafe extern "C" fn sk_bake_start(data_dir: *const c_char, cache_dir: *const c_char) -> i32 {
    let (Some(d), Some(c)) = (text(data_dir), text(cache_dir)) else { return -1 };
    let mut g = slot().lock().unwrap();
    if g.is_some() {
        return 1;
    }
    let (tx, rx) = channel();
    let status = Arc::new(Mutex::new(BTreeMap::new()));
    let st2 = status.clone();
    let handle = std::thread::spawn(move || worker(PathBuf::from(d), PathBuf::from(c), rx, st2));
    *g = Some(Baker { tx, status, worker: Some(handle) });
    0
}

/// Ask for a cell (`x-<world hex>-<x>_<y>` or `i-<cell hex>`). Never blocks. 0 queued or already known, -1 not started or a bad key.
#[no_mangle]
pub unsafe extern "C" fn sk_bake_request(cell_key: *const c_char) -> i32 {
    let Some(k) = text(cell_key).and_then(|s| CellKey::parse(&s)) else { return -1 };
    let g = slot().lock().unwrap();
    let Some(b) = g.as_ref() else { return -1 };
    {
        let mut st = b.status.lock().unwrap();
        if st.contains_key(&k) {
            return 0;
        }
        st.insert(k, St::Building);
    }
    if b.tx.send(Some(k)).is_ok() {
        0
    } else {
        -1
    }
}

/// 0 unknown (never asked), 1 building (queued or running), 2 ready (the cell's identity, the server's per-cell digest, goes to `digest_out` if not null), 3 unbuildable.
#[no_mangle]
pub unsafe extern "C" fn sk_bake_status(cell_key: *const c_char, digest_out: *mut u64) -> i32 {
    let Some(k) = text(cell_key).and_then(|s| CellKey::parse(&s)) else { return BAKE_UNKNOWN };
    let g = slot().lock().unwrap();
    let Some(b) = g.as_ref() else { return BAKE_UNKNOWN };
    let s = b.status.lock().unwrap().get(&k).copied();
    match s {
        None => BAKE_UNKNOWN,
        Some(St::Building) => BAKE_BUILDING,
        Some(St::Ready(d)) => {
            if !digest_out.is_null() {
                *digest_out = d;
            }
            BAKE_READY
        }
        Some(St::Unbuildable) => BAKE_UNBUILDABLE,
    }
}

/// Stop the worker (it finishes the site it is on) and forget every status.
#[no_mangle]
pub extern "C" fn sk_bake_stop() {
    let b = slot().lock().unwrap().take();
    if let Some(mut b) = b {
        let _ = b.tx.send(None);
        if let Some(h) = b.worker.take() {
            let _ = h.join();
        }
    }
}
