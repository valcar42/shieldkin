//! shieldkin-rendezvous: the public server list and invite codes (PLAN 6.31).
//!   shieldkin-rendezvous [--port 7700] [--expire 20] [--max 10000]
//! Servers register every few seconds from their game port, so the address the rendezvous sees is
//! the game port's public (NAT) address: that is what players are told to connect to. Every server
//! gets an invite code; the token that comes with it proves later heartbeats are from the same
//! server, so nobody can take over someone else's code. `--public` servers are also listed.
//! Hole punching: when a client resolves a code, the server is told the client's public address
//! (kRvIntroduce) so both can send towards each other and open their NATs before ENet connects.
//! Relay (symmetric NAT, where punching can't work): a client that couldn't connect asks to be
//! relayed (kRvRelayRequest). The rendezvous opens two ports, tells the server to punch towards the
//! server-facing one (kRvRelayOpen) and the client to connect to the client-facing one (kRvRelayed),
//! then forwards datagrams between them, so ENet runs through it unchanged. Not an open proxy: only for
//! a live invite code, each side locks to its first sender from the expected IP (the requester, the
//! server's registered address), with caps per client IP and in total, and idle sessions close.
//! Plain UDP datagrams in the C++ protocol's format (net/c/sknet_c.h); it is internet-facing, which
//! is why it is in Rust.

use shieldkin_server::net::{self, rv, RvServer};
use std::collections::BTreeMap;
use std::fs::File;
use std::io::Read;
use std::net::{IpAddr, SocketAddr, UdpSocket};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

const CODE_ALPHABET: &[u8] = b"ABCDEFGHJKMNPQRSTUVWXYZ23456789"; // no 0/O, 1/I/L: read aloud, typed in VR
const CODE_LEN: usize = 6;
const PAGE: usize = 8; // servers per list datagram (well under a 1200-byte MTU-safe datagram)

struct Entry {
    server: RvServer,
    from: SocketAddr,
    token: u64,
    listed: bool,
    seen: Instant,
}

fn random_bytes(n: usize) -> Vec<u8> {
    let mut b = vec![0u8; n];
    if File::open("/dev/urandom").and_then(|mut f| f.read_exact(&mut b)).is_err() {
        // No /dev/urandom: the std hasher's per-process random keys, mixed with the time.
        use std::hash::{BuildHasher, Hasher};
        for (i, x) in b.iter_mut().enumerate() {
            let mut h = std::collections::hash_map::RandomState::new().build_hasher();
            h.write_usize(i);
            h.write_u128(std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_nanos()).unwrap_or(0));
            *x = h.finish() as u8;
        }
    }
    b
}

fn new_code() -> String {
    random_bytes(CODE_LEN).iter().map(|b| CODE_ALPHABET[*b as usize % CODE_ALPHABET.len()] as char).collect()
}

fn new_token() -> u64 {
    u64::from_le_bytes(random_bytes(8).try_into().unwrap_or([7; 8])) | 1 // never 0 (0 = "no token yet")
}

struct Rendezvous {
    servers: BTreeMap<String, Entry>, // code -> entry
    by_from: BTreeMap<SocketAddr, String>,
    expire: Duration,
    max: usize,
}

impl Rendezvous {
    /// A heartbeat: refresh (code + token match), take back a remembered code after a rendezvous
    /// restart (if it's free), find this address's entry (a lost first answer), or issue a new code.
    fn register(&mut self, from: SocketAddr, mut server: RvServer, listed: bool, code: String, token: u64) -> Option<(String, u64)> {
        server.address = from.ip().to_string();
        server.port = from.port();
        let code = code.to_ascii_uppercase();
        let (code, token) = match self.servers.get(&code) {
            Some(e) if !code.is_empty() && e.token == token => (code, token),
            None if code.len() == CODE_LEN && token != 0 => (code, token),
            _ => match self.by_from.get(&from).and_then(|c| self.servers.get(c).map(|e| (c.clone(), e.token))) {
                Some(found) => found,
                None => {
                    if self.servers.len() >= self.max {
                        return None; // full: say nothing (the server keeps trying)
                    }
                    let mut c = new_code();
                    while self.servers.contains_key(&c) {
                        c = new_code();
                    }
                    (c, new_token())
                }
            },
        };
        let fresh = !self.servers.contains_key(&code);
        if let Some(old) = self.servers.get(&code) {
            if old.from != from {
                self.by_from.remove(&old.from); // moved (new NAT mapping)
            }
        }
        if fresh {
            println!("+ {code} '{}' at {from}{}", server.name, if listed { " (public)" } else { "" });
        }
        self.by_from.insert(from, code.clone());
        self.servers.insert(code.clone(), Entry { server, from, token, listed, seen: Instant::now() });
        Some((code, token))
    }

    fn expire(&mut self) {
        let gone: Vec<String> = self.servers.iter().filter(|(_, e)| e.seen.elapsed() > self.expire).map(|(c, _)| c.clone()).collect();
        for c in gone {
            if let Some(e) = self.servers.remove(&c) {
                self.by_from.remove(&e.from);
                println!("- {c} '{}' (no heartbeat for {} s)", e.server.name, self.expire.as_secs());
            }
        }
    }

    /// The public list, busiest first.
    fn page(&self, page: u16) -> Vec<u8> {
        let mut listed: Vec<&RvServer> = self.servers.values().filter(|e| e.listed).map(|e| &e.server).collect();
        listed.sort_by(|a, b| b.players.cmp(&a.players).then_with(|| a.name.cmp(&b.name)));
        let pages = listed.len().div_ceil(PAGE).max(1) as u16;
        let slice: Vec<RvServer> = listed.iter().skip(page as usize * PAGE).take(PAGE).map(|s| (*s).clone()).collect();
        net::rv_list(page, pages, &slice)
    }
}

/// One relayed session: a client-facing and a server-facing port, forwarding between them.
struct Relay {
    code: String,
    client_ip: IpAddr,
    client_port: u16,
    server_port: u16,
    shared: Arc<RelayShared>,
}

struct RelayShared {
    peers: Mutex<(Option<SocketAddr>, Option<SocketAddr>)>, // (client, server) once each has sent
    last: Mutex<Instant>,
    closed: AtomicBool,
    datagrams: AtomicU64,
}

struct RelayConfig {
    enabled: bool,
    max: usize,
    per_ip: usize,
    idle: Duration,
    ports: Option<(u16, u16)>, // bind relay sockets in this range (firewalls); else any free port
}

fn bind_relay_socket(ports: Option<(u16, u16)>, taken: &dyn Fn(u16) -> bool) -> std::io::Result<UdpSocket> {
    match ports {
        None => UdpSocket::bind(("0.0.0.0", 0)),
        Some((lo, hi)) => (lo..=hi)
            .filter(|p| !taken(*p))
            .find_map(|p| UdpSocket::bind(("0.0.0.0", p)).ok())
            .ok_or_else(|| std::io::Error::new(std::io::ErrorKind::AddrInUse, "relay port range exhausted")),
    }
}

/// Forwards one direction: datagrams arriving on `rx` from `want_ip` go out of `tx` to the other side.
/// `is_server` selects which half of the peer pair this direction owns; the server's punches open the
/// path and teach us its public address, but aren't forwarded.
fn forward(rx: UdpSocket, tx: UdpSocket, want_ip: IpAddr, is_server: bool, shared: Arc<RelayShared>) {
    let _ = rx.set_read_timeout(Some(Duration::from_millis(500)));
    let mut buf = [0u8; 2048];
    while !shared.closed.load(Ordering::Relaxed) {
        let Ok((n, from)) = rx.recv_from(&mut buf) else { continue };
        if from.ip() != want_ip {
            continue; // not the party this session was opened for
        }
        let to = {
            let mut peers = shared.peers.lock().unwrap();
            let (client, server) = &mut *peers;
            let (mine, other) = if is_server { (server, *client) } else { (client, *server) };
            match mine {
                None => *mine = Some(from), // lock to the first sender
                Some(locked) if *locked != from => continue,
                _ => {}
            }
            other
        };
        *shared.last.lock().unwrap() = Instant::now();
        if is_server && net::peek_raw(&buf[..n]) == Some(rv::PUNCH) {
            continue;
        }
        if let Some(to) = to {
            let _ = tx.send_to(&buf[..n], to);
            shared.datagrams.fetch_add(1, Ordering::Relaxed);
        }
    }
}

fn open_relay(code: &str, client_ip: IpAddr, server_ip: IpAddr, cfg: &RelayConfig, open: &BTreeMap<u16, Relay>) -> std::io::Result<Relay> {
    let taken = |p: u16| open.values().any(|r| r.client_port == p || r.server_port == p);
    let a = bind_relay_socket(cfg.ports, &taken)?;
    let a_port = a.local_addr()?.port();
    let b = bind_relay_socket(cfg.ports, &|p| taken(p) || p == a_port)?;
    let shared = Arc::new(RelayShared { peers: Mutex::new((None, None)), last: Mutex::new(Instant::now()), closed: AtomicBool::new(false), datagrams: AtomicU64::new(0) });
    let relay = Relay { code: code.to_string(), client_ip, client_port: a_port, server_port: b.local_addr()?.port(), shared: shared.clone() };
    let (a2, b2) = (a.try_clone()?, b.try_clone()?);
    let s2 = shared.clone();
    std::thread::spawn(move || forward(a, b2, client_ip, false, shared));
    std::thread::spawn(move || forward(b, a2, server_ip, true, s2));
    Ok(relay)
}

fn main() {
    let (mut port, mut expire, mut max) = (net::rendezvous_port(), 20u64, 10_000usize);
    let mut relay_cfg = RelayConfig { enabled: true, max: 256, per_ip: 4, idle: Duration::from_secs(60), ports: None };
    let args: Vec<String> = std::env::args().collect();
    let mut i = 1;
    while i < args.len() {
        let v = args.get(i + 1).and_then(|v| v.parse().ok());
        match args[i].as_str() {
            "--port" => port = v.map(|v: u64| v as u16).unwrap_or(port),
            "--expire" => expire = v.unwrap_or(expire),
            "--max" => max = v.map(|v: u64| v as usize).unwrap_or(max),
            "--relay-max" => relay_cfg.max = v.map(|v: u64| v as usize).unwrap_or(relay_cfg.max),
            "--relay-per-ip" => relay_cfg.per_ip = v.map(|v: u64| v as usize).unwrap_or(relay_cfg.per_ip),
            "--relay-idle" => relay_cfg.idle = v.map(Duration::from_secs).unwrap_or(relay_cfg.idle),
            "--relay-ports" => {
                relay_cfg.ports = args.get(i + 1).and_then(|r| r.split_once('-')).and_then(|(lo, hi)| Some((lo.parse().ok()?, hi.parse().ok()?)))
            }
            "--no-relay" => {
                relay_cfg.enabled = false;
                i += 1;
                continue;
            }
            _ => {
                i += 1;
                continue;
            }
        }
        i += 2;
    }
    let sock = match UdpSocket::bind(("0.0.0.0", port)) {
        Ok(s) => s,
        Err(e) => {
            eprintln!("failed to listen on UDP {port}: {e}");
            std::process::exit(1);
        }
    };
    let _ = sock.set_read_timeout(Some(Duration::from_millis(250)));
    println!("shieldkin-rendezvous listening on UDP {port} (servers expire after {expire} s, max {max})");
    if relay_cfg.enabled {
        println!("relay: on (max {} sessions, {} per client IP, idle {} s)", relay_cfg.max, relay_cfg.per_ip, relay_cfg.idle.as_secs());
    }
    let mut relays: BTreeMap<u16, Relay> = BTreeMap::new(); // by client-facing port
    let mut rv = Rendezvous { servers: BTreeMap::new(), by_from: BTreeMap::new(), expire: Duration::from_secs(expire), max };
    let mut buf = [0u8; 1500];
    let mut last_sweep = Instant::now();
    loop {
        if let Ok((n, from)) = sock.recv_from(&mut buf) {
            let d = &buf[..n];
            let reply = match net::peek_raw(d) {
                Some(rv::REGISTER) => net::decode_rv_register(d)
                    .and_then(|(server, listed, code, token)| rv.register(from, server, listed, code, token))
                    .map(|(code, token)| net::rv_registered(&code, token, &from.ip().to_string(), from.port())),
                Some(rv::LIST_REQUEST) => net::decode_rv_list_request(d).map(|page| rv.page(page)),
                Some(rv::RESOLVE) => net::decode_rv_resolve(d).map(|code| {
                    let entry = rv.servers.get(&code.to_ascii_uppercase());
                    if let Some(e) = entry {
                        // introduce: the server punches towards the client while the client punches towards it
                        let _ = sock.send_to(&net::rv_introduce(&from.ip().to_string(), from.port()), e.from);
                    }
                    net::rv_resolved(entry.map(|e| &e.server))
                }),
                Some(rv::RELAY_REQUEST) if relay_cfg.enabled => net::decode_rv_relay_request(d).map(|code| {
                    let code = code.to_ascii_uppercase();
                    let Some(e) = rv.servers.get(&code) else { return net::rv_relayed(false, 0, "no such server (expired or mistyped)") };
                    if relays.len() >= relay_cfg.max {
                        return net::rv_relayed(false, 0, "relay full, try again shortly");
                    }
                    if relays.values().filter(|r| r.client_ip == from.ip()).count() >= relay_cfg.per_ip {
                        return net::rv_relayed(false, 0, "too many relayed connections from this address");
                    }
                    match open_relay(&code, from.ip(), e.from.ip(), &relay_cfg, &relays) {
                        Ok(r) => {
                            println!("relay: {code} for {}: client port {}, server port {}", from.ip(), r.client_port, r.server_port);
                            let _ = sock.send_to(&net::rv_relay_open(r.server_port), e.from);
                            let reply = net::rv_relayed(true, r.client_port, "");
                            relays.insert(r.client_port, r);
                            reply
                        }
                        Err(err) => net::rv_relayed(false, 0, &format!("relay unavailable: {err}")),
                    }
                }),
                _ => None, // not ours: ignore silently
            };
            if let Some(r) = reply.filter(|r| !r.is_empty()) {
                let _ = sock.send_to(&r, from);
            }
        }
        if last_sweep.elapsed() > Duration::from_secs(1) {
            last_sweep = Instant::now();
            rv.expire();
            let idle: Vec<u16> =
                relays.values().filter(|r| r.shared.last.lock().unwrap().elapsed() > relay_cfg.idle).map(|r| r.client_port).collect();
            for p in idle {
                if let Some(r) = relays.remove(&p) {
                    r.shared.closed.store(true, Ordering::Relaxed);
                    println!("relay: {} {}/{} closed (idle; {} datagrams)", r.code, r.client_port, r.server_port, r.shared.datagrams.load(Ordering::Relaxed));
                }
            }
        }
    }
}
