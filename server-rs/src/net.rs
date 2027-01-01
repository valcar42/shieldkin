//! Safe wrappers over net/c/sknet_c.h: the C++ protocol codec and ENet transport.
//! Every encode/decode here runs the C++ code in Protocol.h, the single source of truth.

use std::ffi::{c_char, c_int, CStr, CString};

pub type Peer = u32;

pub mod channel {
    pub const RELIABLE: u8 = 0;
    pub const POSES: u8 = 1;
    pub const WORLD: u8 = 2;
}

/// Message types (mirrors sk::net::MsgType; checked against the C++ side in the tests).
pub mod msg {
    pub const HELLO: i32 = 1;
    pub const POSE: i32 = 10;
    pub const NPC_BATCH: i32 = 12;
    pub const SPAWN: i32 = 14;
    pub const DESPAWN: i32 = 15;
    pub const QUEST_STAGE: i32 = 16;
    pub const VOTE_OPEN: i32 = 18;
    pub const VOTE_BALLOT: i32 = 19;
    pub const APPEARANCE: i32 = 38;
    pub const MOD_EVENT: i32 = 20;
    pub const BYE: i32 = 21;
    pub const INFO_REQUEST: i32 = 22;
    pub const WORLD_WATCH: i32 = 40;
    pub const WORLD_STATE: i32 = 41;
    pub const TIME_SYNC: i32 = 42;
}

pub const BROADCAST: u16 = 0xFFFF;
const BUF: usize = 65536;

#[repr(C)]
struct RawHost {
    _private: [u8; 0],
}

#[repr(C)]
struct RawBatch {
    _private: [u8; 0],
}

#[repr(C)]
struct RawEvent {
    kind: u8,
    peer: u32,
    data: *const u8,
    len: usize,
    addr: [c_char; 64],
    addr_port: u16,
}

#[repr(C)]
#[derive(Clone, Copy)]
struct RawRvServer {
    name: [c_char; 128],
    campaign: [c_char; 128],
    build: [c_char; 64],
    protocol: u16,
    players: u16,
    max_players: u16,
    password: u8,
    game_port: u16,
    address: [c_char; 64],
    port: u16,
}

#[repr(C)]
struct RawHello {
    protocol: u16,
    build: [c_char; 64],
    name: [c_char; 64],
    runtime: u8,
    request_host: u8,
    observer: u8,
    resume: u64,
    password: [c_char; 128],
}

#[repr(C)]
struct RawServerInfo {
    name: [c_char; 128],
    campaign: [c_char; 128],
    players: u16,
    max_players: u16,
    password: u8,
    game_port: u16,
}

#[repr(C)]
#[derive(Clone, Copy)]
struct RawPeer {
    id: u16,
    name: [c_char; 64],
    runtime: u8,
}

#[repr(C)]
#[derive(Default)]
struct RawPoseInfo {
    space: u32,
    x: f32,
    y: f32,
    z: f32,
}

#[repr(C)]
struct RawWorld {
    _private: [u8; 0],
}

#[repr(C)]
#[derive(Default)]
struct RawWorldInfo {
    seq: u32,
    space: u32,
    controls: u8,
    essential: u8,
    health: f32,
    refs: usize,
    quests: usize,
}

#[repr(C)]
struct RawWorldRef {
    form: u32,
    flags: u8,
    open: u8,
    pose: u32,
    furniture: u32,
    x: f32,
    y: f32,
    z: f32,
    name: [c_char; 64],
}

#[repr(C)]
#[derive(Default)]
struct RawNpc {
    form_id: u32,
    x: f32,
    y: f32,
    z: f32,
}

extern "C" {
    fn sk_listen(port: u16, max_peers: usize) -> *mut RawHost;
    fn sk_connect(addr: *const c_char, port: u16) -> *mut RawHost;
    fn sk_encode_hello(hello: *const RawHello, out: *mut u8, cap: usize) -> usize;
    fn sk_decode_welcome_id(data: *const u8, len: usize, your_id: *mut u16) -> c_int;
    fn sk_encode_pose(pose: *const RawPose, out: *mut u8, cap: usize) -> usize;
    fn sk_free(host: *mut RawHost);
    fn sk_service(host: *mut RawHost, timeout_ms: u32);
    fn sk_next_event(host: *mut RawHost, out: *mut RawEvent) -> c_int;
    fn sk_send(host: *mut RawHost, peer: u32, channel: u8, data: *const u8, len: usize);
    fn sk_send_many(host: *mut RawHost, peers: *const u32, count: usize, channel: u8, data: *const u8, len: usize);
    fn sk_broadcast(host: *mut RawHost, channel: u8, data: *const u8, len: usize, except: u32);
    fn sk_disconnect(host: *mut RawHost, peer: u32);
    fn sk_flush(host: *mut RawHost);
    fn sk_rtt_ms(host: *mut RawHost, peer: u32) -> u32;
    fn sk_send_raw(host: *mut RawHost, addr: *const c_char, port: u16, data: *const u8, len: usize);
    fn sk_peek_raw(data: *const u8, len: usize) -> c_int;
    fn sk_rendezvous_port() -> u16;
    fn sk_encode_rv_register(info: *const RawServerInfo, listed: u8, code: *const c_char, token: u64, out: *mut u8, cap: usize) -> usize;
    fn sk_decode_rv_registered(data: *const u8, len: usize, code: *mut c_char, token: *mut u64, addr: *mut c_char, port: *mut u16) -> c_int;
    fn sk_decode_rv_register(data: *const u8, len: usize, info: *mut RawRvServer, listed: *mut u8, code: *mut c_char, token: *mut u64) -> c_int;
    fn sk_encode_rv_registered(code: *const c_char, token: u64, addr: *const c_char, port: u16, out: *mut u8, cap: usize) -> usize;
    fn sk_decode_rv_list_request(data: *const u8, len: usize, page: *mut u16) -> c_int;
    fn sk_encode_rv_list(page: u16, pages: u16, servers: *const RawRvServer, count: usize, out: *mut u8, cap: usize) -> usize;
    fn sk_decode_rv_resolve(data: *const u8, len: usize, code: *mut c_char) -> c_int;
    fn sk_encode_rv_resolved(found: u8, server: *const RawRvServer, out: *mut u8, cap: usize) -> usize;
    fn sk_encode_rv_introduce(addr: *const c_char, port: u16, out: *mut u8, cap: usize) -> usize;
    fn sk_decode_rv_introduce(data: *const u8, len: usize, addr: *mut c_char, port: *mut u16) -> c_int;
    fn sk_encode_rv_punch(out: *mut u8, cap: usize) -> usize;
    fn sk_decode_rv_relay_request(data: *const u8, len: usize, code: *mut c_char) -> c_int;
    fn sk_encode_rv_relayed(ok: u8, addr: *const c_char, port: u16, reason: *const c_char, out: *mut u8, cap: usize) -> usize;
    fn sk_encode_rv_relay_open(addr: *const c_char, port: u16, out: *mut u8, cap: usize) -> usize;
    fn sk_decode_rv_relay_open(data: *const u8, len: usize, addr: *mut c_char, port: *mut u16) -> c_int;
    fn sk_protocol_version() -> u16;
    fn sk_build_id() -> *const c_char;
    fn sk_peek_type(data: *const u8, len: usize) -> c_int;
    fn sk_is_net_id(id: u32) -> c_int;
    fn sk_decode_hello(data: *const u8, len: usize, out: *mut RawHello) -> c_int;
    fn sk_encode_welcome(id: u16, peers: *const RawPeer, n: usize, session: u64, resumed: u8, out: *mut u8, cap: usize) -> usize;
    fn sk_encode_reject(reason: *const c_char, out: *mut u8, cap: usize) -> usize;
    fn sk_encode_peer_joined(peer: *const RawPeer, out: *mut u8, cap: usize) -> usize;
    fn sk_encode_peer_left(peer: *const RawPeer, out: *mut u8, cap: usize) -> usize;
    fn sk_encode_host(host_id: u16, out: *mut u8, cap: usize) -> usize;
    fn sk_encode_server_info(info: *const RawServerInfo, out: *mut u8, cap: usize) -> usize;
    fn sk_lan_port() -> u16;
    fn sk_pose_restamp(data: *const u8, len: usize, id: u16, info: *mut RawPoseInfo, out: *mut u8, cap: usize) -> usize;
    fn sk_batch_decode(data: *const u8, len: usize) -> *mut RawBatch;
    fn sk_batch_free(b: *mut RawBatch);
    fn sk_batch_space(b: *const RawBatch) -> u32;
    fn sk_batch_count(b: *const RawBatch) -> usize;
    fn sk_batch_entry(b: *const RawBatch, i: usize, out: *mut RawNpc) -> c_int;
    fn sk_batch_encode_subset(b: *const RawBatch, idx: *const u32, n: usize, out: *mut u8, cap: usize) -> usize;
    fn sk_batch_flags(b: *const RawBatch, i: usize) -> u8;
    fn sk_batch_clear_flags(b: *mut RawBatch, i: usize, mask: u8);
    fn sk_encode_npc_owned(ids: *const u32, n: usize, out: *mut u8, cap: usize) -> usize;
    fn sk_decode_spawn(data: *const u8, len: usize, net_id: *mut u32) -> c_int;
    fn sk_decode_despawn(data: *const u8, len: usize, net_id: *mut u32) -> c_int;
    fn sk_decode_quest_stage(data: *const u8, len: usize, quest: *mut u32, stage: *mut u16, seq: *mut u32) -> c_int;
    fn sk_encode_quest_stage(quest: u32, stage: u16, seq: u32, out: *mut u8, cap: usize) -> usize;
    fn sk_encode_engine_cmd(seq: u32, quest: u32, native: *const c_char, target: u32, alias: i32, args: *const RawCmdArg, count: usize, out: *mut u8, cap: usize) -> usize;
    fn sk_appearance_restamp(data: *const u8, len: usize, sender: u16, out: *mut u8, cap: usize) -> usize;
    fn sk_encode_decisions(quests: *const u32, stages: *const u16, functions: *const *const c_char, count: usize, out: *mut u8, cap: usize) -> usize;
    fn sk_encode_load_order(plugins: *const *const c_char, count: usize, out: *mut u8, cap: usize) -> usize;
    fn sk_decode_vote_open(data: *const u8, len: usize, out: *mut RawVoteProposal) -> i32;
    fn sk_encode_vote_open(id: u32, question: *const c_char, options: *const *const c_char, count: usize, candidates: *const u8, ncandidates: usize, seconds: f32, tiebreak: i32, out: *mut u8, cap: usize) -> usize;
    fn sk_decode_vote_ballot(data: *const u8, len: usize, id: *mut u32, ranking: *mut u8, count: *mut u8, locked: *mut u8) -> i32;
    fn sk_encode_vote_status(id: u32, seconds: f32, locked: *const u16, nlocked: usize, voters: u16, out: *mut u8, cap: usize) -> usize;
    fn sk_encode_vote_result(id: u32, option: u8, by_dice: i32, summary: *const c_char, out: *mut u8, cap: usize) -> usize;
    fn sk_modevent_restamp(data: *const u8, len: usize, sender: u16, target: *mut u16, out: *mut u8, cap: usize) -> usize;
    fn sk_encode_world_watch(refs: *const u32, count: usize, out: *mut u8, cap: usize) -> usize;
    fn sk_world_decode(data: *const u8, len: usize) -> *mut RawWorld;
    fn sk_world_free(w: *mut RawWorld);
    fn sk_world_get_info(w: *const RawWorld, out: *mut RawWorldInfo);
    fn sk_world_ref_at(w: *const RawWorld, i: usize, out: *mut RawWorldRef) -> c_int;
    fn sk_world_quest_at(w: *const RawWorld, i: usize, quest: *mut u32, stage: *mut u16) -> c_int;
    fn sk_encode_world_state(info: *const RawWorldInfo, refs: *const RawWorldRef, quests: *const u32, stages: *const u16, out: *mut u8, cap: usize) -> usize;
}

fn encode(f: impl FnOnce(*mut u8, usize) -> usize) -> Vec<u8> {
    let mut buf = vec![0u8; BUF];
    let n = f(buf.as_mut_ptr(), buf.len());
    buf.truncate(n);
    buf
}

fn cstr(field: &[c_char]) -> String {
    // SAFETY: the C side always NUL-terminates within the field.
    unsafe { CStr::from_ptr(field.as_ptr()) }.to_string_lossy().into_owned()
}

fn raw_peer(p: &PeerInfo) -> RawPeer {
    let mut r = RawPeer { id: p.id, name: [0; 64], runtime: p.runtime };
    for (dst, src) in r.name.iter_mut().zip(p.name.bytes().take(63)) {
        *dst = src as c_char;
    }
    r
}

/// kTimeSync (sk/net/Timeline.h): a game's ping carries its own send time (microseconds); the answer echoes it with the server's.
pub fn decode_time_sync(d: &[u8]) -> Option<u64> {
    (d.len() >= 18 && u16::from_le_bytes([d[0], d[1]]) == msg::TIME_SYNC as u16).then(|| u64::from_le_bytes(d[2..10].try_into().unwrap()))
}

/// The answer: the game's send time echoed, the server's wall microseconds since start (the pose timeline's), and (round 447) the
/// one clock's tick (tickclock.rs) at bytes 18..26, after the fields an old game reads (its decoder ignores extra bytes). A new game
/// estimates the server's tick from it (sk/net/ServerTick.h); with an old server's 18-byte answer it behaves as before.
pub fn time_sync(client_sent: u64, server_us: u64, tick: u64) -> Vec<u8> {
    let mut v = Vec::with_capacity(26);
    v.extend((msg::TIME_SYNC as u16).to_le_bytes());
    v.extend(client_sent.to_le_bytes());
    v.extend(server_us.to_le_bytes());
    v.extend(tick.to_le_bytes());
    v
}

pub fn protocol_version() -> u16 {
    unsafe { sk_protocol_version() }
}

pub fn build_id() -> String {
    unsafe { CStr::from_ptr(sk_build_id()) }.to_string_lossy().into_owned()
}

pub fn peek_type(d: &[u8]) -> Option<i32> {
    let t = unsafe { sk_peek_type(d.as_ptr(), d.len()) };
    (t >= 0).then_some(t)
}

pub fn is_net_id(id: u32) -> bool {
    unsafe { sk_is_net_id(id) != 0 }
}

#[derive(Clone, Debug, Default)]
pub struct PeerInfo {
    pub id: u16,
    pub name: String,
    pub runtime: u8,
}

pub fn runtime_name(r: u8) -> &'static str {
    match r {
        0 => "VR",
        1 => "SE",
        2 => "AE",
        3 => "bot",
        _ => "?",
    }
}

pub struct Hello {
    pub protocol: u16,
    pub build: String,
    pub name: String,
    pub runtime: u8,
    pub request_host: bool,
    pub observer: bool,
    pub resume: u64,
    pub password: String,
}

pub fn decode_hello(d: &[u8]) -> Option<Hello> {
    let mut h = RawHello { protocol: 0, build: [0; 64], name: [0; 64], runtime: 0, request_host: 0, observer: 0, resume: 0, password: [0; 128] };
    if unsafe { sk_decode_hello(d.as_ptr(), d.len(), &mut h) } == 0 {
        return None;
    }
    Some(Hello {
        protocol: h.protocol,
        build: cstr(&h.build),
        name: cstr(&h.name),
        runtime: h.runtime,
        request_host: h.request_host != 0,
        observer: h.observer != 0,
        resume: h.resume,
        password: cstr(&h.password),
    })
}

/// A client's hello (this build's protocol and build id): a headless bot joins like a game.
pub fn hello(name: &str, runtime: u8, request_host: bool) -> Vec<u8> {
    let mut h = RawHello { protocol: 0, build: [0; 64], name: [0; 64], runtime, request_host: request_host as u8, observer: 0, resume: 0, password: [0; 128] };
    fill(&mut h.name, name);
    encode(|o, c| unsafe { sk_encode_hello(&h, o, c) })
}

/// The id a Welcome gives us.
pub fn decode_welcome_id(d: &[u8]) -> Option<u16> {
    let mut id = 0u16;
    (unsafe { sk_decode_welcome_id(d.as_ptr(), d.len(), &mut id) } != 0).then_some(id)
}

#[repr(C)]
#[derive(Clone, Copy, Default)]
pub struct Xform {
    pub pos: [f32; 3], // metres, relative to the root
    pub rot: [f32; 4], // x y z w
}

#[repr(C)]
#[derive(Clone, Copy, Default)]
struct RawPose {
    tick: u32,
    space: u32,
    x: f32,
    y: f32,
    z: f32,
    yaw: f32,
    hmd: Xform,
    left: Xform,
    right: Xform,
    fingers: [u8; 10],
}

/// A player's pose as a game sends it (client/src/Net.cpp): root in game units, yaw as Actor::GetAngleZ,
/// head and hands relative to the root; the server stamps the sender's id.
#[derive(Clone, Copy, Default)]
pub struct OutPose {
    pub tick: u32,
    pub space: u32,
    pub pos: [f32; 3],
    pub yaw: f32,
    pub hmd: Xform,
    pub left: Xform,
    pub right: Xform,
    pub fingers: [u8; 10],
}

pub fn pose(p: &OutPose) -> Vec<u8> {
    let r = RawPose { tick: p.tick, space: p.space, x: p.pos[0], y: p.pos[1], z: p.pos[2], yaw: p.yaw, hmd: p.hmd, left: p.left, right: p.right, fingers: p.fingers };
    let mut buf = [0u8; 256];
    let n = unsafe { sk_encode_pose(&r, buf.as_mut_ptr(), buf.len()) };
    buf[..n].to_vec()
}

/// What a server browser sees before joining.
pub struct ServerInfo {
    pub name: String,
    pub campaign: String,
    pub players: u16,
    pub max_players: u16,
    pub password: bool,
    pub game_port: u16,
}

fn fill(dst: &mut [c_char], src: &str) {
    let room = dst.len() - 1; // keep the NUL
    for (d, b) in dst.iter_mut().zip(src.bytes().take(room)) {
        *d = b as c_char;
    }
}

fn raw_info(i: &ServerInfo) -> RawServerInfo {
    let mut raw = RawServerInfo { name: [0; 128], campaign: [0; 128], players: i.players, max_players: i.max_players, password: i.password as u8, game_port: i.game_port };
    fill(&mut raw.name, &i.name);
    fill(&mut raw.campaign, &i.campaign);
    raw
}

pub fn server_info(i: &ServerInfo) -> Vec<u8> {
    let raw = raw_info(i);
    encode(|o, c| unsafe { sk_encode_server_info(&raw, o, c) })
}

// ---- rendezvous (PLAN 6.31) -------------------------------------------------------------------

pub mod rv {
    pub const REGISTER: i32 = 24;
    pub const REGISTERED: i32 = 25;
    pub const LIST_REQUEST: i32 = 26;
    pub const RESOLVE: i32 = 28;
    pub const PUNCH: i32 = 31;
    pub const RELAY_REQUEST: i32 = 32;
    pub const RELAY_OPEN: i32 = 34;
}

/// A server as the rendezvous knows it (what browsers are shown).
#[derive(Clone, Debug, Default)]
pub struct RvServer {
    pub name: String,
    pub campaign: String,
    pub build: String,
    pub protocol: u16,
    pub players: u16,
    pub max_players: u16,
    pub password: bool,
    pub game_port: u16,
    pub address: String, // public address and port to connect to
    pub port: u16,
}

fn raw_rv(s: &RvServer) -> RawRvServer {
    let mut r = RawRvServer {
        name: [0; 128],
        campaign: [0; 128],
        build: [0; 64],
        protocol: s.protocol,
        players: s.players,
        max_players: s.max_players,
        password: s.password as u8,
        game_port: s.game_port,
        address: [0; 64],
        port: s.port,
    };
    fill(&mut r.name, &s.name);
    fill(&mut r.campaign, &s.campaign);
    fill(&mut r.build, &s.build);
    fill(&mut r.address, &s.address);
    r
}

pub fn rendezvous_port() -> u16 {
    unsafe { sk_rendezvous_port() }
}

/// The rendezvous message type of a datagram ("SKRV" prefix), if it is one.
pub fn peek_raw(d: &[u8]) -> Option<i32> {
    let t = unsafe { sk_peek_raw(d.as_ptr(), d.len()) };
    (t >= 0).then_some(t)
}

/// Server side: a heartbeat registering this server (its build is filled in by the C++ side).
pub fn rv_register(info: &ServerInfo, listed: bool, code: &str, token: u64) -> Vec<u8> {
    let raw = raw_info(info);
    let c = CString::new(code).unwrap_or_default();
    encode(|o, cap| unsafe { sk_encode_rv_register(&raw, listed as u8, c.as_ptr(), token, o, cap) })
}

/// Server side: (code, token, public address, public port).
pub fn decode_rv_registered(d: &[u8]) -> Option<(String, u64, String, u16)> {
    let (mut code, mut token, mut addr, mut port) = ([0 as c_char; 16], 0u64, [0 as c_char; 64], 0u16);
    (unsafe { sk_decode_rv_registered(d.as_ptr(), d.len(), code.as_mut_ptr(), &mut token, addr.as_mut_ptr(), &mut port) } != 0)
        .then(|| (cstr(&code), token, cstr(&addr), port))
}

/// Rendezvous side: (what the server says it is, listed, code, token). Address/port are filled in
/// by the caller from where the datagram came from.
pub fn decode_rv_register(d: &[u8]) -> Option<(RvServer, bool, String, u64)> {
    let mut raw = raw_rv(&RvServer::default());
    let (mut listed, mut code, mut token) = (0u8, [0 as c_char; 16], 0u64);
    if unsafe { sk_decode_rv_register(d.as_ptr(), d.len(), &mut raw, &mut listed, code.as_mut_ptr(), &mut token) } == 0 {
        return None;
    }
    let s = RvServer {
        name: cstr(&raw.name),
        campaign: cstr(&raw.campaign),
        build: cstr(&raw.build),
        protocol: raw.protocol,
        players: raw.players,
        max_players: raw.max_players,
        password: raw.password != 0,
        game_port: raw.game_port,
        address: String::new(),
        port: 0,
    };
    Some((s, listed != 0, cstr(&code), token))
}

pub fn rv_registered(code: &str, token: u64, addr: &str, port: u16) -> Vec<u8> {
    let (c, a) = (CString::new(code).unwrap_or_default(), CString::new(addr).unwrap_or_default());
    encode(|o, cap| unsafe { sk_encode_rv_registered(c.as_ptr(), token, a.as_ptr(), port, o, cap) })
}

pub fn decode_rv_list_request(d: &[u8]) -> Option<u16> {
    let mut page = 0u16;
    (unsafe { sk_decode_rv_list_request(d.as_ptr(), d.len(), &mut page) } != 0).then_some(page)
}

pub fn rv_list(page: u16, pages: u16, servers: &[RvServer]) -> Vec<u8> {
    let raw: Vec<RawRvServer> = servers.iter().map(raw_rv).collect();
    encode(|o, cap| unsafe { sk_encode_rv_list(page, pages, raw.as_ptr(), raw.len(), o, cap) })
}

pub fn decode_rv_resolve(d: &[u8]) -> Option<String> {
    let mut code = [0 as c_char; 16];
    (unsafe { sk_decode_rv_resolve(d.as_ptr(), d.len(), code.as_mut_ptr()) } != 0).then(|| cstr(&code))
}

/// Hole punching: tell a server which public address a client is coming from.
pub fn rv_introduce(addr: &str, port: u16) -> Vec<u8> {
    let a = CString::new(addr).unwrap_or_default();
    encode(|o, cap| unsafe { sk_encode_rv_introduce(a.as_ptr(), port, o, cap) })
}

pub fn decode_rv_introduce(d: &[u8]) -> Option<(String, u16)> {
    let (mut addr, mut port) = ([0 as c_char; 64], 0u16);
    (unsafe { sk_decode_rv_introduce(d.as_ptr(), d.len(), addr.as_mut_ptr(), &mut port) } != 0).then(|| (cstr(&addr), port))
}

/// Relay (symmetric NAT): a client asks to be relayed to an invite code.
pub fn decode_rv_relay_request(d: &[u8]) -> Option<String> {
    let mut code = [0 as c_char; 16];
    (unsafe { sk_decode_rv_relay_request(d.as_ptr(), d.len(), code.as_mut_ptr()) } != 0).then(|| cstr(&code))
}

/// The answer to a relay request: connect to `port` on the rendezvous's host (or `reason` why not).
pub fn rv_relayed(ok: bool, port: u16, reason: &str) -> Vec<u8> {
    let (a, r) = (CString::default(), CString::new(reason).unwrap_or_default());
    encode(|o, cap| unsafe { sk_encode_rv_relayed(ok as u8, a.as_ptr(), port, r.as_ptr(), o, cap) })
}

/// Tells a server to punch towards a relay port on the rendezvous's host.
pub fn rv_relay_open(port: u16) -> Vec<u8> {
    let a = CString::default();
    encode(|o, cap| unsafe { sk_encode_rv_relay_open(a.as_ptr(), port, o, cap) })
}

pub fn decode_rv_relay_open(d: &[u8]) -> Option<(String, u16)> {
    let (mut addr, mut port) = ([0 as c_char; 64], 0u16);
    (unsafe { sk_decode_rv_relay_open(d.as_ptr(), d.len(), addr.as_mut_ptr(), &mut port) } != 0).then(|| (cstr(&addr), port))
}

pub fn rv_punch() -> Vec<u8> {
    encode(|o, cap| unsafe { sk_encode_rv_punch(o, cap) })
}

pub fn rv_resolved(server: Option<&RvServer>) -> Vec<u8> {
    let raw = server.map(raw_rv);
    encode(|o, cap| unsafe { sk_encode_rv_resolved(raw.is_some() as u8, raw.as_ref().map_or(std::ptr::null(), |r| r as *const RawRvServer), o, cap) })
}

pub fn lan_port() -> u16 {
    unsafe { sk_lan_port() }
}

/// `story`: the server runs quest scripts (clients other than the world host then don't run their stage fragments).
pub fn welcome(id: u16, peers: &[PeerInfo], session: u64, resumed: bool, story: bool) -> Vec<u8> {
    let raw: Vec<RawPeer> = peers.iter().map(raw_peer).collect();
    let flags = resumed as u8 | (story as u8) << 1;
    encode(|o, c| unsafe { sk_encode_welcome(id, raw.as_ptr(), raw.len(), session, flags, o, c) })
}

pub fn reject(reason: &str) -> Vec<u8> {
    let r = CString::new(reason).unwrap_or_default();
    encode(|o, c| unsafe { sk_encode_reject(r.as_ptr(), o, c) })
}

pub fn peer_joined(p: &PeerInfo) -> Vec<u8> {
    let r = raw_peer(p);
    encode(|o, c| unsafe { sk_encode_peer_joined(&r, o, c) })
}

pub fn peer_left(p: &PeerInfo) -> Vec<u8> {
    let r = raw_peer(p);
    encode(|o, c| unsafe { sk_encode_peer_left(&r, o, c) })
}

pub fn host_info(host_id: u16) -> Vec<u8> {
    encode(|o, c| unsafe { sk_encode_host(host_id, o, c) })
}

/// A pose re-encoded with the sender's real id, plus its space and root position (for interest).
pub struct Pose {
    pub bytes: Vec<u8>,
    pub space: u32,
    pub pos: [f32; 3],
}

pub fn pose_restamp(d: &[u8], player_id: u16) -> Option<Pose> {
    let mut info = RawPoseInfo::default();
    let bytes = encode(|o, c| unsafe { sk_pose_restamp(d.as_ptr(), d.len(), player_id, &mut info, o, c) });
    (!bytes.is_empty()).then(|| Pose { bytes, space: info.space, pos: [info.x, info.y, info.z] })
}

pub struct Npc {
    pub form_id: u32,
    pub pos: [f32; 3],
}

/// A decoded NPC batch (owned by the C++ side).
pub struct Batch {
    raw: *mut RawBatch,
}

impl Batch {
    pub fn decode(d: &[u8]) -> Option<Batch> {
        let raw = unsafe { sk_batch_decode(d.as_ptr(), d.len()) };
        (!raw.is_null()).then_some(Batch { raw })
    }
    pub fn space(&self) -> u32 {
        unsafe { sk_batch_space(self.raw) }
    }
    pub fn entries(&self) -> Vec<Npc> {
        let n = unsafe { sk_batch_count(self.raw) };
        (0..n)
            .map(|i| {
                let mut e = RawNpc::default();
                unsafe { sk_batch_entry(self.raw, i, &mut e) };
                Npc { form_id: e.form_id, pos: [e.x, e.y, e.z] }
            })
            .collect()
    }
    /// An entry's NpcFlags (`npc_flag`).
    pub fn flags(&self, i: usize) -> u8 {
        unsafe { sk_batch_flags(self.raw, i) }
    }
    /// Clears some of an entry's flags before a re-encode.
    pub fn clear_flags(&mut self, i: usize, mask: u8) {
        unsafe { sk_batch_clear_flags(self.raw, i, mask) }
    }
    pub fn encode_subset(&self, indices: &[u32]) -> Vec<u8> {
        encode(|o, c| unsafe { sk_batch_encode_subset(self.raw, indices.as_ptr(), indices.len(), o, c) })
    }
}

impl Drop for Batch {
    fn drop(&mut self) {
        unsafe { sk_batch_free(self.raw) }
    }
}

pub fn npc_owned(ids: &[u32]) -> Vec<u8> {
    encode(|o, c| unsafe { sk_encode_npc_owned(ids.as_ptr(), ids.len(), o, c) })
}

pub fn decode_spawn(d: &[u8]) -> Option<u32> {
    let mut id = 0;
    (unsafe { sk_decode_spawn(d.as_ptr(), d.len(), &mut id) } != 0).then_some(id)
}

pub fn decode_despawn(d: &[u8]) -> Option<u32> {
    let mut id = 0;
    (unsafe { sk_decode_despawn(d.as_ptr(), d.len(), &mut id) } != 0).then_some(id)
}

pub fn decode_quest_stage(d: &[u8]) -> Option<(u32, u16, u32)> {
    let (mut q, mut s, mut n) = (0, 0, 0);
    (unsafe { sk_decode_quest_stage(d.as_ptr(), d.len(), &mut q, &mut s, &mut n) } != 0).then_some((q, s, n))
}

pub fn quest_stage(quest: u32, stage: u16, seq: u32) -> Vec<u8> {
    encode(|o, c| unsafe { sk_encode_quest_stage(quest, stage, seq, o, c) })
}

/// A mod event re-encoded with the real sender, and its target.
pub fn modevent_restamp(d: &[u8], sender: u16) -> Option<(Vec<u8>, u16)> {
    let mut target = 0u16;
    let bytes = encode(|o, c| unsafe { sk_modevent_restamp(d.as_ptr(), d.len(), sender, &mut target, o, c) });
    (!bytes.is_empty()).then_some((bytes, target))
}

/// NpcState flags (sk::net::NpcFlags).
pub mod npc_flag {
    pub const DEAD: u8 = 1 << 0;
}

/// WorldRef flags (sk::net::WorldRef::Flag).
pub mod world_flag {
    pub const DISABLED: u8 = 1 << 0;
    pub const DESTROYED: u8 = 1 << 1;
    pub const DEAD: u8 = 1 << 2;
    pub const LOADED: u8 = 1 << 3;
    pub const ACTOR: u8 = 1 << 4;
    pub const LOCKED: u8 = 1 << 5;
    pub const TRIGGER: u8 = 1 << 6; // a trigger volume (what's inside it is each game's own)
}

/// A reference as one game has it (kWorldState); positions in game units, quantised to 8.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct WorldRef {
    pub form: u32,
    pub flags: u8,
    pub open: u8,      // 0 none, 1 open, 2 opening, 3 closed, 4 closing
    pub pose: u32,     // its 3D's settled pose (0: none, or still moving)
    pub furniture: u32, // an actor's furniture
    pub pos: [f32; 3],
    pub name: String,  // only the first time a game reports it
}

/// One game's report of the story's state in its world (divergence detection).
#[derive(Clone, Debug, Default)]
pub struct WorldState {
    pub seq: u32,
    pub space: u32,
    pub controls: u8, // WorldState::Controls bits: move, look, fight, activate, jump, sneak, menu, pov
    pub essential: bool,
    pub health: f32,
    pub refs: Vec<WorldRef>,
    pub quests: Vec<(u32, u16)>,
}

/// kWorldWatch: references the story has touched (each game adds them to what it reports).
pub fn world_watch(refs: &[u32]) -> Vec<u8> {
    encode(|o, c| unsafe { sk_encode_world_watch(refs.as_ptr(), refs.len(), o, c) })
}

pub fn decode_world_state(d: &[u8]) -> Option<WorldState> {
    let raw = unsafe { sk_world_decode(d.as_ptr(), d.len()) };
    if raw.is_null() {
        return None;
    }
    let mut info = RawWorldInfo::default();
    unsafe { sk_world_get_info(raw, &mut info) };
    let mut s = WorldState { seq: info.seq, space: info.space, controls: info.controls, essential: info.essential != 0, health: info.health, ..Default::default() };
    for i in 0..info.refs {
        let mut r = RawWorldRef { form: 0, flags: 0, open: 0, pose: 0, furniture: 0, x: 0.0, y: 0.0, z: 0.0, name: [0; 64] };
        if unsafe { sk_world_ref_at(raw, i, &mut r) } != 0 {
            s.refs.push(WorldRef { form: r.form, flags: r.flags, open: r.open, pose: r.pose, furniture: r.furniture, pos: [r.x, r.y, r.z], name: cstr(&r.name) });
        }
    }
    for i in 0..info.quests {
        let (mut q, mut st) = (0u32, 0u16);
        if unsafe { sk_world_quest_at(raw, i, &mut q, &mut st) } != 0 {
            s.quests.push((q, st));
        }
    }
    unsafe { sk_world_free(raw) };
    Some(s)
}

/// A game's report, encoded as a game would send it (tests).
pub fn world_state(s: &WorldState) -> Vec<u8> {
    let info = RawWorldInfo { seq: s.seq, space: s.space, controls: s.controls, essential: s.essential as u8, health: s.health, refs: s.refs.len(), quests: s.quests.len() };
    let refs: Vec<RawWorldRef> = s
        .refs
        .iter()
        .map(|r| {
            let mut raw = RawWorldRef { form: r.form, flags: r.flags, open: r.open, pose: r.pose, furniture: r.furniture, x: r.pos[0], y: r.pos[1], z: r.pos[2], name: [0; 64] };
            fill(&mut raw.name, &r.name);
            raw
        })
        .collect();
    let quests: Vec<u32> = s.quests.iter().map(|q| q.0).collect();
    let stages: Vec<u16> = s.quests.iter().map(|q| q.1).collect();
    encode(|o, c| unsafe { sk_encode_world_state(&info, refs.as_ptr(), quests.as_ptr(), stages.as_ptr(), o, c) })
}

pub enum Event {
    Connect(Peer),
    Disconnect(Peer),
    Receive(Peer, Vec<u8>),
    Raw(String, u16, Vec<u8>), // a rendezvous datagram on the game socket: from address, port
}

/// (r933, 21 Dec) `SK_NET_KEEPALIVE` (default on; 0: off, as before): while the server's main loop is in a long pass, a thread services
/// its network. The transport gives a connection up after 3 to 8 s of silence, on both ends (net/src/Transport.cpp), and one thread did
/// both the work and the network: a 6 s pass at the first join lost the host's connection. Only the transport is served there (acks,
/// pings, the socket's buffer); what arrives waits in the C layer's queue (sknet_c.cpp `queue`) and the main loop takes it at its next
/// pass, in order, as if it had just come in. No rule runs on the thread.
fn keepalive_on() -> bool {
    std::env::var("SK_NET_KEEPALIVE").map_or(true, |v| v != "0") // (r933, 21 Dec) SK_NET_KEEPALIVE: on by default, =0 off
}

/// (r1060, 12-26) `SK_START_BACKLOG_DROPPED` default on; `0`: the asks of the games that came while the server started are all answered, as before.
pub fn start_backlog_dropped() -> bool {
    std::env::var("SK_START_BACKLOG_DROPPED").map_or(true, |v| v != "0") // (r1060, 26 Dec) on by default, =0 off
}

/// How long the main loop may leave the network alone before the thread services it, and how often it then does (ms).
const KEEPALIVE_AFTER_MS: u64 = 100;
const KEEPALIVE_EVERY_MS: u64 = 50;

/// The C host, one user at a time: ENet is not thread-safe, so every call goes through `with`.
struct Shared {
    raw: std::sync::Mutex<*mut RawHost>,
    born: std::time::Instant,
    /// when the main loop last serviced it (ms since `born`)
    served: std::sync::atomic::AtomicU64,
    stop: std::sync::atomic::AtomicBool,
    /// how many times the thread serviced it
    kept: std::sync::atomic::AtomicU64,
}
// SAFETY: the pointer is only used under the mutex (`with`), and freed after the thread has ended (`Host::drop`).
unsafe impl Send for Shared {}
unsafe impl Sync for Shared {}

impl Shared {
    fn with<R>(&self, f: impl FnOnce(*mut RawHost) -> R) -> R {
        f(*self.raw.lock().unwrap_or_else(|e| e.into_inner()))
    }
    fn ms(&self) -> u64 {
        self.born.elapsed().as_millis() as u64
    }
}

/// `SK_RELAY_ONCE` (default on; `0`: each receiver its own send), see `Host::send_many`.
pub fn relay_once_on() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var("SK_RELAY_ONCE").map_or(true, |v| v.trim() != "0")) // (r941, 12-22)
}

/// The ENet host (C++ Transport).
pub struct Host {
    c: std::sync::Arc<Shared>,
    keeper: Option<std::thread::JoinHandle<()>>,
    /// The resume outbox (docs/design/delivery.md; server `--delivery`): every reliable send is recorded per peer.
    pub outbox: Option<crate::outbox::Outbox>,
    born: std::time::Instant,
}

impl Host {
    fn over(raw: *mut RawHost, keep: bool) -> Host {
        use std::sync::atomic::{AtomicBool, AtomicU64, Ordering::Relaxed};
        let born = std::time::Instant::now();
        let c = std::sync::Arc::new(Shared { raw: std::sync::Mutex::new(raw), born, served: AtomicU64::new(0), stop: AtomicBool::new(false), kept: AtomicU64::new(0) });
        let keeper = (keep && !crate::journal::replaying()).then(|| {
            let c = c.clone();
            std::thread::spawn(move || {
                while !c.stop.load(Relaxed) {
                    std::thread::sleep(std::time::Duration::from_millis(KEEPALIVE_EVERY_MS));
                    let served = c.served.load(Relaxed); // (0: the main loop has not begun; a server still starting answers nobody, as before)
                    if served != 0 && c.ms().saturating_sub(served) >= KEEPALIVE_AFTER_MS {
                        c.with(|raw| unsafe { sk_service(raw, 0) });
                        c.kept.fetch_add(1, Relaxed);
                    }
                }
            })
        });
        Host { c, keeper, outbox: None, born }
    }
    /// (r933) How many times the keep-alive thread serviced the network in the main loop's place.
    pub fn kept_alive(&self) -> u64 {
        self.c.kept.load(std::sync::atomic::Ordering::Relaxed)
    }
    pub fn listen(port: u16, max_peers: usize) -> Option<Host> {
        let raw = unsafe { sk_listen(port, max_peers) };
        (!raw.is_null()).then(|| Host::over(raw, keepalive_on()))
    }
    /// (r1060) Opens the port anew, before the first `service`: whatever came in while the server was starting is dropped with the old socket.
    /// A game asks again every 5 s from a new port, so the old asks are nobody's; answered, each holds one of the `max_peers` places for
    /// ENet's 30 s. 469a, lever-pull: 16 s of start, three games, eight places: serving, and nobody could join for 32 s more. A game's
    /// ask under way is sent again by its transport within a second. False: the port could not be opened again (nothing listens now).
    pub fn reopen(&mut self, port: u16, max_peers: usize) -> bool {
        assert_eq!(self.c.served.load(std::sync::atomic::Ordering::Relaxed), 0, "reopen is for a host never serviced");
        let mut raw = self.c.raw.lock().unwrap_or_else(|e| e.into_inner());
        let new = unsafe {
            sk_free(*raw);
            sk_listen(port, max_peers)
        };
        *raw = new;
        !new.is_null()
    }
    /// A client host connecting to a server (a headless bot joining like a game).
    pub fn connect(addr: &str, port: u16) -> Option<Host> {
        let a = CString::new(addr).ok()?;
        let raw = unsafe { sk_connect(a.as_ptr(), port) };
        (!raw.is_null()).then(|| Host::over(raw, false))
    }
    /// Pumps the network for up to `timeout_ms` and returns what happened, in order.
    pub fn service(&mut self, timeout_ms: u32) -> Vec<Event> {
        let mut out = Vec::new();
        let outbox = &mut self.outbox;
        self.c.with(|raw| {
            unsafe { sk_service(raw, timeout_ms) };
            let mut e = RawEvent { kind: 0, peer: 0, data: std::ptr::null(), len: 0, addr: [0; 64], addr_port: 0 };
            while unsafe { sk_next_event(raw, &mut e) } != 0 {
                // SAFETY: valid until the next sk_next_event; copied here.
                let data = || if e.len == 0 { Vec::new() } else { unsafe { std::slice::from_raw_parts(e.data, e.len) }.to_vec() };
                if let (1, Some(o)) = (e.kind, outbox.as_mut()) {
                    o.connected(e.peer);
                }
                out.push(match e.kind {
                    1 => Event::Connect(e.peer),
                    2 => Event::Disconnect(e.peer),
                    4 => Event::Raw(cstr(&e.addr), e.addr_port, data()),
                    _ => Event::Receive(e.peer, data()),
                });
            }
        });
        self.c.served.store(self.c.ms().max(1), std::sync::atomic::Ordering::Relaxed);
        out
    }
    pub fn send(&mut self, peer: Peer, channel: u8, d: &[u8]) {
        if channel == channel::RELIABLE {
            let now = self.born.elapsed().as_secs_f64();
            if let Some(o) = self.outbox.as_mut() {
                o.sent(peer, d, now);
            }
        }
        if !crate::journal::replaying() { self.c.with(|raw| unsafe { sk_send(raw, peer, channel, d.as_ptr(), d.len()) }) }
    }
    /// (r949, `SK_RELAY_ONCE`) One pose to every player who sees it: the host's lock taken once and one packet shared, not a lock, a copy and a
    /// packet each. The same messages in the same order. Suite scale (22 Dec): two thirds of the loop's work at 200 bots was this relay
    /// (out/reports/r949/scale.sample). For the unreliable channels: the outbox does not hear of it.
    pub fn send_many(&mut self, peers: &[Peer], channel: u8, d: &[u8]) {
        debug_assert!(channel != channel::RELIABLE);
        if !relay_once_on() {
            return peers.iter().for_each(|&p| self.send(p, channel, d));
        }
        if !peers.is_empty() && !crate::journal::replaying() {
            self.c.with(|raw| unsafe { sk_send_many(raw, peers.as_ptr(), peers.len(), channel, d.as_ptr(), d.len()) })
        }
    }
    /// A send that is not recorded in the outbox (the outbox's own replays).
    pub fn send_unrecorded(&mut self, peer: Peer, channel: u8, d: &[u8]) {
        if !crate::journal::replaying() { self.c.with(|raw| unsafe { sk_send(raw, peer, channel, d.as_ptr(), d.len()) }) }
    }
    pub fn broadcast(&mut self, channel: u8, d: &[u8], except: Peer) {
        if channel == channel::RELIABLE {
            let now = self.born.elapsed().as_secs_f64();
            if let Some(o) = self.outbox.as_mut() {
                o.broadcast(except, d, now);
            }
        }
        if !crate::journal::replaying() { self.c.with(|raw| unsafe { sk_broadcast(raw, channel, d.as_ptr(), d.len(), except) }) }
    }
    /// Seconds on the outbox's clock (for `Outbox::disconnected`).
    pub fn clock(&self) -> f64 {
        self.born.elapsed().as_secs_f64()
    }
    pub fn disconnect(&mut self, peer: Peer) {
        if !crate::journal::replaying() { self.c.with(|raw| unsafe { sk_disconnect(raw, peer) }) }
    }
    pub fn flush(&mut self) {
        if !crate::journal::replaying() { self.c.with(|raw| unsafe { sk_flush(raw) }) }
    }
    pub fn rtt_ms(&self, peer: Peer) -> u32 {
        self.c.with(|raw| unsafe { sk_rtt_ms(raw, peer) })
    }
    /// A plain datagram from the game socket (rendezvous traffic).
    pub fn send_raw(&mut self, addr: &str, port: u16, d: &[u8]) {
        let a = CString::new(addr).unwrap_or_default();
        if !crate::journal::replaying() { self.c.with(|raw| unsafe { sk_send_raw(raw, a.as_ptr(), port, d.as_ptr(), d.len()) }) }
    }
}

impl Drop for Host {
    fn drop(&mut self) {
        self.c.stop.store(true, std::sync::atomic::Ordering::Relaxed);
        if let Some(k) = self.keeper.take() {
            let _ = k.join(); // (the last user of the pointer but us)
        }
        self.c.with(|raw| if !raw.is_null() { unsafe { sk_free(raw) } }) // (null: `reopen` failed)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_headless_bot_speaks_like_a_game() {
        let h = hello("bot0001", 3, false);
        let d = decode_hello(&h).expect("a hello");
        assert_eq!((d.name.as_str(), d.runtime, d.request_host, d.protocol), ("bot0001", 3, false, protocol_version()));
        assert_eq!(d.build, build_id());
        let p = OutPose { tick: 45, space: 0x3C, pos: [21500.0, -46000.0, -120.5], yaw: 1.5, ..Default::default() };
        let r = pose_restamp(&pose(&p), 9).expect("a pose the server relays");
        assert_eq!(r.space, 0x3C);
        assert!((r.pos[0] - 21500.0).abs() < 1.0 && (r.pos[1] + 46000.0).abs() < 1.0 && (r.pos[2] + 120.5).abs() < 1.0, "{:?}", r.pos);
        let w = welcome(7, &[], 1, false, false);
        assert_eq!(decode_welcome_id(&w), Some(7));
        assert_eq!(decode_welcome_id(&r.bytes), None, "a pose is not a welcome");
    }

    #[test]
    fn round_trips_through_the_cpp_codec() {
        let peers = vec![PeerInfo { id: 3, name: "Lydia".into(), runtime: 3 }];
        let w = welcome(7, &peers, 0xDEADBEEF_CAFEF00D, true, false);
        assert!(!w.is_empty());
        assert_eq!(peek_type(&w), Some(2)); // kWelcome
        let q = quest_stage(0x0003372B, 20, 9);
        assert_eq!(peek_type(&q), Some(msg::QUEST_STAGE));
        assert_eq!(decode_quest_stage(&q), Some((0x0003372B, 20, 9)));
        assert!(is_net_id(0xFE01_0001) && !is_net_id(0x0001_348A));
        assert!(decode_hello(&q).is_none(), "a quest stage is not a hello");
    }

    #[test]
    fn message_type_constants_match_cpp() {
        // Each constant is checked by encoding the message on the C++ side and peeking its type.
        assert_eq!(peek_type(&quest_stage(1, 1, 1)), Some(msg::QUEST_STAGE));
        assert_eq!(peek_type(&npc_owned(&[1])).is_some(), true);
        assert!(protocol_version() >= 8);
        let info = server_info(&ServerInfo { name: "Riverwood Co-op".into(), campaign: "riverwood".into(), players: 2, max_players: 8, password: true, game_port: 7777 });
        assert_eq!(peek_type(&info), Some(msg::INFO_REQUEST + 1)); // kServerInfo answers kInfoRequest
        assert_eq!(peek_type(&world_watch(&[0x0006CF54])), Some(msg::WORLD_WATCH));
    }

    #[test]
    fn world_state_round_trips() {
        let wall = WorldRef { form: 0x0006CF54, flags: world_flag::LOADED, pose: 0xDEADBEEF, pos: [14990.0, -83297.0, 9000.0], name: "Tower".into(), ..Default::default() };
        let s = WorldState { seq: 3, space: 0x3C, controls: 0b11, essential: true, health: 0.5, refs: vec![wall], quests: vec![(0x000D0593, 40)] };
        let b = world_state(&s);
        assert_eq!(peek_type(&b), Some(msg::WORLD_STATE));
        let back = decode_world_state(&b).unwrap();
        assert_eq!((back.seq, back.controls, back.essential, back.quests.clone()), (3, 0b11, true, vec![(0x000D0593, 40)]));
        assert_eq!(back.refs[0].pose, 0xDEADBEEF);
        assert_eq!(back.refs[0].pos, [14992.0, -83296.0, 9000.0], "quantised to 8 units");
        assert_eq!(back.refs[0].name, "Tower");
        assert!(decode_world_state(&b[..b.len() - 1]).is_none() && decode_world_state(&world_watch(&[1])).is_none());
    }
}

/// An engine command's argument (PLAN M1): what the client passes to the native it calls.
#[derive(Clone, Debug, PartialEq)]
pub enum CmdArg {
    None,
    Int(i32),
    Float(f32),
    Bool(bool),
    Str(String),
    Form(u32, String), // the form and its Papyrus type
}

#[repr(C)]
struct RawCmdArg {
    kind: u8,
    i: i32,
    f: f32,
    form: u32,
    str_: *const c_char,
}

/// kEngineCmd: server -> the client that should carry out a quest script's engine call.
pub fn engine_cmd(seq: u32, quest: u32, native: &str, target: u32, alias: i32, args: &[CmdArg]) -> Vec<u8> {
    let texts: Vec<std::ffi::CString> = args
        .iter()
        .map(|a| match a {
            CmdArg::Str(t) | CmdArg::Form(_, t) => std::ffi::CString::new(t.replace('\0', "")).unwrap_or_default(),
            _ => std::ffi::CString::default(),
        })
        .collect();
    let raw: Vec<RawCmdArg> = args
        .iter()
        .zip(&texts)
        .map(|(a, t)| {
            let (kind, i, f, form) = match a {
                CmdArg::None => (0, 0, 0.0, 0),
                CmdArg::Int(v) => (1, *v, 0.0, 0),
                CmdArg::Float(v) => (2, 0, *v, 0),
                CmdArg::Bool(v) => (3, *v as i32, 0.0, 0),
                CmdArg::Str(_) => (4, 0, 0.0, 0),
                CmdArg::Form(v, _) => (5, 0, 0.0, *v),
            };
            RawCmdArg { kind, i, f, form, str_: t.as_ptr() }
        })
        .collect();
    let name = std::ffi::CString::new(native).unwrap_or_default();
    encode(|o, c| unsafe { sk_encode_engine_cmd(seq, quest, name.as_ptr(), target, alias, raw.as_ptr(), raw.len(), o, c) })
}

#[repr(C)]
struct RawVoteProposal {
    question: [c_char; 256],
    options: [[c_char; 128]; 16],
    count: u8,
    long_vote: u8,
}

/// A party member's proposal (kVoteOpen from a client): question, options, long (60 s) or short.
pub fn decode_vote_proposal(d: &[u8]) -> Option<(String, Vec<String>, bool)> {
    let mut raw = RawVoteProposal { question: [0; 256], options: [[0; 128]; 16], count: 0, long_vote: 0 };
    if unsafe { sk_decode_vote_open(d.as_ptr(), d.len(), &mut raw) } == 0 {
        return None;
    }
    Some((cstr(&raw.question), raw.options[..raw.count as usize].iter().map(|o| cstr(o)).collect(), raw.long_vote != 0))
}

pub fn vote_open(id: u32, question: &str, options: &[String], candidates: &[usize], seconds: f32, tiebreak: bool) -> Vec<u8> {
    let q = std::ffi::CString::new(question.replace('\0', "")).unwrap_or_default();
    let opts: Vec<std::ffi::CString> = options.iter().map(|o| std::ffi::CString::new(o.replace('\0', "")).unwrap_or_default()).collect();
    let ptrs: Vec<*const c_char> = opts.iter().map(|o| o.as_ptr()).collect();
    let cands: Vec<u8> = candidates.iter().map(|&c| c as u8).collect();
    encode(|o, c| unsafe { sk_encode_vote_open(id, q.as_ptr(), ptrs.as_ptr(), ptrs.len(), cands.as_ptr(), cands.len(), seconds, tiebreak as i32, o, c) })
}

/// (vote id, ranking, locked)
pub fn decode_vote_ballot(d: &[u8]) -> Option<(u32, Vec<usize>, bool)> {
    let (mut id, mut ranking, mut n, mut locked) = (0u32, [0u8; 16], 0u8, 0u8);
    if unsafe { sk_decode_vote_ballot(d.as_ptr(), d.len(), &mut id, ranking.as_mut_ptr(), &mut n, &mut locked) } == 0 {
        return None;
    }
    Some((id, ranking[..n as usize].iter().map(|&r| r as usize).collect(), locked != 0))
}

pub fn vote_status(id: u32, seconds: f32, locked: &[u16], voters: u16) -> Vec<u8> {
    encode(|o, c| unsafe { sk_encode_vote_status(id, seconds, locked.as_ptr(), locked.len(), voters, o, c) })
}

pub fn vote_result(id: u32, option: usize, by_dice: bool, summary: &str) -> Vec<u8> {
    let s = std::ffi::CString::new(summary.replace('\0', "")).unwrap_or_default();
    encode(|o, c| unsafe { sk_encode_vote_result(id, option as u8, by_dice as i32, s.as_ptr(), o, c) })
}

/// kLoadOrder: the plugins the server's form ids are numbered by (sent at join).
pub fn load_order(plugins: &[String]) -> Vec<u8> {
    let names: Vec<std::ffi::CString> = plugins.iter().map(|p| std::ffi::CString::new(p.replace('\0', "")).unwrap_or_default()).collect();
    let ptrs: Vec<*const c_char> = names.iter().map(|n| n.as_ptr()).collect();
    encode(|o, c| unsafe { sk_encode_load_order(ptrs.as_ptr(), ptrs.len(), o, c) })
}

/// kAppearance from a player, stamped with who it is (None if malformed).
pub fn appearance_restamp(d: &[u8], sender: u16) -> Option<Vec<u8>> {
    let bytes = encode(|o, c| unsafe { sk_appearance_restamp(d.as_ptr(), d.len(), sender, o, c) });
    (!bytes.is_empty()).then_some(bytes)
}

/// kDecisions: the stage fragments of story choices (the games hold them back until the party has chosen).
pub fn decisions(fragments: &[(u32, u16, String)]) -> Vec<u8> {
    let quests: Vec<u32> = fragments.iter().map(|f| f.0).collect();
    let stages: Vec<u16> = fragments.iter().map(|f| f.1).collect();
    let names: Vec<std::ffi::CString> = fragments.iter().map(|f| std::ffi::CString::new(f.2.replace('\0', "")).unwrap_or_default()).collect();
    let ptrs: Vec<*const c_char> = names.iter().map(|n| n.as_ptr()).collect();
    encode(|o, c| unsafe { sk_encode_decisions(quests.as_ptr(), stages.as_ptr(), ptrs.as_ptr(), ptrs.len(), o, c) })
}
