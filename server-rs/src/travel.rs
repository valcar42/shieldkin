//! Party travel (docs/design/party-travel.md): fast travel to a discovered map marker, or a hired carriage between hold capitals, as
//! one **server-decided party action** that is the same on every screen. One player proposes; the server checks it and grants it;
//! every game in the party moves its own player to the destination behind a fade (a step apart by player id); the world clock (when
//! on) moves once, here, never per game. `--party-travel` turns it on (off: the namespace is dropped, nothing is answered).
//!
//! Rules (the coordinator's defaults, 2026-11-20; flagged in the design doc for the user to overrule):
//! - a destination must be one **the party** has discovered (a map marker some member's map can travel to: the games report their
//!   map's markers in `seen`; the server keeps the union as a fact in the ledger, `travelmk`), except a carriage's: a hold capital
//!   any of the nine (as the drivers offer them), boarded within `STOP_RANGE` of a carriage (`CAPITALS`) whose city the party discovered;
//! - refused while any member is in combat (`seen`'s flag, fresher than `SEEN_STALE`), while a party vote is open, while another
//!   travel is in flight (`busy`: exactly one of simultaneous proposals wins, every game is told only the winner), within
//!   `COOLDOWN` of the last, and in a Realm only the asker moves (no party, no clock);
//! - **exactly once**: every grant is a `travel` line in the ledger with an id; each game acks (`done`) and the ack is a `travelack`
//!   line. A member who was away or dropped mid-travel and comes back within `REPLAY_SECS` is sent the travel again (`replay` 1),
//!   and a game that has it already (by id, or standing at the destination) just acks. The clock never moves on a replay.
//!
//! Game -> server (ModEvents in `shieldkin.travel`, answered here, never relayed):
//!   seen  "<combat 0|1> <space hex|0> <cell hex|0> <x> <y> <markers> [<speedmult> <scale>]"   stream, every few s and on change;
//!                                                                    markers as pstate's mk= (`<form hex>:<flags>,..`, flags 1 shown
//!                                                                    2 can travel; `-` none; `=` unchanged since the last); the
//!                                                                    player's SpeedMult and scale for the trip's time (absent: 100, 1)
//!   ask   "<req> map <dest hex> [g=<space hex>,<x>,<y>] [via=<capital marker hex>]"   fast travel to a map marker (`via`: a carriage
//!                                                                    plan, round 276: the capital it rides on to from there)
//!   ask   "<req> cart <dest hex> <stop hex> [g=..]"                     a carriage from the capital `stop` to the capital `dest`
//!                                                                    (both named by the capital's map marker); `g=`: the asker's
//!                                                                    objective (the pilot's goal), for the straggler rule; anything
//!                                                                    else after is ignored
//!   done  "<tid>"                                                    arrived (or had it already)
//!   **The server holds the places** (`Places`, `CAPITALS`): a map marker's position and space come from the game data's world export
//!   (world.txt's placed MapMarker references), a capital's carriage drop point from `CAPITALS`; a game names only an id. An id the
//!   server does not know is refused (`unknown`; `unseeded` when no world data is loaded for map markers), so a modified game cannot
//!   send the party anywhere but a real marker the party discovered or a real carriage destination.
//! Server -> game:
//!   deny  "<req> <why> <detail|->"   why: combat vote busy cooldown unknown nostop unseeded bad bounce (`<marker hex>,<landing>,<nearest>`: round 412,
//!                                    BOUNCE_MARGIN) setback (`<member>,<distance>`: the
//!                                    trip would take that member, within WALK_RANGE of the objective, farther from it) turnback
//!                                    (`<tid>,<distance>[,<space hex>,<x>,<y>]`: another objective than trip tid's, within
//!                                    OBJECTIVE_HOLD of it, landing that far from trip tid's objective; then the party's objective,
//!                                    Tamriel's frame, for the refused member to follow: round 212)
//! A carriage driver's destination line (CARRIAGE_LINES) said in a party conversation is a cart trip the server grants itself
//! (`on_line`, called by main.rs's flush_talk; req `l<conv>-<step>` in a refusal to the talker): the line's script does not run.
//!   go    "<tid> <map|cart> <dest hex> <by id> <hours> <dx> <dy> <dz> <dspace hex> <replay 0|1> [land=<id>:<x>,<y>,<z>;..]"
//!         `land=` (mq-run round 145, `--no-party-land` drops it): where each member's game sets its player down, a spot the server
//!         checked on its navmesh (landspot.rs: the marker's linked arrival heading or the marker, the nearest stretch of walkable
//!         ground, every member SPREAD apart); every game is told every member's spot. Absent (no navmesh there, the switch off, an
//!         old server): the marker, as before. A game that has no spot of its own lands at the marker.
//! Kinds (docs/design/delivery.md): `seen` a stream (latest wins); `ask`/`deny` an event to one; `go` a **fact** (ledgered, replayed to a
//! returning member until it acks, held by the game until its player is free); `done` an event (idempotent).

use std::collections::{BTreeMap, BTreeSet};
use std::fs::OpenOptions;
use std::io::Write;
use std::path::PathBuf;

pub const NS: &str = "shieldkin.travel";
/// A `seen` older than this does not count (for combat).
pub const SEEN_STALE: f64 = 20.0;
/// A travel nobody has finished acking is closed after this long (a game that never acks is sent it again when it comes back).
pub const INFLIGHT_SECS: f64 = 90.0;
/// After a travel, the next proposal waits this long.
pub const COOLDOWN: f64 = 5.0;
/// A member who comes back this soon after a travel it missed is sent it; later, it stays where its save put it (the door rejoin's job).
pub const REPLAY_SECS: f64 = 600.0;
/// A carriage is boarded within this many units of its stop (the capital's drop point by the stables, where the driver waits).
pub const STOP_RANGE: f64 = 4000.0;
/// The trip's game time, the engine's rule (PlayerCharacter's fast travel 0x1406BE070, SkyrimVR 1.4.15): the path length to the
/// destination (0x140485760: the summed 3D lengths of a path search's points; no path: 0 s) over `FAST_TRAVEL_SPEED_MULT` x the
/// traveller's speed is the trip's seconds, and the calendar moves by seconds x timescale (0x1405AD8F0: hours += s * timescale / 3600).
/// The speed is the actor's speed vfunc (+0x780 = 0x1405F5E60 with the walk index): its movement type's forward walk x its reference
/// scale x SpeedMult / 100; for a player that is NPC_Default_MT's (MOVT 0003580D, SPED) forward walk 80.10 at scale 1, SpeedMult 100.
/// The path is the server's navmesh route (all.sknav) when it has one; without one, the straight distance (the path's lower bound).
pub const FAST_TRAVEL_SPEED_MULT: f64 = 1.0; // fFastTravelSpeedMult (Skyrim.esm GMST)
pub const WALK_SPEED: f64 = 80.10;
/// (a cap against a bad route: the engine has none, but no trip in Skyrim's Tamriel comes near it at the default timescale)
pub const MAX_HOURS: f64 = 48.0;
/// an unknown start, or one in another space than the destination (an interior with no way out over the load doors known here;
/// with one, the trip runs from the interior's exterior door: `exit_path`)
pub const OTHER_HOURS: f64 = 2.0;
/// The bounds of a traveller's speed factor (scale x SpeedMult / 100) the server accepts from a game's `seen`: a modified game cannot
/// make the party's clock stand still (a huge factor) or run for days (a tiny one); the engine's own range for players is well inside.
pub const SPEED_MIN: f64 = 0.25;
pub const SPEED_MAX: f64 = 4.0;

/// The MapMarker static (STAT 00000010): a placed reference of it is a map marker.
pub const MAP_MARKER_BASE: u32 = 0x10;
/// Tamriel (WRLD 0000003C) and the cities' own worldspaces that share its coordinates (their map markers stand in them): Whiterun,
/// Riften, Windhelm, Markarth, Solitude. Distances and hours are measured in Tamriel's frame.
pub const TAMRIEL: u32 = 0x3C;
pub const TAMRIEL_CITIES: [u32; 5] = [0x1A26F, 0x16BB4, 0x1691D, 0x16D71, 0x37EDF];

/// A worldspace in the frame trips are measured in (a city's: Tamriel's).
pub fn root_space(s: u32) -> u32 {
    if TAMRIEL_CITIES.contains(&s) {
        TAMRIEL
    } else {
        s
    }
}

/// A hold capital the carriages go to (Skyrim.esm; DialogueCarriageSystem 00017F01's CarriageSystemScript destination properties):
/// its map marker (what the party must have discovered, or the asker's map show), the reference the carriage drops its riders at (an
/// XMarkerHeading by the stables for the five with a driver; the map marker itself for the four without), where that stands (Tamriel),
/// and whether a carriage leaves from there (a driver waits by the drop point).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Capital {
    pub marker: u32,
    pub drop: u32,
    pub pos: [f64; 3],
    pub stop: bool,
}

pub const CAPITALS: [Capital; 9] = [
    Capital { marker: 0x162CE, drop: 0x108D8D, pos: [17412.5, -11381.7, -4735.9], stop: true },  // Whiterun
    Capital { marker: 0x4D0F4, drop: 0xB09FF, pos: [-73699.7, 99757.7, -10873.4], stop: true },  // Solitude
    Capital { marker: 0x1C390, drop: 0xB0A00, pos: [172723.1, -91017.9, 11103.4], stop: true },  // Riften
    Capital { marker: 0x1C38A, drop: 0xB09FE, pos: [-170421.0, 5679.7, -4064.7], stop: true },   // Markarth
    Capital { marker: 0x38436, drop: 0xB0EF6, pos: [135070.2, 25509.2, -12561.4], stop: true },  // Windhelm
    Capital { marker: 0x1773A, drop: 0x1773A, pos: [30808.0, 106138.0, -13921.0], stop: false }, // Dawnstar
    Capital { marker: 0x17760, drop: 0x17760, pos: [-30296.0, -86284.0, -3107.0], stop: false }, // Falkreath
    Capital { marker: 0x177B0, drop: 0x177B0, pos: [-38640.0, 66734.0, -13244.0], stop: false }, // Morthal
    Capital { marker: 0x177EF, drop: 0x177EF, pos: [109208.0, 102864.0, -9013.0], stop: false }, // Winterhold
];

pub fn capital(marker: u32) -> Option<&'static Capital> {
    CAPITALS.iter().find(|c| c.marker == marker)
}

/// "Within walking range" of an objective: a walk this short (straight, one space) the pilot walks rather than asks for a trip
/// (pilot_travel.py PILOT_TRAVEL_FAR's default).
pub const WALK_RANGE: f64 = 20000.0;

/// (mq-run round 276, `SK_TRAVEL_SETBACK`, default on; 0: off) The setback margin: a trip asked for an objective (`g=`) that would land
/// any member more than this much farther from it (straight line, Tamriel's frame, the walk inside counted) than they stand now is
/// refused (`setback`), wherever the party is: one walking range is the most a trip may cost anyone. batch-1203-0647 leg 08 trip 8: the
/// members stood 20921 from the goal (921 past WALK_RANGE, so the old rule did not hold it) and Bjorn's game flew them to Whiterun,
/// about 146,000 farther. A carriage plan (`via=<capital marker>`: a flight to a carriage city to ride on to that capital) is measured by
/// where its ride ends, and only when that ride ends `VIA_WALK` or more from every member (the client's ViaFarOnly rule, here).
/// Straight lines, not routes: a route across the province is a search of 30 s or more (round 253/254), too dear per ask.
pub const SETBACK_MARGIN: f64 = 20000.0;
/// (round 276) a carriage plan's ride must end at least this far from every member (Travel.cpp kViaWalk): nearer, they walk.
pub const VIA_WALK: f64 = 40000.0;
/// (round 276) a game's report of its own discovery (state class `mark`) is taken only from a player out in the marker's worldspace
/// within this distance of it (game units: the engine reveals a marker as the player comes near; a generous bound for a report sent
/// a moment later, while running).
pub const MARK_NEAR: f64 = 8192.0;
/// (round 276) the campaign's starting set: every game's map as it first reports it within this long of the first report (the clean
/// save every game loaded); after it, only validated discoveries and the story's AddToMap(true) add to it.
pub const SEED_WINDOW: f64 = 120.0;

/// (mq-run round 412, `SK_TRAVEL_BOUNCE`, default on; 0: off) The bounce rule: the server keeps the trail of the trips it granted for
/// one objective (`g=`, the same one within WALK_RANGE): the markers the party left by a trip, and the nearest landing a trip gave it
/// (a carriage plan counted where its ride ends, as `sets_back` counts it). A trip for that objective back to a marker the party left
/// by a trip, or to a landing more than BOUNCE_MARGIN farther from it than that nearest one, is refused (`bounce
/// <marker>,<its landing's distance>,<the nearest so far>`), whichever game asks and whatever plan it names. The trail ends when a
/// trip is granted for another objective or for none (a human's map pick, a carriage line), when a member reaches the objective
/// (REACHED), and OBJECTIVE_HOLD after the last trip granted for it; it is not kept over a restart.
/// batch-1207-0256 leg 5c: Ustengrav's door the objective, the games' chooser alternated Whiterun's marker ("for the carriage") and
/// Solitude Military Camp's (nearer by the line): 164 trips in 36 minutes, never nearer than 58996, each one granted (no setback: each
/// flight was either nearer, or a carriage plan).
pub const BOUNCE_MARGIN: f64 = 20000.0;

pub fn bounce_on() -> bool {
    std::env::var("SK_TRAVEL_BOUNCE").map_or(true, |v| v != "0")
}

/// The trips granted for one objective (the bounce rule).
#[derive(Debug, Clone)]
struct Trail {
    space: u32,
    gx: f64,
    gy: f64,
    /// the nearest a granted trip's landing (or its plan's ride) came to the objective
    best: f64,
    /// the markers (a carriage's drop as its capital's marker) the party left by a trip
    left: BTreeSet<u32>,
    here: Option<u32>,
    at: f64,
}

pub fn setback_on() -> bool {
    std::env::var("SK_TRAVEL_SETBACK").map_or(true, |v| v != "0")
}

/// (round 276, `SK_PARTY_MARKS=1`; unset or 0: the old union of every `seen`) the party's discovered set is a campaign fact: seeded
/// from the games' first maps, grown by validated discoveries (state class `mark`), told to every game.
/// Default ON since r874 (12-20), with the client's `[Experimental] PartyMarks` turned on together (a game reports a discovery only with
/// it): batch-1220-0958 (98047307) showed the feature working in game (all three games AddToMap, the trip granted, all arrived); the
/// scene's own marker was already in its checkpoint's ledger, fixed in r874. `SK_PARTY_MARKS=0` is the off-switch.
pub fn party_marks_on() -> bool {
    party_marks(true)
}
/// (round 281) the switch with the server's `--party-marks` flag (a gym scene's `server_flags`, which cannot set an env): the env, when
/// set, decides (`SK_PARTY_MARKS=0` stays the off-switch even with the flag); unset: on (r874, 12-20), the flag or not.
pub fn party_marks(_flag: bool) -> bool {
    std::env::var("SK_PARTY_MARKS").map_or(true, |v| v != "0") // (r874, 12-20: default ON)
}
/// The party's objective (the turnback rule): after a trip asked for an objective (`g=`), for this long another member's ask for a
/// different objective that would take the party out of walking range of it is refused, until a member reaches it (`REACHED`) or the
/// one who asked for it asks again. c32594f3's leg 7 (batch-1126-1527): the three pilots' compasses disagreed (one 'Moon Amulet' near
/// Solitude, one Delphine's waypoint far east) and each ask moved the whole party: 118 trips in 47 minutes, Solitude <-> Whiterun.
pub const OBJECTIVE_HOLD: f64 = 600.0;
/// A member this close to the party's objective has reached it: the hold ends.
pub const REACHED: f64 = 3000.0;

/// The capital whose carriage drops its riders at `drop` (CAPITALS' drop point).
pub fn capital_by_drop(drop: u32) -> Option<&'static Capital> {
    CAPITALS.iter().find(|c| c.drop == drop)
}

/// A carriage line's destination reference (CARRIAGE_DESTS), when `info` is one of the drivers' destination lines.
pub fn carriage_line(info: u32) -> Option<u32> {
    let n = CARRIAGE_LINES.iter().find(|l| l.0 == info)?.1;
    CARRIAGE_DESTS.iter().find(|d| d.0 == n).map(|d| d.2)
}

/// CarriageSystemScript's destinations (iDestination -> the property SkipToDestinationSimple fast travels to, and the reference
/// DialogueCarriageSystem 00017F01's VMAD fills it with). Generated from the game's data by tools/re/carriage_lines.py.
pub const CARRIAGE_DESTS: [(u8, &str, u32); 19] = [
    (1, "Whiterun", 0x108D8D),
    (2, "Solitude", 0xB09FF),
    (3, "Markarth", 0xB09FE),
    (4, "Riften", 0xB0A00),
    (5, "Windhelm", 0xB0EF6),
    (6, "Morthal", 0x177B0),
    (7, "Dawnstar", 0x1773A),
    (8, "Falkreath", 0x17760),
    (9, "Winterhold", 0x177EF),
    (10, "DarkwaterCrossing", 0x17732),
    (11, "DragonBridge", 0x17753),
    (12, "Ivarstead", 0x17791),
    (13, "Karthwasten", 0x1779A),
    (14, "Kynesgrove", 0x177A1),
    (15, "OldHroldan", 0x177C3),
    (16, "Riverwood", 0x162A4),
    (17, "Rorikstead", 0x177CC),
    (18, "ShorsStone", 0x177D7),
    (19, "Stonehills", 0x177E4),
];
/// Every driver's destination line: the TopicInfo whose fragment runs CarriageSystemScript.Travel(iDestination, akSpeaker).
/// Generated from the game's data by tools/re/carriage_lines.py (dialogue.txt's IF lines, the TIF fragments' pex).
pub const CARRIAGE_LINES: [(u32, u8); 56] = [
    (0x17EFD, 2), (0x185D3, 4), (0x185D7, 3), (0x185D9, 1), (0x185DB, 5), (0x9E65D, 7),
    (0x9E665, 8), (0x9E667, 9), (0x9E66F, 6), (0x1094C7, 3), (0x1094C8, 1), (0x1094C9, 6),
    (0x1094CA, 4), (0x1094CB, 5), (0x1094CC, 9), (0x1094CD, 8), (0x1094CE, 7), (0x1094CF, 2),
    (0x3007875, 11), (0x3007876, 11), (0x3007877, 10), (0x3007878, 10), (0x3007879, 7), (0x300787A, 7),
    (0x300787B, 13), (0x300787C, 13), (0x300787D, 8), (0x300787E, 8), (0x300787F, 6), (0x3007880, 6),
    (0x3007A6F, 1), (0x3007A70, 1), (0x3007A71, 16), (0x3007A72, 16), (0x3007A73, 9), (0x3007A74, 9),
    (0x3007A75, 2), (0x3007A76, 2), (0x3007A77, 17), (0x3007A78, 17), (0x3007A79, 12), (0x3007A7A, 12),
    (0x3007A7B, 3), (0x3007A7C, 3), (0x3007A7D, 18), (0x3007A7E, 18), (0x3007A7F, 14), (0x3007A80, 14),
    (0x3007A82, 4), (0x3007A83, 4), (0x3007A84, 19), (0x3007A85, 19), (0x3007A87, 5), (0x3007A88, 5),
    (0x3007A89, 15), (0x3007A8A, 15),
];

/// A load door: (the space it stands in, where, the space it puts you in, where) -- the story model's `doors` (load_doors.txt).
pub type Door = (u32, [f32; 3], u32, [f32; 3]);

/// The way out of an interior to the open world over the load doors (at most four, the shortest sum of straight lines inside):
/// (the exterior space, where its door puts you, the length walked inside). `exterior`: a space is not an interior cell.
/// None: no way out known. (For an interior start's trip time: the engine's path runs from the player through the doors.)
pub fn exit_path(doors: &[Door], cell: u32, from: [f64; 2], exterior: &dyn Fn(u32) -> bool) -> Option<(u32, [f64; 3], f64)> {
    let d2 = |a: [f64; 2], b: [f32; 3]| ((a[0] - b[0] as f64).powi(2) + (a[1] - b[1] as f64).powi(2)).sqrt();
    let mut frontier: Vec<(u32, [f64; 2], f64)> = vec![(cell, from, 0.0)];
    let mut best: Option<(u32, [f64; 3], f64)> = None;
    let mut seen: BTreeMap<u32, f64> = BTreeMap::new();
    for _hop in 0..4 {
        let mut next = Vec::new();
        for &(sp, pos, cost) in &frontier {
            for &(_, dp, ts, tp) in doors.iter().filter(|x| x.0 == sp) {
                let c = cost + d2(pos, dp);
                if best.is_some_and(|b| b.2 <= c) || seen.get(&ts).is_some_and(|&s| s <= c) {
                    continue;
                }
                seen.insert(ts, c);
                if exterior(ts) {
                    best = Some((ts, [tp[0] as f64, tp[1] as f64, tp[2] as f64], c));
                } else {
                    next.push((ts, [tp[0] as f64, tp[1] as f64], c));
                }
            }
        }
        if next.is_empty() {
            break;
        }
        frontier = next;
    }
    best
}

/// Where a map marker stands: its space (in Tamriel's frame, `root_space`; an interior's marker: the cell) and position.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Place {
    pub space: u32,
    pub pos: [f64; 3],
    /// the space its navmesh is keyed by: the marker's own worldspace (a city's, not Tamriel's) or interior cell (0: as `space`)
    pub world: u32,
    /// its linked reference with no keyword (an XMarkerHeading in its cell): where the game's own fast travel sets the player down
    pub arrive: Option<[f64; 3]>,
}

/// The map markers the server knows, from the game data (never from a game's word).
#[derive(Debug, Clone, Default)]
pub struct Places {
    pub markers: BTreeMap<u32, Place>,
}

impl Places {
    /// From world_export.py's world.txt: `R <ref> <base> <cell> <x> <y> <z> ..` with base `MAP_MARKER_BASE`, the cell's space from
    /// `C <cell> <location> <worldspace> <interior> ..`.
    pub fn from_world(text: &str) -> Places {
        let mut refs: Vec<(u32, u32, [f64; 3], Option<u32>)> = Vec::new();
        let mut cells: BTreeMap<u32, (u32, bool)> = BTreeMap::new();
        for l in text.lines() {
            if let Some(r) = l.strip_prefix("R ") {
                let w: Vec<&str> = r.split_whitespace().take(10).collect();
                if w.len() >= 6 && hex(Some(w[1])) == Some(MAP_MARKER_BASE) {
                    if let (Some(f), Some(c), Some(x), Some(y), Some(z)) = (hex(Some(w[0])), hex(Some(w[2])), num(Some(w[3])), num(Some(w[4])), num(Some(w[5]))) {
                        // (`<keyword>:<ref>,..` after the angles: the link with keyword 0 is GetLinkedRef()'s, the arrival heading)
                        let link = w.get(9).and_then(|ls| ls.split(',').find_map(|kv| kv.strip_prefix("00000000:")).and_then(|t| hex(Some(t))));
                        refs.push((f, c, [x, y, z], link));
                    }
                }
            } else if let Some(r) = l.strip_prefix("C ") {
                let w: Vec<&str> = r.split_whitespace().take(4).collect();
                if let (Some(c), Some(ws), Some(i)) = (hex(w.first().copied()), hex(w.get(2).copied()), w.get(3)) {
                    cells.insert(c, (ws, *i == "1"));
                }
            }
        }
        // the arrival headings' places (a second pass: a linked reference may stand anywhere in the file), in the marker's own cell
        let want: BTreeSet<u32> = refs.iter().filter_map(|r| r.3).collect();
        let mut heads: BTreeMap<u32, (u32, [f64; 3])> = BTreeMap::new();
        if !want.is_empty() {
            for l in text.lines() {
                let Some(r) = l.strip_prefix("R ") else { continue };
                let w: Vec<&str> = r.split_whitespace().take(6).collect();
                if let (Some(f), Some(c), Some(x), Some(y), Some(z)) = (hex(w.first().copied()), hex(w.get(2).copied()), num(w.get(3).copied()), num(w.get(4).copied()), num(w.get(5).copied())) {
                    if want.contains(&f) {
                        heads.insert(f, (c, [x, y, z]));
                    }
                }
            }
        }
        let mut p = Places::default();
        for (f, c, pos, link) in refs {
            let (space, world) = match cells.get(&c) {
                Some((_, true)) => (c, c),
                Some((ws, false)) if *ws != 0 => (root_space(*ws), *ws),
                _ => continue,
            };
            let arrive = link.and_then(|t| heads.get(&t)).filter(|h| h.0 == c).map(|h| h.1);
            p.markers.insert(f, Place { space, pos, world, arrive });
        }
        p
    }

    /// `--travel-places <file>`: `<marker hex> <space hex> <x> <y> <z>` a line (tests; a server without the world export).
    pub fn from_list(text: &str) -> Places {
        let mut p = Places::default();
        for l in text.lines() {
            let w: Vec<&str> = l.split_whitespace().collect();
            if let (Some(f), Some(s), Some(x), Some(y), Some(z)) = (hex(w.first().copied()), hex(w.get(1).copied()), num(w.get(2).copied()), num(w.get(3).copied()), num(w.get(4).copied())) {
                p.markers.insert(f, Place { space: root_space(s), pos: [x, y, z], world: s, arrive: None });
            }
        }
        p
    }

    pub fn len(&self) -> usize {
        self.markers.len()
    }

    pub fn is_empty(&self) -> bool {
        self.markers.is_empty()
    }
}

#[derive(Debug, Clone, PartialEq)]
pub enum To {
    One(u16),
    All,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Out {
    pub to: To,
    pub name: &'static str,
    pub payload: String,
}

/// A member in the session as the server sees it.
#[derive(Debug, Clone)]
pub struct Who {
    pub id: u16,
    pub name: String,
}

#[derive(Debug, Clone, Default)]
struct Seen {
    at: f64,
    combat: bool,
    space: u32,
    cell: u32,
    x: f64,
    y: f64,
    known: bool,
    markers: BTreeMap<u32, u8>,
    /// scale x SpeedMult / 100 (the engine's fast travel speed factor), clamped to SPEED_MIN..SPEED_MAX; 0 until a `seen` names it (1)
    speed: f64,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Trip {
    pub tid: u64,
    pub via: String,
    pub dest: u32,
    pub by: u16,
    pub by_name: String,
    pub hours: f64,
    pub pos: [f64; 3],
    pub space: u32,
    pub at: f64,
    pub acked: BTreeSet<String>,
    /// who was in the session at the grant: the trip is done when each has acked or left
    pub members: BTreeSet<String>,
    /// where each member (by name) lands, checked by the server (landspot.rs); empty: the marker (no navmesh there, or switched off)
    pub land: BTreeMap<String, [f64; 3]>,
}

/// A name as one token of a ledger line or a `land=` entry (spaces as `_`); None when it holds a separator.
fn land_name(n: &str) -> Option<String> {
    (!n.is_empty() && !n.contains([':', ';', ',', '='])).then(|| n.replace(' ', "_"))
}

impl Trip {
    /// The `go` payload; `who`: the members it names a landing spot for (by their id in this session).
    fn go(&self, replay: bool, who: &[Who]) -> String {
        let mut s = format!(
            "{} {} {:X} {} {:.3} {:.0} {:.0} {:.0} {:X} {}",
            self.tid, self.via, self.dest, self.by, self.hours, self.pos[0], self.pos[1], self.pos[2], self.space, u8::from(replay)
        );
        let land: Vec<String> = who
            .iter()
            .filter_map(|w| self.land.get(&land_name(&w.name)?).map(|p| format!("{}:{:.0},{:.0},{:.0}", w.id, p[0], p[1], p[2])))
            .collect();
        if !land.is_empty() {
            s.push_str(" land=");
            s.push_str(&land.join(";"));
        }
        s
    }
}

/// A ledger's or a payload's `land=<key>:<x>,<y>,<z>;..` -> (key, place).
pub fn parse_land(tok: &str) -> Vec<(String, [f64; 3])> {
    let Some(v) = tok.strip_prefix("land=") else { return Vec::new() };
    v.split(';')
        .filter_map(|e| {
            let (k, p) = e.split_once(':')?;
            let n: Vec<f64> = p.split(',').filter_map(|x| num(Some(x))).collect();
            (n.len() == 3 && !k.is_empty()).then(|| (k.to_string(), [n[0], n[1], n[2]]))
        })
        .collect()
}

/// A route's length over the server's navmesh: (space, from x y, to x y z) -> length, None when it has no route.
pub type RouteLen<'a> = &'a dyn Fn(u32, [f64; 2], [f64; 3]) -> Option<f64>;

/// The way out of an interior: (interior cell, x y) -> (exterior space, the exit's position, the length inside); `exit_path`.
pub type ExitOf<'a> = &'a dyn Fn(u32, [f64; 2]) -> Option<(u32, [f64; 3], f64)>;

/// The landing spots of a trip (landspot.rs on the server's navmesh): (the navmesh's space: a worldspace or an interior cell, the
/// destination's place, its arrival heading, how many members) -> the spots, one per member in order. None: no navmesh there.
pub type LandOf<'a> = &'a dyn Fn(u32, [f64; 3], Option<[f64; 3]>, usize) -> Option<crate::landspot::Landing>;

/// What the rest of the server tells a proposal (main.rs): the vote's state, the clock's timescale, the navmesh's routes, the load
/// doors' ways out of interiors.
#[derive(Clone, Copy, Default)]
pub struct Ctx<'a> {
    pub vote_open: bool,
    pub timescale: f64,
    pub route: Option<RouteLen<'a>>,
    pub exit: Option<ExitOf<'a>>,
    /// where the party lands (`--no-party-land`: None, the marker as before)
    pub land: Option<LandOf<'a>>,
}

/// Where a trip goes, decided by the server: what the games are told (`dest`, a map marker or a carriage's drop point) and where it is.
#[derive(Debug, Clone, Copy)]
struct Dest {
    via: &'static str,
    dest: u32,
    pos: [f64; 3],
    space: u32,
    /// the navmesh's space there (Place::world) and the arrival heading
    world: u32,
    arrive: Option<[f64; 3]>,
}

pub struct Travel {
    realm: bool,
    next_tid: u64,
    seen: BTreeMap<u16, Seen>,
    /// the party's discovered markers (can travel to), a fact kept in the ledger
    discovered: BTreeSet<u32>,
    inflight: Option<Trip>,
    last: Option<Trip>,
    last_at: f64,
    path: Option<PathBuf>,
    /// the map markers the server knows (the game data), `with_places`
    places: Places,
    pub log: Vec<String>,
    pub granted: u64,
    pub denied: u64,
    /// a granted trip's game hours, for the world clock to move once (main.rs takes it)
    pub clock_hours: Option<f64>,
    /// the carriage lines already answered (conversation, step): one trip per chosen line
    lines: BTreeSet<(u32, u32)>,
    /// the party's objective (the turnback rule): the last trip's asker, its objective (Tamriel's frame), the trip id, when
    objective: Option<(u16, u32, f64, f64, u64, f64)>,
    /// the rewind rule (`SK_TRAVEL_NO_REWIND`): the last map trip asked for an objective: (its marker, the marker's space and x, y,
    /// the objective's root space and x, y, the trip id, when)
    rewind_from: Option<(u32, u32, f64, f64, u32, f64, f64, u64, f64)>,
    /// (round 276) the party's set is a campaign fact (`party_marks_on`): `seen` seeds it only within SEED_WINDOW of the first map
    marks: bool,
    /// (round 276) the setback margin rule (`setback_on`)
    pub setback: bool,
    /// (round 412) the bounce rule (`bounce_on`) and the trail it keeps
    pub bounce: bool,
    trail: Option<Trail>,
    /// when the seed window opened (None: not yet; a ledger with a set: closed)
    seeded: Option<f64>,
    /// markers newly in the party's set, for main.rs to make state facts (class `mark`) every game is told
    pub fresh: Vec<u32>,
}

fn num(s: Option<&str>) -> Option<f64> {
    s?.parse::<f64>().ok().filter(|v| v.is_finite())
}

fn hex(s: Option<&str>) -> Option<u32> {
    u32::from_str_radix(s?, 16).ok()
}

fn valid_req(r: &str) -> bool {
    (1..=40).contains(&r.len()) && r.bytes().all(|c| c.is_ascii_alphanumeric() || c == b'-' || c == b'_')
}

/// `<form hex>:<flags>,..` (`-`: none). None: malformed.
pub fn markers(s: &str) -> Option<BTreeMap<u32, u8>> {
    let mut m = BTreeMap::new();
    if s == "-" {
        return Some(m);
    }
    for p in s.split(',') {
        let (f, fl) = p.split_once(':')?;
        m.insert(u32::from_str_radix(f, 16).ok()?, fl.parse().ok()?);
    }
    Some(m)
}

/// A trip's game time from where the asker stands to the destination (the engine's rule above): `path` is the route's length when
/// the server could route it, `timescale` the party clock's (0: the default 20).
/// `speed` is the asker's scale x SpeedMult / 100 (0: unknown, taken as 1).
pub fn hours_for(from: Option<(u32, f64, f64)>, space: u32, to: [f64; 3], timescale: f64, path: Option<f64>, speed: f64) -> f64 {
    let scale = if timescale > 0.0 { timescale } else { crate::clock::DEFAULT_SCALE };
    let speed = if speed > 0.0 { speed.clamp(SPEED_MIN, SPEED_MAX) } else { 1.0 };
    match from {
        Some((s, x, y)) if s != 0 && s == space => {
            let len = path.unwrap_or_else(|| ((to[0] - x).powi(2) + (to[1] - y).powi(2)).sqrt());
            (len / (FAST_TRAVEL_SPEED_MULT * WALK_SPEED * speed) * scale / 3600.0).min(MAX_HOURS)
        }
        _ => OTHER_HOURS,
    }
}

impl Travel {
    /// Restores the party's discovered markers, the next trip id and the last trip with its acks from the ledger.
    pub fn open(ledger: Option<PathBuf>, realm: bool) -> Travel {
        let mut t = Travel {
            realm,
            next_tid: 1,
            seen: BTreeMap::new(),
            discovered: BTreeSet::new(),
            inflight: None,
            last: None,
            last_at: -1e9,
            path: ledger,
            places: Places::default(),
            log: Vec::new(),
            granted: 0,
            denied: 0,
            clock_hours: None,
            lines: BTreeSet::new(),
            objective: None,
            rewind_from: None,
            marks: false,
            setback: setback_on(),
            bounce: bounce_on(),
            trail: None,
            seeded: None,
            fresh: Vec::new(),
        };
        let text = t.path.as_ref().and_then(|p| std::fs::read_to_string(p).ok()).unwrap_or_default();
        for l in text.lines() {
            let w: Vec<&str> = l.split_whitespace().collect();
            match w.first().copied() {
                Some("travelmk") => {
                    if let Some(f) = hex(w.get(1).copied()) {
                        t.discovered.insert(f);
                        t.seeded = Some(f64::NEG_INFINITY); // (a campaign with a set: its seed window is closed)
                    }
                }
                Some("travelseed") => t.seeded = Some(f64::NEG_INFINITY),
                // travel <tid> <via> <dest> <by id> <by name> <hours> <x> <y> <z> <space> <unix> [land=<name>:<x>,<y>,<z>;..]
                Some("travel") if w.len() >= 12 => {
                    let (Ok(tid), Some(dest), Ok(by), Some(hours), Some(x), Some(y), Some(z), Some(space), Some(at)) = (
                        w[1].parse::<u64>(),
                        hex(Some(w[3])),
                        w[4].parse::<u16>(),
                        num(Some(w[6])),
                        num(Some(w[7])),
                        num(Some(w[8])),
                        num(Some(w[9])),
                        hex(Some(w[10])),
                        num(Some(w[11])),
                    ) else {
                        continue;
                    };
                    t.next_tid = t.next_tid.max(tid + 1);
                    let land = w.get(12).map(|l| parse_land(l).into_iter().collect()).unwrap_or_default();
                    t.last = Some(Trip { tid, via: w[2].to_string(), dest, by, by_name: w[5].to_string(), hours, pos: [x, y, z], space, at, acked: BTreeSet::new(), members: BTreeSet::new(), land });
                }
                Some("travelack") => {
                    if let (Some(Ok(tid)), Some(name), Some(last)) = (w.get(1).map(|s| s.parse::<u64>()), w.get(2), t.last.as_mut()) {
                        if last.tid == tid {
                            last.acked.insert((*name).to_string());
                        }
                    }
                }
                _ => {}
            }
        }
        if let Some(l) = &t.last {
            t.log.push(format!("travel: restored trip {} ({} to {:08X}, acked by {})", l.tid, l.via, l.dest, l.acked.len()));
        }
        t
    }

    fn append(&self, line: &str) {
        if let Some(p) = &self.path {
            if let Ok(mut f) = OpenOptions::new().create(true).append(true).open(p) {
                let _ = writeln!(f, "{line}");
            }
        }
    }

    /// The map markers the server knows (main.rs: from world.txt, or `--travel-places`).
    pub fn with_places(mut self, p: Places) -> Travel {
        self.places = p;
        self
    }

    /// (round 276) the party's discovered set as a campaign fact (`party_marks_on`); the set restored from the ledger is fresh (every
    /// game is told it again as state facts).
    pub fn with_marks(mut self, on: bool) -> Travel {
        self.marks = on && !self.realm;
        if self.marks {
            self.fresh = self.discovered.iter().copied().collect();
        }
        self
    }

    /// (round 276) A marker joins the party's set (a validated discovery, the story's AddToMap(true), the seed): true when it is new.
    /// Only real places; the set only grows.
    pub fn discover(&mut self, f: u32) -> bool {
        if self.discovered.contains(&f) || !self.real(f) {
            return false;
        }
        self.discovered.insert(f);
        self.append(&format!("travelmk {f:X}"));
        self.fresh.push(f);
        true
    }

    /// (round 276) Why a game's report of its own player's discovery of marker `f` is refused, or None. `at`: where the server has the
    /// reporter's player (its space and position; None or space 0: from its last `seen`).
    pub fn mark_check(&self, reporter: u16, f: u32, at: Option<(u32, [f64; 2])>, now: f64) -> Option<&'static str> {
        if self.realm {
            return Some("a realm keeps each player's own map");
        }
        let Some(p) = self.places.markers.get(&f).map(|p| (p.space, p.pos)).or_else(|| capital(f).map(|c| (TAMRIEL, c.pos))) else {
            return Some("not a map marker in the game data");
        };
        let at = at.filter(|a| a.0 != 0).or_else(|| {
            let s = self.seen.get(&reporter).filter(|s| s.known && s.cell == 0 && now - s.at < SEEN_STALE)?;
            Some((s.space, [s.x, s.y]))
        });
        let Some((space, xy)) = at else { return Some("the reporter's player is not known to be outside") };
        if root_space(space) != p.0 {
            return Some("the reporter's player is in another space");
        }
        if ((xy[0] - p.1[0]).powi(2) + (xy[1] - p.1[1]).powi(2)).sqrt() > MARK_NEAR {
            return Some("the reporter's player is not near it");
        }
        None
    }

    pub fn places(&self) -> &Places {
        &self.places
    }

    /// A marker id is a real place: a known map marker or a capital's.
    fn real(&self, f: u32) -> bool {
        self.places.markers.contains_key(&f) || capital(f).is_some()
    }

    pub fn discovered(&self) -> &BTreeSet<u32> {
        &self.discovered
    }

    pub fn inflight(&self) -> Option<&Trip> {
        self.inflight.as_ref()
    }

    pub fn last(&self) -> Option<&Trip> {
        self.last.as_ref()
    }

    /// A game's map markers as the sim's pstate reports them (mk=): the same fact as `seen`'s.
    pub fn note_markers(&mut self, id: u16, m: BTreeMap<u32, u8>, now: f64) {
        self.learn(&m, now);
        self.seen.entry(id).or_default().markers = m;
    }

    fn learn(&mut self, m: &BTreeMap<u32, u8>, now: f64) {
        if self.marks {
            // (round 276) a game's map seeds the campaign's set only within SEED_WINDOW of the first map (the clean save every game
            // loaded); after it, only a validated discovery (`discover`) adds. An empty map never opens the window (a save not loaded yet).
            let can: Vec<u32> = m.iter().filter(|(f, fl)| *fl & 2 != 0 && self.real(**f)).map(|(f, _)| *f).collect();
            if can.is_empty() {
                return;
            }
            let opened = match self.seeded {
                Some(t) => t,
                None => {
                    self.seeded = Some(now);
                    self.append("travelseed");
                    self.log.push(format!("travel: the party's map seeded from a game's first map ({} markers; open {SEED_WINDOW} s)", can.len()));
                    now
                }
            };
            if now - opened <= SEED_WINDOW {
                for f in can {
                    self.discover(f);
                }
            }
            return;
        }
        // (only real places: a made-up id never enters the party's ledger; with no world data loaded, only the capitals)
        let new: Vec<u32> = m.iter().filter(|(f, fl)| *fl & 2 != 0 && !self.discovered.contains(f) && self.real(**f)).map(|(f, _)| *f).collect();
        for f in new {
            self.discovered.insert(f);
            self.append(&format!("travelmk {f:X}"));
        }
    }

    /// A game (re)joins under `name`: a trip it missed (not acked, under `REPLAY_SECS` old) is sent to it again.
    pub fn on_join(&mut self, id: u16, name: &str, now: f64) -> Vec<Out> {
        if self.realm {
            return Vec::new();
        }
        let trip = self.inflight.as_ref().or(self.last.as_ref());
        match trip {
            Some(t) if !t.acked.contains(name) && now - t.at < REPLAY_SECS => {
                self.log.push(format!("travel: {name} (#{id}) missed trip {} to {:08X}: sent again", t.tid, t.dest));
                vec![Out { to: To::One(id), name: "go", payload: t.go(true, &[Who { id, name: name.to_string() }]) }]
            }
            _ => Vec::new(),
        }
    }

    pub fn on_leave(&mut self, id: u16, who: &[Who], now: f64) -> Vec<Out> {
        self.seen.remove(&id);
        self.settle(who, now);
        Vec::new()
    }

    /// Closes the trip in flight once everyone still here who was at its grant has acked, or after `INFLIGHT_SECS`.
    fn settle(&mut self, who: &[Who], now: f64) {
        let Some(t) = self.inflight.as_ref() else { return };
        let here: BTreeSet<&str> = who.iter().map(|w| w.name.as_str()).collect();
        let waiting: Vec<&String> = t.members.iter().filter(|m| here.contains(m.as_str()) && !t.acked.contains(*m)).collect();
        if waiting.is_empty() || now - t.at >= INFLIGHT_SECS {
            if !waiting.is_empty() {
                self.log.push(format!("travel: trip {} closed with {} not arrived (sent again when they come back)", t.tid, waiting.iter().map(|s| s.as_str()).collect::<Vec<_>>().join(",")));
            }
            self.last = self.inflight.take();
        }
    }

    pub fn tick(&mut self, who: &[Who], now: f64) {
        self.settle(who, now);
    }

    pub fn on_event(&mut self, sender: u16, name: &str, payload: &str, now: f64, who: &[Who], ctx: Ctx) -> Vec<Out> {
        let t: Vec<&str> = payload.split_whitespace().collect();
        match name {
            "seen" => {
                self.on_seen(sender, &t, now);
                Vec::new()
            }
            "ask" => self.on_ask(sender, &t, now, who, ctx),
            "done" => {
                self.on_done(sender, &t, who, now);
                Vec::new()
            }
            _ => Vec::new(),
        }
    }

    fn on_seen(&mut self, sender: u16, t: &[&str], now: f64) {
        let (Some(c), Some(space), Some(cell), Some(x), Some(y)) = (t.first().copied(), hex(t.get(1).copied()), hex(t.get(2).copied()), num(t.get(3).copied()), num(t.get(4).copied())) else {
            return;
        };
        let mk = match t.get(5).copied() {
            Some("=") | None => None,
            Some(s) => markers(s),
        };
        if let Some(m) = &mk {
            self.learn(m, now);
        }
        let s = self.seen.entry(sender).or_default();
        s.at = now;
        s.combat = c == "1";
        s.space = root_space(space);
        s.cell = cell;
        s.x = x;
        s.y = y;
        s.known = space != 0 || cell != 0;
        if let (Some(sm), Some(sc)) = (num(t.get(6).copied()), num(t.get(7).copied())) {
            let f = sc * sm / 100.0;
            if f.is_finite() && f > 0.0 {
                s.speed = f.clamp(SPEED_MIN, SPEED_MAX);
            }
        }
        if let Some(m) = mk {
            s.markers = m;
        }
        if let Some((_, gs, gx, gy, tid, _)) = self.objective {
            let s = &self.seen[&sender];
            if s.cell == 0 && s.space == gs && ((s.x - gx).powi(2) + (s.y - gy).powi(2)).sqrt() <= REACHED {
                self.log.push(format!("travel: #{sender} reached trip {tid}'s objective: the party may travel anywhere again"));
                self.objective = None;
            }
        }
        if let Some(tr) = &self.trail {
            let s = &self.seen[&sender];
            if s.cell == 0 && s.space == tr.space && ((s.x - tr.gx).powi(2) + (s.y - tr.gy).powi(2)).sqrt() <= REACHED {
                self.trail = None;
            }
        }
    }

    fn deny(&mut self, to: u16, req: &str, why: &str, detail: &str) -> Vec<Out> {
        self.denied += 1;
        self.log.push(format!("travel: #{to}'s ask {req} refused: {why} {detail}"));
        vec![Out { to: To::One(to), name: "deny", payload: format!("{req} {why} {}", if detail.is_empty() { "-" } else { detail }) }]
    }

    /// The refusals every trip shares (busy, cooldown, an open vote, a member in combat), or None: it may go.
    fn refused(&self, sender: u16, now: f64, who: &[Who], ctx: &Ctx) -> Option<(&'static str, String)> {
        if self.inflight.is_some() {
            return Some(("busy", String::new()));
        }
        if now - self.last_at < COOLDOWN {
            return Some(("cooldown", String::new()));
        }
        if ctx.vote_open {
            return Some(("vote", String::new()));
        }
        let fighting: Vec<String> = self
            .party(sender, who)
            .iter()
            .filter(|w| self.seen.get(&w.id).is_some_and(|s| s.combat && now - s.at < SEEN_STALE))
            .map(|w| w.name.replace(' ', "_"))
            .collect();
        (!fighting.is_empty()).then(|| ("combat", fighting.join(",")))
    }

    fn party<'w>(&self, sender: u16, who: &'w [Who]) -> Vec<&'w Who> {
        if self.realm {
            who.iter().filter(|w| w.id == sender).collect()
        } else {
            who.iter().collect()
        }
    }

    /// Where a member stands in the open world as far as the trips are measured (Tamriel's frame): its `seen` place, or, inside, where
    /// the way out of its interior comes out (with the length walked inside). None: not known (no fresh `seen`, no way out known).
    fn outside(&self, s: &Seen, now: f64, ctx: &Ctx) -> Option<(u32, [f64; 2], f64)> {
        if !s.known || now - s.at >= SEEN_STALE {
            return None;
        }
        if s.cell == 0 {
            return Some((s.space, [s.x, s.y], 0.0));
        }
        let (sp, p, inside) = ctx.exit?(s.cell, [s.x, s.y])?;
        Some((root_space(sp), [p[0], p[1]], inside))
    }

    /// The straggler rule: a trip toward the asker's objective (`goal`, from its ask) that would leave any member farther from it than
    /// they are now is refused while at least one member is already within walking range of it (leg 3, batch-1122-1136: a far member's
    /// ask moved the whole party 23,000 units away from the goal a mate stood near). The server's own record of where each member is
    /// (`seen`), never the asker's. -> the member it would set back and how far they are from the objective now.
    ///
    /// (round 276, `SK_TRAVEL_SETBACK`) and, wherever the party is, a trip that lands any member more than SETBACK_MARGIN farther from
    /// the objective than they stand now (a carriage plan, `via`: measured where its ride ends, when that ride ends VIA_WALK or more from
    /// every member; nearer, the flight itself is measured).
    fn sets_back(&self, sender: u16, goal: Option<(u32, f64, f64)>, d: &Dest, via: Option<u32>, now: f64, who: &[Who], ctx: &Ctx) -> Option<(String, f64)> {
        let (gs, gx, gy) = goal?;
        if root_space(gs) != d.space || self.realm {
            return None; // (an objective in another space than the trip's: not measured)
        }
        let dist = |x: f64, y: f64| ((x - gx).powi(2) + (y - gy).powi(2)).sqrt();
        let mut after = dist(d.pos[0], d.pos[1]);
        let now_at: Vec<(String, f64)> = self
            .party(sender, who)
            .iter()
            .filter_map(|w| {
                let (sp, p, inside) = self.outside(self.seen.get(&w.id)?, now, ctx)?;
                (sp == d.space).then(|| (w.name.replace(' ', "_"), dist(p[0], p[1]) + inside))
            })
            .collect();
        if self.setback {
            // the ride's end, for a carriage plan that is one: a flight to a city with a carriage, the ride far from every member
            let ride = self.ride(sender, d, via, now, who, ctx);
            if let Some(to) = ride {
                after = dist(to.pos[0], to.pos[1]);
            }
            if let Some((n, r)) = now_at.iter().filter(|(_, r)| after - *r > SETBACK_MARGIN).max_by(|a, b| (after - a.1).total_cmp(&(after - b.1))) {
                return Some((n.clone(), *r));
            }
            if ride.is_some() {
                return None; // (a far ride that ends no more than a walk back: the plan the party's carriage makes)
            }
        }
        if !now_at.iter().any(|(_, r)| *r <= WALK_RANGE) {
            return None;
        }
        now_at.into_iter().filter(|(_, r)| *r < after).min_by(|a, b| a.1.total_cmp(&b.1))
    }

    /// (round 276) The ride's end, for a carriage plan that is one: a flight to a city with a carriage, the ride far from every member.
    fn ride(&self, sender: u16, d: &Dest, via: Option<u32>, now: f64, who: &[Who], ctx: &Ctx) -> Option<&'static Capital> {
        via.and_then(capital).filter(|to| {
            d.space == TAMRIEL && capital(d.dest).is_some_and(|c| c.stop && c.marker != to.marker) && {
                let at: Vec<[f64; 2]> = self.party(sender, who).iter().filter_map(|w| self.outside(self.seen.get(&w.id)?, now, ctx)).map(|o| o.1).collect();
                !at.is_empty() && at.iter().all(|p| ((p[0] - to.pos[0]).powi(2) + (p[1] - to.pos[1]).powi(2)).sqrt() >= VIA_WALK)
            }
        })
    }

    /// (round 412, the bounce rule) A trip's place on its objective's trail: the marker it lands at (a carriage's drop as its capital's
    /// marker) and how far from the objective it leaves the party (a carriage plan: where its ride ends; None: another space).
    fn lands(&self, sender: u16, goal: (u32, f64, f64), d: &Dest, via: Option<u32>, now: f64, who: &[Who], ctx: &Ctx) -> (u32, Option<f64>) {
        let (gs, gx, gy) = goal;
        let p = self.ride(sender, d, via, now, who, ctx).map_or(d.pos, |to| to.pos);
        let after = (root_space(gs) == d.space).then(|| ((p[0] - gx).powi(2) + (p[1] - gy).powi(2)).sqrt());
        (capital_by_drop(d.dest).map_or(d.dest, |c| c.marker), after)
    }

    /// The trail of `goal`, while it stands (the same objective, a trip granted for it within OBJECTIVE_HOLD).
    fn trail_of(&self, goal: (u32, f64, f64), now: f64) -> Option<&Trail> {
        let (gs, gx, gy) = goal;
        self.trail.as_ref().filter(|t| t.space == root_space(gs) && ((gx - t.gx).powi(2) + (gy - t.gy).powi(2)).sqrt() <= WALK_RANGE && now - t.at < OBJECTIVE_HOLD)
    }

    /// The bounce rule (BOUNCE_MARGIN's note) -> the refusal's detail.
    fn bounces(&self, goal: Option<(u32, f64, f64)>, key: u32, after: Option<f64>, now: f64) -> Option<String> {
        if !self.bounce || self.realm {
            return None;
        }
        let t = self.trail_of(goal?, now)?;
        (t.left.contains(&key) || after.is_some_and(|a| a > t.best + BOUNCE_MARGIN)).then(|| format!("{key:X},{:.0},{:.0}", after.unwrap_or(9.99e6), t.best.min(9.99e6)))
    }

    fn on_ask(&mut self, sender: u16, t: &[&str], now: f64, who: &[Who], ctx: Ctx) -> Vec<Out> {
        let Some(req) = t.first().copied().filter(|r| valid_req(r)) else { return Vec::new() };
        let via = t.get(1).copied().unwrap_or("");
        let Some(asked) = hex(t.get(2).copied()) else {
            return self.deny(sender, req, "bad", "");
        };
        if !matches!(via, "map" | "cart") {
            return self.deny(sender, req, "bad", via);
        }
        // the asker's objective (the pilot's goal, `g=<space hex>,<x>,<y>`; a human's map pick names none)
        let goal = t.iter().skip(3).find_map(|w| w.strip_prefix("g=")).and_then(|g| {
            let v: Vec<&str> = g.split(',').collect();
            Some((hex(v.first().copied())?, num(v.get(1).copied())?, num(v.get(2).copied())?))
        });
        // (round 276) a carriage plan: the capital the asker's game means to ride on to from the city it flies to (`via=<marker hex>`)
        let via_to = t.iter().skip(3).find_map(|w| w.strip_prefix("via=")).and_then(|v| hex(Some(v)));
        if let Some((why, detail)) = self.refused(sender, now, who, &ctx) {
            return self.deny(sender, req, why, &detail);
        }
        let me = self.seen.get(&sender).cloned().unwrap_or_default();
        // where the party goes: the server's own record of the place, never the game's numbers
        let d = if via == "map" {
            let Some(p) = self.places.markers.get(&asked).copied() else {
                return self.deny(sender, req, if self.places.is_empty() { "unseeded" } else { "unknown" }, &format!("{asked:X}"));
            };
            // (round 276) the party's set (a campaign fact); in a realm each player's own map (only the asker moves)
            let known = if self.realm { me.markers.get(&asked).is_some_and(|fl| fl & 2 != 0) } else { self.discovered.contains(&asked) };
            if !known {
                return self.deny(sender, req, "unknown", &format!("{asked:X}"));
            }
            Dest { via: "map", dest: asked, pos: p.pos, space: p.space, world: p.world, arrive: p.arrive }
        } else {
            let (Some(to), Some(stop)) = (capital(asked), hex(t.get(3).copied())) else {
                return self.deny(sender, req, "unknown", &format!("{asked:X}"));
            };
            // (any of the nine, as the drivers offer them, on the map or not)
            let from = capital(stop).filter(|c| c.stop && c.marker != asked);
            let near = from.is_some_and(|c| me.known && me.cell == 0 && me.space == TAMRIEL && ((me.x - c.pos[0]).powi(2) + (me.y - c.pos[1]).powi(2)).sqrt() <= STOP_RANGE);
            if !self.discovered.contains(&stop) || !near {
                return self.deny(sender, req, "nostop", &format!("{stop:X}"));
            }
            Dest { via: "cart", dest: to.drop, pos: to.pos, space: TAMRIEL, world: TAMRIEL, arrive: None }
        };
        let landing = goal.map(|g| self.lands(sender, g, &d, via_to, now, who, &ctx));
        if let Some(detail) = landing.and_then(|(key, after)| self.bounces(goal, key, after, now)) {
            return self.deny(sender, req, "bounce", &detail);
        }
        if let Some((name, r)) = self.sets_back(sender, goal, &d, via_to, now, who, &ctx) {
            return self.deny(sender, req, "setback", &format!("{name},{r:.0}"));
        }
        if let Some((tid, r)) = self.turns_back(sender, goal, &d, now) {
            // (mq-run round 212, `SK_TRAVEL_PARTY_GOAL=0` off) the refusal names the party's objective, the one goal the server holds
            // for it whichever game asked first, so the refused member follows it instead of standing with its own set aside.
            // batch-1202-0611 leg 5 (MQ105 10): Bjorn's game showed the objective's High Hrothgar target, Clara's and Freya's its
            // Ivarstead one; Bjorn's trip made his the party's, theirs were refused `turnback 6,48299` and they stood 16 minutes with
            // `goal: none` (their only marker set aside 300 s), Bjorn pulled back to his idle leader
            let party = match self.objective {
                Some((_, os, ox, oy, _, _)) if !std::env::var("SK_TRAVEL_PARTY_GOAL").is_ok_and(|v| v == "0") => format!(",{os:X},{ox:.0},{oy:.0}"),
                _ => String::new(),
            };
            return self.deny(sender, req, "turnback", &format!("{tid},{r:.0}{party}"));
        }
        if let Some((tid, r)) = self.rewinds(goal, &d, &me, now) {
            return self.deny(sender, req, "rewind", &format!("{tid},{r:.0}"));
        }
        let (rd, rspace, rpos) = (d.dest, d.space, d.pos);
        let out = self.grant(sender, d, now, who, &ctx);
        if !self.realm && via == "map" {
            if let (Some((gs, gx, gy)), Some(t)) = (goal, self.inflight.as_ref()) {
                self.rewind_from = Some((rd, rspace, rpos[0], rpos[1], root_space(gs), gx, gy, t.tid, now));
            }
        }
        if !self.realm {
            // (round 412) the objective's trail: the marker the party leaves by this trip, the one it lands at, the nearest so far
            let kept = goal.and_then(|g| self.trail_of(g, now)).cloned();
            self.trail = goal.zip(landing).map(|((gs, gx, gy), (key, after))| {
                let mut tr = kept.unwrap_or(Trail { space: root_space(gs), gx, gy, best: f64::INFINITY, left: BTreeSet::new(), here: None, at: now });
                if let Some(h) = tr.here.filter(|h| *h != key) {
                    tr.left.insert(h);
                }
                tr.here = Some(key);
                tr.best = tr.best.min(after.unwrap_or(f64::INFINITY));
                tr.at = now;
                tr
            });
        }
        if !self.realm {
            if let (Some((gs, gx, gy)), Some(t)) = (goal, self.inflight.as_ref()) {
                // (another trip for the same objective keeps it as it was: whose it is and since when)
                let same = self.objective.is_some_and(|(_, os, ox, oy, _, _)| os == root_space(gs) && ((gx - ox).powi(2) + (gy - oy).powi(2)).sqrt() <= WALK_RANGE);
                if !same {
                    self.objective = Some((sender, root_space(gs), gx, gy, t.tid, now));
                }
            }
        }
        out
    }

    /// The rewind rule (round 211, `SK_TRAVEL_NO_REWIND=0` off): a map trip to the marker the party last travelled to for the same
    /// objective (within WALK_RANGE of it), within OBJECTIVE_HOLD, asked by a member out in the open within WALK_RANGE of that marker,
    /// only undoes the walk the party made from it -> the trip it would repeat and how far the asker stands from the marker.
    /// batch-1202-0611 leg 5 (MQ105 10, Ivarstead at (76375,-64263)): the road from Riverwood runs south-west past Helgen first, so
    /// a few thousand along it the walk left (66779) was longer than Riverwood's straight line to the goal (57811), and the party was
    /// flown back to Riverwood's marker 000162A4 four times (trips 2, 3, 4 and 6) from 13000-17000 down the road.
    fn rewinds(&self, goal: Option<(u32, f64, f64)>, d: &Dest, me: &Seen, now: f64) -> Option<(u64, f64)> {
        if self.realm || std::env::var("SK_TRAVEL_NO_REWIND").is_ok_and(|v| v == "0") || d.via != "map" {
            return None;
        }
        let (dest, space, mx, my, os, ox, oy, tid, at) = self.rewind_from?;
        let (gs, gx, gy) = goal?;
        if dest != d.dest || now - at >= OBJECTIVE_HOLD || root_space(gs) != os || ((gx - ox).powi(2) + (gy - oy).powi(2)).sqrt() > WALK_RANGE {
            return None;
        }
        if !me.known || me.cell != 0 || me.space != space {
            return None;
        }
        let r = ((me.x - mx).powi(2) + (me.y - my).powi(2)).sqrt();
        (r <= WALK_RANGE).then_some((tid, r))
    }

    /// The turnback rule (OBJECTIVE_HOLD): a member's ask for another objective than the one the party last travelled for, within the
    /// hold, that would land the party out of walking range of that objective -> the trip it would undo and how far the landing is
    /// from that objective. Not once the hold is over, the objective reached, or the objective's own asker asks (its compass moved on).
    fn turns_back(&mut self, sender: u16, goal: Option<(u32, f64, f64)>, d: &Dest, now: f64) -> Option<(u64, f64)> {
        let (by, os, ox, oy, tid, at) = self.objective?;
        if now - at >= OBJECTIVE_HOLD || by == sender {
            self.objective = None;
            return None;
        }
        if self.realm {
            return None;
        }
        let (gs, gx, gy) = goal?;
        let off = |x: f64, y: f64| ((x - ox).powi(2) + (y - oy).powi(2)).sqrt();
        if root_space(gs) == os && off(gx, gy) <= WALK_RANGE {
            return None; // (the same objective)
        }
        let after = if d.space == os { off(d.pos[0], d.pos[1]) } else { f64::INFINITY };
        (after > WALK_RANGE).then_some((tid, after.min(9.99e6)))
    }

    /// The party chose a carriage driver's destination line (talk.rs: a `line` said in `sender`'s conversation, key = its conversation
    /// and step): the server grants the cart trip itself, once per line (a repeat of the same line is answered with nothing), under the
    /// same refusals as any trip; the asker's game is told a refusal (`deny l<conv>-<step> ..`). The destination is the line's, from the
    /// game's data (CARRIAGE_LINES -> CARRIAGE_DESTS: a capital's drop point, or a town's map marker the server knows); the carriage it
    /// leaves from is the one the talker stands by (within STOP_RANGE). No fare (the coordinator's default). The party voted the line,
    /// so the straggler rule does not apply.
    pub fn on_line(&mut self, sender: u16, conv: u32, step: u32, info: u32, now: f64, who: &[Who], ctx: Ctx) -> Vec<Out> {
        let Some(dref) = carriage_line(info) else { return Vec::new() };
        if !self.lines.insert((conv, step)) {
            self.log.push(format!("travel: carriage line {info:08X} (conversation {conv} step {step}) again: already answered"));
            return Vec::new();
        }
        let req = format!("l{conv}-{step}");
        if let Some((why, detail)) = self.refused(sender, now, who, &ctx) {
            return self.deny(sender, &req, why, &detail);
        }
        let me = self.seen.get(&sender).cloned().unwrap_or_default();
        let from = CAPITALS
            .iter()
            .filter(|c| c.stop)
            .map(|c| (c, ((me.x - c.pos[0]).powi(2) + (me.y - c.pos[1]).powi(2)).sqrt()))
            .min_by(|a, b| a.1.total_cmp(&b.1))
            .filter(|(_, r)| me.known && me.cell == 0 && me.space == TAMRIEL && *r <= STOP_RANGE)
            .map(|(c, _)| c);
        let Some(from) = from else {
            return self.deny(sender, &req, "nostop", "-");
        };
        let d = if let Some(c) = capital_by_drop(dref) {
            Dest { via: "cart", dest: c.drop, pos: c.pos, space: TAMRIEL, world: TAMRIEL, arrive: None }
        } else if let Some(p) = self.places.markers.get(&dref).copied() {
            Dest { via: "cart", dest: dref, pos: p.pos, space: p.space, world: p.world, arrive: p.arrive }
        } else {
            return self.deny(sender, &req, if self.places.is_empty() { "unseeded" } else { "unknown" }, &format!("{dref:X}"));
        };
        if capital_by_drop(dref).is_some_and(|c| c.marker == from.marker) {
            return self.deny(sender, &req, "bad", &format!("{dref:X}"));
        }
        self.log.push(format!("travel: carriage line {info:08X} in conversation {conv}: from {:08X} to {dref:08X}", from.marker));
        self.trail = None; // (the party's own choice: the bounce rule's trail ends)
        self.grant(sender, d, now, who, &ctx)
    }

    /// Grants a trip: ledgered, timed by the engine's rule from where the asker stands (inside: from its way out), sent to every game.
    fn grant(&mut self, sender: u16, d: Dest, now: f64, who: &[Who], ctx: &Ctx) -> Vec<Out> {
        let me = self.seen.get(&sender).cloned().unwrap_or_default();
        let [dx, dy, dz] = d.pos;
        let dspace = d.space;
        let start = self.outside(&me, now, ctx).or_else(|| (me.known && me.cell == 0).then_some((me.space, [me.x, me.y], 0.0)));
        let hours = match start {
            Some((sp, [x, y], inside)) if sp != 0 && sp == dspace => {
                let path = ctx.route.and_then(|r| r(sp, [x, y], [dx, dy, dz])).unwrap_or_else(|| ((dx - x).powi(2) + (dy - y).powi(2)).sqrt());
                hours_for(Some((sp, x, y)), dspace, d.pos, ctx.timescale, Some(path + inside), me.speed)
            }
            _ => hours_for(None, dspace, d.pos, ctx.timescale, None, me.speed),
        };
        let party = self.party(sender, who);
        let (via, dest) = (d.via, d.dest);
        let tid = self.next_tid;
        self.next_tid += 1;
        let by_name = who.iter().find(|w| w.id == sender).map_or_else(|| format!("#{sender}"), |w| w.name.replace(' ', "_"));
        let members: BTreeSet<String> = party.iter().map(|w| w.name.clone()).collect();
        // where each member lands (landspot.rs): in id order, the asker's game no different from the rest
        let mut order: Vec<&Who> = party.iter().copied().filter(|w| land_name(&w.name).is_some()).collect();
        order.sort_by_key(|w| w.id);
        let mut land: BTreeMap<String, [f64; 3]> = BTreeMap::new();
        if let Some(l) = ctx.land.filter(|_| !order.is_empty()).and_then(|f| f(if d.world != 0 { d.world } else { dspace }, d.pos, d.arrive, order.len())) {
            for (w, p) in order.iter().zip(&l.spots) {
                if let Some(n) = land_name(&w.name) {
                    land.insert(n, [p[0] as f64, p[1] as f64, p[2] as f64]);
                }
            }
            self.log.push(format!(
                "travel: trip {tid} lands at {} ({}, {}; the first {:.0} from the marker): {}",
                if l.from == "arrival" { "the marker's arrival heading" } else { "the marker" },
                l.from,
                l.how,
                l.off,
                order.iter().zip(&l.spots).map(|(w, p)| format!("#{} ({:.0},{:.0},{:.0})", w.id, p[0], p[1], p[2])).collect::<Vec<_>>().join(" ")
            ));
        }
        let ledger_land = if land.is_empty() {
            String::new()
        } else {
            format!(" land={}", land.iter().map(|(n, p)| format!("{n}:{:.0},{:.0},{:.0}", p[0], p[1], p[2])).collect::<Vec<_>>().join(";"))
        };
        let trip = Trip { tid, via: via.to_string(), dest, by: sender, by_name: by_name.clone(), hours, pos: [dx, dy, dz], space: dspace, at: now, acked: BTreeSet::new(), members, land };
        self.append(&format!("travel {tid} {via} {dest:X} {sender} {by_name} {hours:.3} {dx:.0} {dy:.0} {dz:.0} {dspace:X} {now:.0}{ledger_land}"));
        self.granted += 1;
        self.last_at = now;
        if !self.realm {
            self.clock_hours = Some(hours);
        }
        self.log.push(format!("travel: trip {tid} granted: {by_name}'s {via} to {dest:08X} ({hours:.1} game h) for {}", trip.members.iter().cloned().collect::<Vec<_>>().join(",")));
        let payload = trip.go(false, who);
        self.inflight = Some(trip);
        vec![Out { to: if self.realm { To::One(sender) } else { To::All }, name: "go", payload }]
    }

    fn on_done(&mut self, sender: u16, t: &[&str], who: &[Who], now: f64) {
        let Some(Ok(tid)) = t.first().map(|s| s.parse::<u64>()) else { return };
        let Some(name) = who.iter().find(|w| w.id == sender).map(|w| w.name.clone()) else { return };
        let trip = match (self.inflight.as_mut(), self.last.as_mut()) {
            (Some(i), _) if i.tid == tid => i,
            (_, Some(l)) if l.tid == tid => l,
            _ => return,
        };
        if trip.acked.insert(name.clone()) {
            let line = format!("travelack {tid} {name}");
            self.append(&line);
            self.log.push(format!("travel: {name} arrived (trip {tid})"));
        }
        self.settle(who, now);
    }

    pub fn summary(&self) -> String {
        format!("{} trips granted, {} refused, {} markers discovered by the party", self.granted, self.denied, self.discovered.len())
    }
}

pub fn encode(name: &str, payload: &str) -> Vec<u8> {
    crate::coop::encode_ns(NS, name, payload)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_trip_back_to_the_marker_the_party_walked_from_is_refused() {
        // batch-1202-0611 leg 5: landed at Riverwood-like A1 (7000) for an objective at 70000; 13000 down the road (x -6000, the road
        // runs away from the goal first) the walk left is longer than A1's straight line to the goal, and the party flew back
        let w = who(3);
        let mut t = Travel::open(None, false).with_places(places());
        for i in 1..=3 {
            seen(&mut t, i, false, -60000.0, "A1:3,B2:3,C3:3", 1.0, &w);
        }
        let go = |t: &mut Travel, id: u16, req: &str, now: f64| {
            let o = t.on_event(id, "ask", req, now, &w, Ctx::default());
            let tid = o[0].payload.split_whitespace().next().unwrap_or("").to_string();
            for i in 1..=3 {
                t.on_event(i, "done", &tid, now + 1.0, &w, Ctx::default());
            }
            o
        };
        assert_eq!(go(&mut t, 2, "a map A1 g=3C,70000,0", 10.0)[0].name, "go");
        for i in 1..=3 {
            seen(&mut t, i, false, -6000.0, "=", 60.0, &w);
        }
        let o = go(&mut t, 1, "b map A1 g=3C,70000,0", 70.0);
        assert_eq!((o[0].to.clone(), o[0].name), (To::One(1), "deny"), "{o:?}");
        assert!(o[0].payload.starts_with("b rewind 1,13000"), "{o:?}");
        // another marker nearer the objective is not a rewind
        assert_eq!(go(&mut t, 1, "c map C3 g=3C,70000,0", 80.0)[0].name, "go");
        // far from the marker (dragged off to another city): the same trip goes again
        let mut t = Travel::open(None, false).with_places(places());
        for i in 1..=3 {
            seen(&mut t, i, false, -60000.0, "A1:3,B2:3", 1.0, &w);
        }
        assert_eq!(go(&mut t, 2, "a map A1 g=3C,70000,0", 10.0)[0].name, "go");
        for i in 1..=3 {
            seen(&mut t, i, false, -40000.0, "=", 60.0, &w);
        }
        assert_eq!(go(&mut t, 1, "b map A1 g=3C,70000,0", 70.0)[0].name, "go");
        // another objective (far from the first): not this rule's
        for i in 1..=3 {
            seen(&mut t, i, false, 0.0, "=", 80.0, &w);
        }
        let o = go(&mut t, 1, "c map A1 g=3C,-50000,0", 90.0);
        assert!(!o[0].payload.contains("rewind"), "{o:?}");
    }

    /// batch-1202-0611 leg 5 (MQ105 10, one objective, two targets): P2's game shows the objective's far target (High Hrothgar, here
    /// 15000 past C3, where the trip lands: out of REACHED, as Riverwood was 31313 from it) and asks first; P1's and P3's show its other target (Ivarstead, here near A1). Each bot is the pilot's rule
    /// (pilot_travel.py `adopt`, brain_play.py `party_obj`): a `turnback` refusal sets its own target aside and, when the refusal names
    /// the party's objective, follows that one. -> each bot's goal at the end (None: standing with nothing to do).
    fn split_party_run() -> Vec<Option<(f64, f64)>> {
        let w = who(3);
        let mut t = Travel::open(None, false).with_places(places());
        for i in 1..=3 {
            seen(&mut t, i, false, -60000.0, "A1:3,B2:3,C3:3", 1.0, &w);
        }
        let mut goal: Vec<Option<(f64, f64)>> = vec![Some((7100.0, 0.0)), Some((85000.0, 0.0)), Some((7100.0, 0.0))];
        let mut ask = |t: &mut Travel, goal: &mut Vec<Option<(f64, f64)>>, id: u16, now: f64| {
            let Some((gx, gy)) = goal[id as usize - 1] else { return };
            let to = if gx > 40000.0 { "C3" } else { "A1" };
            let o = t.on_event(id, "ask", &format!("r{id}-{now} map {to} g=3C,{gx:.0},{gy:.0}"), now, &w, Ctx::default());
            if o[0].name == "go" {
                let tid = o[0].payload.split_whitespace().next().unwrap().to_string();
                for i in 1..=3 {
                    t.on_event(i, "done", &tid, now + 1.0, &w, Ctx::default());
                    seen(t, i, false, if to == "C3" { 70000.0 } else { 7000.0 }, "=", now + 1.5, &w);
                }
                return;
            }
            let why: Vec<&str> = o[0].payload.split_whitespace().collect();
            if why.get(1) == Some(&"turnback") {
                let d: Vec<&str> = why[2].split(',').collect();
                goal[id as usize - 1] = match (d.get(3).and_then(|x| x.parse().ok()), d.get(4).and_then(|y| y.parse().ok())) {
                    (Some(x), Some(y)) => Some((x, y)),
                    _ => None, // (its own set aside, nothing else marked: `goal: none`)
                };
            }
        };
        ask(&mut t, &mut goal, 2, 10.0); // (Bjorn's game asks first: the party travels for High Hrothgar)
        ask(&mut t, &mut goal, 1, 40.0);
        ask(&mut t, &mut goal, 3, 50.0);
        for (i, id) in [1u16, 2, 3].iter().enumerate() {
            ask(&mut t, &mut goal, *id, 70.0 + 10.0 * i as f64); // (each asks on for its goal: the same objective is never turned back)
        }
        goal
    }

    #[test]
    fn r212_one_objective_two_targets_the_party_follows_one_goal() {
        std::env::set_var("SK_TRAVEL_PARTY_GOAL", "0");
        let before = split_party_run();
        std::env::remove_var("SK_TRAVEL_PARTY_GOAL");
        assert_eq!(before, vec![None, Some((85000.0, 0.0)), None], "the round-211 split: two members idle");
        let after = split_party_run();
        assert_eq!(after, vec![Some((85000.0, 0.0)); 3], "all three on the party's one goal, none idle");
    }

    fn who(n: u16) -> Vec<Who> {
        (1..=n).map(|i| Who { id: i, name: format!("P{i}") }).collect()
    }

    fn seen(t: &mut Travel, id: u16, combat: bool, x: f64, mk: &str, now: f64, w: &[Who]) {
        t.on_event(id, "seen", &format!("{} 3C 0 {x} 0 {mk}", u8::from(combat)), now, w, Ctx::default());
    }

    /// The markers the tests' server knows: A1 at 7000, B2 at 100, C3 at 70000 (Tamriel), and an interior's D4.
    fn places() -> Places {
        Places::from_list("A1 3C 7000 0 0\nB2 3C 100 0 0\nC3 3C 70000 0 0\nD4 1234 5 5 5\n")
    }

    fn ledger(name: &str) -> PathBuf {
        let p = std::env::temp_dir().join(format!("sk-travel-test-{name}-{}", std::process::id()));
        let _ = std::fs::remove_file(&p);
        p
    }

    #[test]
    fn a_map_travel_to_a_discovered_marker_is_granted_once_for_the_whole_party() {
        let w = who(3);
        let mut t = Travel::open(None, false).with_places(places());
        seen(&mut t, 1, false, 0.0, "A1:3,B2:1", 1.0, &w);
        seen(&mut t, 2, false, 0.0, "C3:2", 1.0, &w);
        let o = t.on_event(1, "ask", "r1 map C3 70000 0 0 3C", 2.0, &w, Ctx::default()); // C3 is Bob's discovery: the party's
        assert_eq!(o.len(), 1);
        assert_eq!(o[0].to, To::All);
        let h = 70000.0 / WALK_SPEED * 20.0 / 3600.0; // (no navmesh in the test: the straight distance, at the default timescale 20)
        assert!(o[0].payload.starts_with(&format!("1 map C3 1 {h:.3} 70000 0 0 3C 0")), "{}", o[0].payload);
        assert_eq!(t.clock_hours, Some(h));
        // B2 is only shown, never visited: refused
        let mut t2 = Travel::open(None, false).with_places(places());
        seen(&mut t2, 1, false, 0.0, "A1:3,B2:1", 1.0, &w);
        let o = t2.on_event(1, "ask", "r2 map B2 100 0 0 3C", 2.0, &w, Ctx::default());
        assert_eq!(o[0].name, "deny");
        assert!(o[0].payload.starts_with("r2 unknown B2"));
    }

    #[test]
    fn simultaneous_proposals_exactly_one_wins() {
        let w = who(3);
        let mut t = Travel::open(None, false).with_places(places());
        seen(&mut t, 1, false, 0.0, "A1:3,B2:3,C3:3", 1.0, &w);
        let a = t.on_event(1, "ask", "r1 map A1 100 0 0 3C", 2.0, &w, Ctx::default());
        let b = t.on_event(2, "ask", "r1 map B2 100 0 0 3C", 2.0, &w, Ctx::default());
        let c = t.on_event(3, "ask", "r1 map C3 100 0 0 3C", 2.0, &w, Ctx::default());
        assert_eq!(a[0].name, "go");
        assert!(b[0].payload.starts_with("r1 busy") && c[0].payload.starts_with("r1 busy"));
        assert_eq!(b[0].to, To::One(2));
        assert_eq!(t.granted, 1);
    }

    #[test]
    fn combat_a_vote_and_a_cooldown_refuse() {
        let w = who(2);
        let mut t = Travel::open(None, false).with_places(places());
        seen(&mut t, 1, false, 0.0, "A1:3", 1.0, &w);
        seen(&mut t, 2, true, 0.0, "-", 1.0, &w);
        let o = t.on_event(1, "ask", "r1 map A1 100 0 0 3C", 2.0, &w, Ctx::default());
        assert!(o[0].payload.starts_with("r1 combat P2"), "{}", o[0].payload);
        // a stale combat report does not hold the party
        let o = t.on_event(1, "ask", "r2 map A1 100 0 0 3C", 30.0, &w, Ctx::default());
        assert_eq!(o[0].name, "go");
        let mut t = Travel::open(None, false).with_places(places());
        seen(&mut t, 1, false, 0.0, "A1:3", 1.0, &w);
        let o = t.on_event(1, "ask", "r3 map A1 100 0 0 3C", 2.0, &w, Ctx { vote_open: true, ..Ctx::default() });
        assert!(o[0].payload.starts_with("r3 vote"));
        t.on_event(1, "ask", "r4 map A1 100 0 0 3C", 3.0, &w, Ctx::default());
        t.on_event(1, "done", "1", 4.0, &w, Ctx::default());
        t.on_event(2, "done", "1", 4.0, &w, Ctx::default());
        assert!(t.inflight().is_none());
        let o = t.on_event(1, "ask", "r5 map A1 100 0 0 3C", 5.0, &w, Ctx::default());
        assert!(o[0].payload.starts_with("r5 cooldown"));
    }

    #[test]
    fn a_carriage_needs_the_stop_close_and_a_capital_on_the_map() {
        let w = who(2);
        let mut t = Travel::open(None, false).with_places(places());
        // 1000 from Solitude's carriage (its marker 4D0F4 discovered); Riften (1C390) only shown on the map. The game's own numbers
        // (here a made-up spot) are ignored: the party goes to Riften's drop point B0A00 by the server's table.
        let at_solitude = |t: &mut Travel, dx: f64| {
            t.on_event(1, "seen", &format!("0 37EDF 0 {} 99757.7 4D0F4:3,1C390:1", -73699.7 + dx), 1.0, &w, Ctx::default());
        };
        at_solitude(&mut t, 1000.0);
        let o = t.on_event(1, "ask", "r1 cart 1C390 4D0F4 1 2 3 3C", 2.0, &w, Ctx::default());
        assert_eq!(o[0].name, "go", "{o:?}");
        assert!(o[0].payload.starts_with("1 cart B0A00 1 "), "{}", o[0].payload);
        assert!(o[0].payload.contains(" 172723 -91018 11103 3C 0"), "{}", o[0].payload);
        let mut t = Travel::open(None, false).with_places(places());
        at_solitude(&mut t, 9000.0);
        let o = t.on_event(1, "ask", "r2 cart 1C390 4D0F4", 2.0, &w, Ctx::default());
        assert!(o[0].payload.starts_with("r2 nostop 4D0F4"), "{o:?}");
        // not a capital; a capital with no carriage (Dawnstar) as the stop; the destination as its own stop
        let o = t.on_event(1, "ask", "r3 cart 99 4D0F4", 2.0, &w, Ctx::default());
        assert!(o[0].payload.starts_with("r3 unknown 99"));
        let mut t = Travel::open(None, false).with_places(places());
        t.on_event(1, "seen", "0 3C 0 30808 106138 1773A:3,1C390:1", 1.0, &w, Ctx::default());
        let o = t.on_event(1, "ask", "r4 cart 1C390 1773A", 2.0, &w, Ctx::default());
        assert!(o[0].payload.starts_with("r4 nostop 1773A"), "{o:?}");
    }

    // ---- (mq-run round 276) the party's map, a campaign fact; the setback margin ----

    fn seen_at(t: &mut Travel, id: u16, x: f64, y: f64, mk: &str, now: f64, w: &[Who]) {
        t.on_event(id, "seen", &format!("0 3C 0 {x} {y} {mk}"), now, w, Ctx::default());
    }

    #[test]
    fn r276_the_party_map_is_seeded_once_then_grows_only_by_validated_discoveries_and_survives_a_restart() {
        let w = who(3);
        let l = ledger("r276-marks");
        let mut t = Travel::open(Some(l.clone()), false).with_places(places()).with_marks(true);
        seen_at(&mut t, 1, 0.0, 0.0, "-", 1.0, &w); // (an empty map: a save not loaded yet, the window stays shut)
        assert!(t.discovered().is_empty());
        seen_at(&mut t, 1, 0.0, 0.0, "A1:3,B2:1", 2.0, &w);
        seen_at(&mut t, 2, 0.0, 0.0, "C3:3", 50.0, &w); // (another game's clean save, inside the seed window)
        assert_eq!(t.discovered().iter().copied().collect::<Vec<_>>(), vec![0xA1, 0xC3]);
        assert_eq!(std::mem::take(&mut t.fresh), vec![0xA1, 0xC3], "the seed is told to every game");
        // after the window a game's map adds nothing (round 275: one game's map is not the party's)
        seen_at(&mut t, 3, 0.0, 0.0, "B2:3,EE:3", 2.0 + SEED_WINDOW + 1.0, &w);
        assert!(!t.discovered().contains(&0xB2));
        // a validated discovery: the first of two games in one tick is new, the second a duplicate (exactly once); unreal never
        assert!(t.discover(0xB2));
        assert!(!t.discover(0xB2));
        assert!(!t.discover(0xEE));
        assert_eq!(std::mem::take(&mut t.fresh), vec![0xB2]);
        // restart: the set comes back whole (a late joiner is told all of it), the seed window stays shut
        let mut t2 = Travel::open(Some(l.clone()), false).with_places(places()).with_marks(true);
        assert_eq!(t2.discovered().len(), 3);
        assert_eq!(t2.fresh.len(), 3, "the restored set is told to every game again");
        seen_at(&mut t2, 1, 0.0, 0.0, "D4:3", 3.0, &w);
        assert!(!t2.discovered().contains(&0xD4), "a restored campaign is past its seed");
        // off (SK_PARTY_MARKS=0): the old union of every game's map
        let mut t3 = Travel::open(None, false).with_places(places()).with_marks(false);
        seen_at(&mut t3, 1, 0.0, 0.0, "A1:3", 1.0, &w);
        seen_at(&mut t3, 2, 0.0, 0.0, "C3:3", 9999.0, &w);
        assert_eq!(t3.discovered().len(), 2);
        assert!(t3.fresh.is_empty());
        let _ = std::fs::remove_file(&l);
    }

    #[test]
    fn r276_a_discovery_is_taken_only_near_a_real_marker() {
        let w = who(1);
        let mut t = Travel::open(None, false).with_places(places()).with_marks(true);
        assert_eq!(t.mark_check(1, 0xA1, Some((0x3C, [6000.0, 500.0])), 1.0), None);
        assert_eq!(t.mark_check(1, 0xA1, Some((0x1A26F, [6000.0, 500.0])), 1.0), None, "a city's worldspace is Tamriel's frame");
        assert!(t.mark_check(1, 0xC3, Some((0x3C, [0.0, 0.0])), 1.0).is_some(), "70000 away");
        assert!(t.mark_check(1, 0xEE, Some((0x3C, [0.0, 0.0])), 1.0).is_some(), "not a marker");
        assert!(t.mark_check(1, 0xA1, None, 1.0).is_some(), "nowhere known");
        seen_at(&mut t, 1, 69000.0, 0.0, "=", 1.0, &w);
        assert_eq!(t.mark_check(1, 0xC3, None, 2.0), None, "from its seen");
        let r = Travel::open(None, true).with_places(places()).with_marks(true);
        assert!(r.mark_check(1, 0xA1, Some((0x3C, [7000.0, 0.0])), 1.0).is_some(), "a realm keeps each player's own map");
    }

    /// (mq-run round 287) run.py travel case 8's first run: Cat's `seen` said 60000 out, but her game's live pose orbited the origin,
    /// 7000 from C3, and her discovery of C3 was taken. The server's rule is right (the live pose is where the player is; `seen` is only
    /// the fallback); the case now stands her there (`--at 60000,0`).
    #[test]
    fn r287_the_live_pose_not_an_old_seen_decides_a_discovery() {
        let w = who(1);
        let mut t = Travel::open(None, false).with_places(places()).with_marks(true);
        seen_at(&mut t, 1, 60000.0, 0.0, "=", 1.0, &w);
        // (this table's A1 at 7000 is the case's C3)
        assert_eq!(t.mark_check(1, 0xA1, Some((0x3C, [300.0, 0.0])), 2.0), None, "standing 6700 from it: taken, whatever `seen` said");
        assert!(t.mark_check(1, 0xA1, Some((0x3C, [60000.0, 0.0])), 2.0).is_some(), "standing 53000 from it: refused");
        assert!(t.mark_check(1, 0xA1, Some((0, [300.0, 0.0])), 2.0).is_some(), "no pose space: its seen (60000 out) decides");
    }

    /// batch-1203-0647 leg 08 (round 275), trip 8: the goal 8940 from Riften's carriage drop; the members 20921 from the goal (12045..22751
    /// from the drop); Bjorn's game asked Whiterun "then a carriage", about 146,000 farther from the goal.
    fn r275_leg08(members_off: [f64; 2]) -> (Travel, Vec<Who>, String) {
        let w = who(3);
        let mut t = Travel::open(None, false).with_places(Places::from_list("162CE 3C 17412.5 -11381.7 -4735.9\n1C390 3C 172723.1 -91017.9 11103.4\n")).with_marks(true);
        let (gx, gy) = (172723.1 - 8940.0, -91017.9);
        for i in 1..=3 {
            seen_at(&mut t, i, gx + members_off[0], gy + members_off[1], "162CE:3,1C390:3", 1.0, &w);
        }
        (t, w, format!("g=3C,{gx:.0},{gy:.0}"))
    }

    #[test]
    fn r276_a_trip_that_sets_the_party_150000_back_is_refused_past_walking_range() {
        let (mut t, w, g) = r275_leg08([0.0, 20921.0]);
        let o = t.on_event(2, "ask", &format!("r8 map 162CE {g} via=1C390"), 2.0, &w, Ctx::default());
        assert_eq!(o.len(), 1);
        assert!(o[0].name == "deny" && o[0].payload.starts_with("r8 setback P") && o[0].payload.contains(",20921"), "{}", o[0].payload);
        // off (SK_TRAVEL_SETBACK=0): the old rule, which let it through at 20921
        let (mut t, w, g) = r275_leg08([0.0, 20921.0]);
        t.setback = false;
        let o = t.on_event(2, "ask", &format!("r8 map 162CE {g} via=1C390"), 2.0, &w, Ctx::default());
        assert_eq!(o[0].name, "go");
    }

    #[test]
    fn r276_a_far_carriage_plan_and_a_town_visit_are_still_granted() {
        // trip 2's shape: the party 136965 from the goal; Whiterun is 166634 from it, its carriage's ride ends 8940 from it
        let (mut t, w, g) = r275_leg08([-136965.0, 0.0]);
        let o = t.on_event(1, "ask", &format!("r2 map 162CE {g} via=1C390"), 2.0, &w, Ctx::default());
        assert_eq!(o[0].name, "go", "{}", o[0].payload);
        // the same flight with no carriage named is 29669 back: refused
        let (mut t, w, g) = r275_leg08([-136965.0, 0.0]);
        let o = t.on_event(1, "ask", &format!("r2 map 162CE {g}"), 2.0, &w, Ctx::default());
        assert!(o[0].payload.starts_with("r2 setback"), "{}", o[0].payload);
        // a human's map pick (a town visit) names no objective: not measured
        let (mut t, w, _) = r275_leg08([0.0, 20921.0]);
        let o = t.on_event(1, "ask", "r3 map 162CE", 2.0, &w, Ctx::default());
        assert_eq!(o[0].name, "go");
    }

    /// batch-1207-0256 leg 5c: Ustengrav's door the objective, Whiterun's marker and Solitude Military Camp's the party's map.
    fn r412_leg5c() -> (Travel, Vec<Who>, &'static str) {
        let w = who(3);
        let t = Travel::open(None, false).with_places(Places::from_list("162CE 3C 19581 -7498 -3500\nEC194 3C -81877 95253 -9000\nA1 3C -30000 80000 0\n")).with_marks(true);
        (t, w, "g=3C,-22756,87923")
    }
    const R412_WHITERUN: (f64, f64) = (19581.0, -7498.0);
    const R412_CAMP: (f64, f64) = (-81877.0, 95253.0);
    /// every member stands at `at` and `asker` asks; a granted trip is acked by all -> the answer's name and payload
    fn r412_ask(t: &mut Travel, w: &[Who], at: (f64, f64), ask: &str, now: f64) -> (&'static str, String) {
        for i in 1..=3 {
            seen_at(t, i, at.0, at.1, "162CE:3,EC194:3,A1:3", now, w);
        }
        let o = t.on_event(1, "ask", ask, now, w, Ctx::default());
        assert_eq!(o.len(), 1, "{ask}");
        if o[0].name == "go" {
            let tid = o[0].payload.split(' ').next().unwrap().to_string();
            for i in 1..=3 {
                t.on_event(i, "done", &tid, now + 1.0, w, Ctx::default());
            }
        }
        (o[0].name, o[0].payload.clone())
    }

    #[test]
    fn r412_the_logged_alternation_is_refused_at_its_first_return_and_the_carriage_plan_is_granted() {
        // as logged: from Whiterun's landing to the camp (58996 from the door), back "for the carriage", and to the camp again
        let (mut t, w, g) = r412_leg5c();
        assert_eq!(r412_ask(&mut t, &w, R412_WHITERUN, &format!("r1 map EC194 {g}"), 10.0).0, "go");
        assert_eq!(r412_ask(&mut t, &w, R412_CAMP, &format!("r2 map 162CE {g} via=177B0"), 20.0).0, "go", "the carriage plan: its ride ends 26482 from the door");
        let (n, p) = r412_ask(&mut t, &w, R412_WHITERUN, &format!("r3 map EC194 {g}"), 30.0);
        assert!(n == "deny" && p.starts_with("r3 bounce EC194,"), "the first return: {n} {p}");
        // off (SK_TRAVEL_BOUNCE=0): granted, as on e136eec1
        let mut off = r412_leg5c().0;
        off.bounce = false;
        assert_eq!(r412_ask(&mut off, &w, R412_WHITERUN, &format!("r1 map EC194 {g}"), 10.0).0, "go");
        assert_eq!(r412_ask(&mut off, &w, R412_CAMP, &format!("r2 map 162CE {g} via=177B0"), 20.0).0, "go");
        assert_eq!(r412_ask(&mut off, &w, R412_WHITERUN, &format!("r3 map EC194 {g}"), 30.0).0, "go");
        // ... and every one after it (164 trips in 36 minutes)
        for k in 0..20 {
            let (n, p) = r412_ask(&mut t, &w, R412_WHITERUN, &format!("r{} map EC194 {g}", 4 + k), 40.0 + 13.0 * f64::from(k));
            assert!(n == "deny" && p.contains(" bounce "), "{n} {p}");
        }
        // the plan's second step, from the stop: granted
        let (n, p) = r412_ask(&mut t, &w, (17412.5, -11381.7), &format!("r30 cart 177B0 162CE {g}"), 320.0);
        assert_eq!(n, "go", "{p}");
        // from Morthal's drop (26482 from the door) no flight back to either
        assert!(r412_ask(&mut t, &w, (-38640.0, 66734.0), &format!("r31 map EC194 {g}"), 330.0).1.contains(" bounce "));
        assert!(r412_ask(&mut t, &w, (-38640.0, 66734.0), &format!("r32 map 162CE {g}"), 340.0).1.contains(" bounce "));
        assert_eq!(t.granted, 3);
    }

    #[test]
    fn r412_the_plan_started_at_the_camp_is_granted_and_its_undoing_refused() {
        let (mut t, w, g) = r412_leg5c();
        assert_eq!(r412_ask(&mut t, &w, R412_CAMP, &format!("r1 map 162CE {g} via=177B0"), 10.0).0, "go");
        // (not a return to a marker left by a trip: the landing is 33092 farther from the door than the plan's ride ends)
        let (n, p) = r412_ask(&mut t, &w, R412_WHITERUN, &format!("r2 map EC194 {g}"), 20.0);
        assert!(n == "deny" && p.starts_with("r2 bounce EC194,59574,26482"), "{n} {p}");
        // a nearer landing is no bounce
        assert_eq!(r412_ask(&mut t, &w, R412_WHITERUN, &format!("r3 map A1 {g}"), 30.0).0, "go");
    }

    #[test]
    fn r412_the_bounce_rule_ends_with_its_objective() {
        // another objective: the party's map is whole again
        let (mut t, w, g) = r412_leg5c();
        assert_eq!(r412_ask(&mut t, &w, R412_WHITERUN, &format!("r1 map EC194 {g}"), 10.0).0, "go");
        assert_eq!(r412_ask(&mut t, &w, R412_CAMP, &format!("r2 map 162CE {g} via=177B0"), 20.0).0, "go");
        assert_eq!(r412_ask(&mut t, &w, R412_WHITERUN, "r3 map EC194 g=3C,-81000,96000", 30.0).0, "go", "the camp is the new objective's own marker");
        // reached: a member at the door ends it
        let (mut t, w, g) = r412_leg5c();
        assert_eq!(r412_ask(&mut t, &w, R412_WHITERUN, &format!("r1 map EC194 {g}"), 10.0).0, "go");
        assert_eq!(r412_ask(&mut t, &w, R412_CAMP, &format!("r2 map 162CE {g} via=177B0"), 20.0).0, "go");
        seen_at(&mut t, 2, -22756.0, 87000.0, "=", 29.0, &w);
        assert_eq!(r412_ask(&mut t, &w, R412_WHITERUN, &format!("r3 map EC194 {g}"), 30.0).0, "go");
        // a human's map pick names no objective: never held, and it ends the trail (the party chose to go there)
        let (mut t, w, g) = r412_leg5c();
        assert_eq!(r412_ask(&mut t, &w, R412_WHITERUN, &format!("r1 map EC194 {g}"), 10.0).0, "go");
        assert_eq!(r412_ask(&mut t, &w, R412_CAMP, "r2 map 162CE", 20.0).0, "go");
        assert_eq!(r412_ask(&mut t, &w, R412_WHITERUN, &format!("r3 map EC194 {g}"), 30.0).0, "go");
        // no trip for the objective for OBJECTIVE_HOLD: the trail is forgotten (a party stuck where its trips left it is not held for ever)
        let (mut t, w, g) = r412_leg5c();
        assert_eq!(r412_ask(&mut t, &w, R412_WHITERUN, &format!("r1 map EC194 {g}"), 10.0).0, "go");
        assert_eq!(r412_ask(&mut t, &w, R412_CAMP, &format!("r2 map 162CE {g} via=177B0"), 20.0).0, "go");
        assert!(r412_ask(&mut t, &w, R412_WHITERUN, &format!("r3 map EC194 {g}"), 20.0 + OBJECTIVE_HOLD - 1.0).1.contains(" bounce "));
        assert_eq!(r412_ask(&mut t, &w, R412_WHITERUN, &format!("r4 map EC194 {g}"), 21.0 + OBJECTIVE_HOLD).0, "go");
    }

    #[test]
    fn r412_whatever_a_game_asks_for_one_objective_no_marker_left_by_a_trip_is_landed_at_again() {
        // a modified game asking at random among the party's markers and carriage plans, for goals by each capital
        let mut rng = 0x9E3779B97F4A7C15u64;
        let mut next = move |n: usize| {
            rng ^= rng << 13;
            rng ^= rng >> 7;
            rng ^= rng << 17;
            (rng % n as u64) as usize
        };
        let list: String = CAPITALS.iter().map(|c| format!("{:X} 3C {} {} 0\n", c.marker, c.pos[0] + 2500.0, c.pos[1] + 2500.0)).collect();
        let mk: String = CAPITALS.iter().map(|c| format!("{:X}:3", c.marker)).collect::<Vec<_>>().join(",");
        for goal in CAPITALS.iter() {
            let w = who(3);
            let mut t = Travel::open(None, false).with_places(Places::from_list(&list)).with_marks(true);
            let g = format!("g=3C,{:.0},{:.0}", goal.pos[0] + 9000.0, goal.pos[1] - 9000.0);
            let mut at = CAPITALS[next(9)].pos;
            let (mut left, mut here, mut granted): (BTreeSet<u32>, Option<u32>, u32) = (BTreeSet::new(), None, 0);
            for k in 0..200 {
                let now = 10.0 + 6.0 * f64::from(k);
                for i in 1..=3 {
                    seen_at(&mut t, i, at[0], at[1], &mk, now, &w);
                }
                let to = &CAPITALS[next(9)];
                let ask = match next(3) {
                    0 => format!("q{k} map {:X} {g}", to.marker),
                    1 => format!("q{k} map {:X} {g} via={:X}", to.marker, CAPITALS[next(9)].marker),
                    _ => format!("q{k} cart {:X} {:X} {g}", to.marker, CAPITALS[next(5)].marker),
                };
                let o = t.on_event(1, "ask", &ask, now, &w, Ctx::default());
                if o[0].name != "go" {
                    continue;
                }
                let tid = o[0].payload.split(' ').next().unwrap().to_string();
                for i in 1..=3 {
                    t.on_event(i, "done", &tid, now + 1.0, &w, Ctx::default());
                }
                assert!(!left.contains(&to.marker), "goal by {:X}: {ask} landed at a marker the party had left by a trip ({left:X?})", goal.marker);
                if let Some(h) = here.filter(|h| *h != to.marker) {
                    left.insert(h);
                }
                here = Some(to.marker);
                at = to.pos;
                granted += 1;
            }
            assert!(granted <= 9, "goal by {:X}: {granted} trips", goal.marker);
        }
    }

    #[test]
    fn a_modified_game_cannot_send_the_party_anywhere() {
        let w = who(2);
        // its own numbers: ignored (A1 stands at 7000 by the server's table: 7000 / 80.10 x 20 / 3600 = 0.486 game h)
        let mut t = Travel::open(None, false).with_places(places());
        seen(&mut t, 1, false, 0.0, "A1:3", 1.0, &w);
        let o = t.on_event(1, "ask", "r1 map A1 999999 999999 0 1234", 2.0, &w, Ctx::default());
        assert!(o[0].payload.starts_with("1 map A1 1 0.486 7000 0 0 3C 0"), "{}", o[0].payload);
        // a made-up marker claimed as discovered: never a party fact, refused
        let mut t = Travel::open(None, false).with_places(places());
        seen(&mut t, 1, false, 0.0, "EE:3", 1.0, &w);
        assert!(!t.discovered().contains(&0xEE));
        let o = t.on_event(1, "ask", "r2 map EE", 2.0, &w, Ctx::default());
        assert!(o[0].payload.starts_with("r2 unknown EE"), "{o:?}");
        // no world data: map trips are refused (unseeded); a capital's discovery is still known (the server's own table)
        let mut t = Travel::open(None, false);
        seen(&mut t, 1, false, 0.0, "A1:3,162CE:3", 1.0, &w);
        assert!(t.discovered().contains(&0x162CE) && !t.discovered().contains(&0xA1));
        let o = t.on_event(1, "ask", "r3 map 162CE", 2.0, &w, Ctx::default());
        assert!(o[0].payload.starts_with("r3 unseeded 162CE"), "{o:?}");
    }

    #[test]
    fn places_from_the_world_export_map_markers_only_in_tamriels_frame() {
        let w = "C D74 0 3C 0 0 0 1\nC 1A270 0 1A26F 0 0 0 1\nC 5000 0 0 1 0 0 0\n\
                 R 162A4 10 D74 21941.0 -44792.0 -140.0 0 0 0\nR 162CE 10 1A270 19855.2 -7422.5 -3582.6 0 0 0\n\
                 R 108D8D 34 D74 17412.5 -11381.7 -4735.9 0 0 0\nR 6000 10 5000 1 2 3 0 0 0\nR 7000 10 FFFF 1 2 3 0 0 0\n";
        let p = Places::from_world(w);
        assert_eq!(p.len(), 3, "{p:?}");
        assert_eq!((p.markers[&0x162A4].space, p.markers[&0x162A4].pos), (0x3C, [21941.0, -44792.0, -140.0]));
        assert_eq!(p.markers[&0x162CE].space, 0x3C, "Whiterun's marker stands in the city's worldspace: Tamriel's frame");
        assert_eq!(p.markers[&0x6000].space, 0x5000, "an interior's marker: the cell");
        assert!(!p.markers.contains_key(&0x108D8D), "an XMarkerHeading is no map marker");
    }

    #[test]
    fn a_member_who_dropped_mid_travel_gets_it_on_return_exactly_once_and_the_ledger_keeps_it() {
        let p = ledger("replay");
        let w = who(3);
        let mut t = Travel::open(Some(p.clone()), false).with_places(places());
        seen(&mut t, 1, false, 0.0, "A1:3", 1.0, &w);
        t.on_event(1, "ask", "r1 map A1 7000 0 0 3C", 2.0, &w, Ctx::default());
        t.on_event(1, "done", "1", 3.0, &w, Ctx::default());
        t.on_event(1, "done", "1", 3.5, &w, Ctx::default()); // a duplicate ack: one line
        t.on_event(2, "done", "1", 3.0, &w, Ctx::default());
        // P3 drops before arriving
        let w2 = who(2);
        t.on_leave(3, &w2, 4.0);
        assert!(t.inflight().is_none(), "the trip closes when everyone still here arrived");
        // a server restart on the same ledger
        let mut t = Travel::open(Some(p.clone()), false).with_places(places());
        assert!(t.discovered().contains(&0xA1));
        assert_eq!(t.last().map(|l| l.acked.len()), Some(2));
        let o = t.on_join(7, "P3", 60.0);
        assert_eq!(o.len(), 1);
        assert!(o[0].payload.starts_with("1 map A1") && o[0].payload.ends_with(" 1"), "{}", o[0].payload);
        assert_eq!(t.clock_hours, None, "a replay never moves the clock");
        let o = t.on_join(8, "P1", 60.0);
        assert!(o.is_empty(), "who arrived is not sent it again");
        t.on_event(7, "done", "1", 61.0, &[Who { id: 7, name: "P3".into() }], Ctx::default());
        assert!(t.on_join(9, "P3", 62.0).is_empty(), "acked once: never again");
        assert!(t.on_join(10, "P4", 10_000.0).is_empty(), "too old to replay");
        let text = std::fs::read_to_string(&p).unwrap();
        assert_eq!(text.lines().filter(|l| l.starts_with("travelack 1 P1")).count(), 1);
        let _ = std::fs::remove_file(&p);
        // the next trip id carries on after a restart
        let p = ledger("tid");
        let mut t = Travel::open(Some(p.clone()), false).with_places(places());
        seen(&mut t, 1, false, 0.0, "A1:3", 1.0, &w);
        t.on_event(1, "ask", "r1 map A1 7000 0 0 3C", 2.0, &w, Ctx::default());
        let mut t = Travel::open(Some(p.clone()), false).with_places(places());
        seen(&mut t, 1, false, 0.0, "=", 100.0, &w);
        let o = t.on_event(1, "ask", "r2 map A1 7000 0 0 3C", 100.0, &w, Ctx::default());
        assert!(o[0].payload.starts_with("2 map"), "{o:?}");
        let _ = std::fs::remove_file(&p);
    }

    #[test]
    fn a_realm_moves_only_the_asker_and_no_clock() {
        let w = who(2);
        let mut t = Travel::open(None, true).with_places(places());
        seen(&mut t, 1, false, 0.0, "A1:3", 1.0, &w);
        let o = t.on_event(1, "ask", "r1 map A1 7000 0 0 3C", 2.0, &w, Ctx::default());
        assert_eq!(o[0].to, To::One(1));
        assert_eq!(t.clock_hours, None);
        assert!(t.on_join(2, "P2", 3.0).is_empty());
    }

    #[test]
    fn hours_follow_the_engines_rule() {
        // Riverwood's marker to Whiterun's, straight about 27000: 27000 / 80.10 s of walking = 337 s, x timescale 20 = 1.87 game h
        let h = hours_for(Some((0x3C, 0.0, 0.0)), 0x3C, [27000.0, 0.0, 0.0], 20.0, None, 0.0);
        assert!((h - 27000.0 / 80.10 * 20.0 / 3600.0).abs() < 1e-9 && (h - 1.873).abs() < 0.001, "{h}");
        // the navmesh route's length wins over the straight line; the timescale scales it; 0 is the default 20
        assert!((hours_for(Some((0x3C, 0.0, 0.0)), 0x3C, [27000.0, 0.0, 0.0], 20.0, Some(36000.0), 0.0) - 36000.0 / 80.10 * 20.0 / 3600.0).abs() < 1e-9);
        assert!((hours_for(Some((0x3C, 0.0, 0.0)), 0x3C, [27000.0, 0.0, 0.0], 10.0, None, 0.0) - h / 2.0).abs() < 1e-9);
        assert_eq!(hours_for(Some((0x3C, 0.0, 0.0)), 0x3C, [27000.0, 0.0, 0.0], 0.0, None, 0.0), h);
        // the engine's: no distance, no time
        assert_eq!(hours_for(Some((0x3C, 0.0, 0.0)), 0x3C, [0.0, 0.0, 0.0], 20.0, None, 0.0), 0.0);
        assert_eq!(hours_for(Some((0x3C, 0.0, 0.0)), 0x3C, [1e9, 0.0, 0.0], 20.0, None, 0.0), MAX_HOURS);
        assert_eq!(hours_for(None, 0x3C, [1.0, 0.0, 0.0], 20.0, None, 0.0), OTHER_HOURS);
        // (the asker's speed: SpeedMult 200 halves the trip; a factor past the bounds is held to them)
        assert!((hours_for(Some((0x3C, 0.0, 0.0)), 0x3C, [27000.0, 0.0, 0.0], 20.0, None, 2.0) - h / 2.0).abs() < 1e-9);
        assert!((hours_for(Some((0x3C, 0.0, 0.0)), 0x3C, [27000.0, 0.0, 0.0], 20.0, None, 1e6) - h / SPEED_MAX).abs() < 1e-9);
        assert!((hours_for(Some((0x3C, 0.0, 0.0)), 0x3C, [27000.0, 0.0, 0.0], 20.0, None, 1e-6) - h / SPEED_MIN).abs() < 1e-9);
        assert_eq!(hours_for(Some((0x3C, 0.0, 0.0)), 0x1234, [1.0, 0.0, 0.0], 20.0, None, 0.0), OTHER_HOURS);
    }

    #[test]
    fn a_granted_trip_uses_the_navmesh_route_and_the_clocks_timescale() {
        let w = who(2);
        let mut t = Travel::open(None, false).with_places(places());
        seen(&mut t, 1, false, 0.0, "C3:3", 1.0, &w);
        let route = |sp: u32, f: [f64; 2], to: [f64; 3]| (sp == 0x3C && f == [0.0, 0.0] && to[0] == 70000.0).then_some(91000.0);
        let o = t.on_event(1, "ask", "r1 map C3", 2.0, &w, Ctx { timescale: 30.0, route: Some(&route), ..Ctx::default() });
        assert_eq!(o.len(), 1, "{}", o.len());
        assert_eq!(t.clock_hours, Some(91000.0 / WALK_SPEED * 30.0 / 3600.0));
    }

    /// Whiterun's stable yard by its driver Bjorlam (the gym's travel-cart-talk): within STOP_RANGE of Whiterun's carriage.
    fn at_whiterun(t: &mut Travel, id: u16, now: f64, w: &[Who]) {
        t.on_event(id, "seen", "0 3C 0 17811 -12495 -", now, w, Ctx::default());
    }

    #[test]
    fn a_carriage_line_is_one_party_trip_to_the_lines_destination_from_the_game_data() {
        // every vanilla destination line maps to a reference CarriageSystemScript fast travels to; the nine capitals' to their drop
        // points (the CAPITALS table), the ten towns' to their map markers
        assert_eq!(CARRIAGE_LINES.len(), 56);
        for (info, _) in CARRIAGE_LINES {
            let r = carriage_line(info).expect("a destination");
            assert!(capital_by_drop(r).is_some() || (0x162A4..=0x177E4).contains(&r), "{info:X} -> {r:X}");
        }
        assert_eq!(CARRIAGE_DESTS.iter().filter(|d| capital_by_drop(d.2).is_some()).count(), 9);
        assert_eq!(carriage_line(0x1094CA), Some(0xB0A00), "Whiterun's 'Riften. (20 gold)' (batch-1122-1324)");
        assert_eq!(carriage_line(0x13698), None);
        let w = who(3);
        let mut t = Travel::open(None, false).with_places(places());
        at_whiterun(&mut t, 2, 1.0, &w); // (P2, not the host, talked)
        let o = t.on_line(2, 1, 3, 0x1094CA, 2.0, &w, Ctx::default());
        assert_eq!(o.len(), 1, "{o:?}");
        assert_eq!((o[0].to.clone(), o[0].name), (To::All, "go"));
        assert!(o[0].payload.starts_with("1 cart B0A00 2 ") && o[0].payload.contains(" 172723 -91018 11103 3C 0"), "{}", o[0].payload);
        assert!(t.clock_hours.is_some(), "the clock moves once, here");
        // the same line again (a repeat of the step): nothing, not a refusal, not a second trip
        assert!(t.on_line(2, 1, 3, 0x1094CA, 2.5, &w, Ctx::default()).is_empty());
        // not a carriage line: nothing
        assert!(t.on_line(2, 1, 4, 0x13698, 9.0, &w, Ctx::default()).is_empty());
        assert_eq!(t.granted, 1);
    }

    #[test]
    fn a_carriage_line_is_refused_like_any_trip_and_the_talker_is_told() {
        let w = who(3);
        // a member fighting
        let mut t = Travel::open(None, false).with_places(places());
        at_whiterun(&mut t, 1, 1.0, &w);
        seen(&mut t, 3, true, 0.0, "-", 1.0, &w);
        let o = t.on_line(1, 1, 3, 0x1094CA, 2.0, &w, Ctx::default());
        assert_eq!((o[0].to.clone(), o[0].name), (To::One(1), "deny"));
        assert!(o[0].payload.starts_with("l1-3 combat P3"), "{o:?}");
        // a vote open; another trip in flight
        let mut t = Travel::open(None, false).with_places(places());
        at_whiterun(&mut t, 1, 1.0, &w);
        let o = t.on_line(1, 1, 3, 0x1094CA, 2.0, &w, Ctx { vote_open: true, ..Ctx::default() });
        assert!(o[0].payload.starts_with("l1-3 vote"), "{o:?}");
        seen(&mut t, 1, false, 0.0, "A1:3", 3.0, &w);
        assert_eq!(t.on_event(1, "ask", "r1 map A1", 3.0, &w, Ctx::default())[0].name, "go");
        at_whiterun(&mut t, 1, 3.5, &w);
        let o = t.on_line(1, 2, 3, 0x1094CA, 4.0, &w, Ctx::default());
        assert!(o[0].payload.starts_with("l2-3 busy"), "{o:?}");
        // far from any carriage; a line to the talker's own town; a town's marker the server does not know
        let mut t = Travel::open(None, false).with_places(places());
        seen(&mut t, 1, false, 50000.0, "-", 1.0, &w);
        assert!(t.on_line(1, 1, 3, 0x1094CA, 2.0, &w, Ctx::default())[0].payload.starts_with("l1-3 nostop"));
        at_whiterun(&mut t, 1, 2.0, &w);
        assert!(t.on_line(1, 2, 3, 0x1094C8, 2.0, &w, Ctx::default())[0].payload.starts_with("l2-3 bad 108D8D"));
        assert!(t.on_line(1, 3, 3, 0x3007A71, 2.0, &w, Ctx::default())[0].payload.starts_with("l3-3 unknown 162A4"), "Riverwood: not in the test's places");
        let mut t = Travel::open(None, false).with_places(Places::from_list("162A4 3C 21000 -44000 0\n"));
        at_whiterun(&mut t, 1, 1.0, &w);
        let o = t.on_line(1, 1, 3, 0x3007A71, 2.0, &w, Ctx::default());
        assert!(o[0].payload.starts_with("1 cart 162A4 1 ") && o[0].payload.contains(" 21000 -44000 0 3C 0"), "a town's carriage: its map marker, {o:?}");
    }

    #[test]
    fn a_carriage_line_trip_survives_a_drop_and_a_server_restart_exactly_once() {
        let p = ledger("line");
        let w = who(3);
        let mut t = Travel::open(Some(p.clone()), false).with_places(places());
        at_whiterun(&mut t, 2, 1.0, &w);
        assert_eq!(t.on_line(2, 1, 3, 0x1094CA, 2.0, &w, Ctx::default())[0].name, "go");
        t.on_event(1, "done", "1", 3.0, &w, Ctx::default());
        // P3 dropped before it arrived; the server restarts; P3 comes back: sent the trip again (a replay), once
        let mut t = Travel::open(Some(p.clone()), false).with_places(places());
        let o = t.on_join(3, "P3", 10.0);
        assert!(o.len() == 1 && o[0].payload.starts_with("1 cart B0A00 2 ") && o[0].payload.ends_with(" 1"), "{o:?}");
        t.on_event(3, "done", "1", 11.0, &w, Ctx::default());
        assert!(t.on_join(3, "P3", 12.0).is_empty());
        assert!(t.on_join(1, "P1", 12.0).is_empty(), "P1 had acked before the restart");
        let _ = std::fs::remove_file(&p);
    }

    #[test]
    fn a_straggler_cannot_take_the_party_away_from_an_objective_a_mate_is_near() {
        // the objective at (0, 0); Riverwood-like marker B2 100 away from it, A1 7000 away; P1 far off (90000), P2 600 from it
        let w = who(3);
        let goal = " g=3C,0,0";
        let mut t = Travel::open(None, false).with_places(places());
        seen(&mut t, 1, false, 90000.0, "A1:3,B2:3", 1.0, &w);
        seen(&mut t, 2, false, 600.0, "-", 1.0, &w);
        let o = t.on_event(1, "ask", &format!("r1 map A1{goal}"), 2.0, &w, Ctx::default());
        assert_eq!((o[0].to.clone(), o[0].name), (To::One(1), "deny"), "{o:?}");
        assert!(o[0].payload.starts_with("r1 setback P2,600"), "{o:?}");
        // a trip that leaves nobody farther (B2 100 from it: P2 at 600 is farther now) goes
        assert_eq!(t.on_event(1, "ask", &format!("r2 map B2{goal}"), 2.0, &w, Ctx::default())[0].name, "go");
        // nobody within walking range: the far ask goes (the whole party was far: leg 3's first trip)
        let mut t = Travel::open(None, false).with_places(places());
        seen(&mut t, 1, false, 90000.0, "A1:3", 1.0, &w);
        seen(&mut t, 2, false, 60000.0, "-", 1.0, &w);
        assert_eq!(t.on_event(1, "ask", &format!("r1 map A1{goal}"), 2.0, &w, Ctx::default())[0].name, "go");
        // no objective named (a human's map pick), or one in another space: not measured
        let mut t = Travel::open(None, false).with_places(places());
        seen(&mut t, 1, false, 90000.0, "A1:3", 1.0, &w);
        seen(&mut t, 2, false, 600.0, "-", 1.0, &w);
        assert_eq!(t.on_event(1, "ask", "r1 map A1", 2.0, &w, Ctx::default())[0].name, "go");
        let mut t = Travel::open(None, false).with_places(places());
        seen(&mut t, 1, false, 90000.0, "A1:3", 1.0, &w);
        seen(&mut t, 2, false, 600.0, "-", 1.0, &w);
        assert_eq!(t.on_event(1, "ask", "r1 map A1 g=1234,0,0", 2.0, &w, Ctx::default())[0].name, "go");
        // a mate inside a dungeon by the objective counts from its way out (600 inside + its door 300 from the objective)
        let mut t = Travel::open(None, false).with_places(places());
        seen(&mut t, 1, false, 90000.0, "A1:3", 1.0, &w);
        t.on_event(2, "seen", "0 0 5555 10 10 -", 1.0, &w, Ctx::default());
        let exit = |cell: u32, _: [f64; 2]| (cell == 0x5555).then_some((0x3C, [300.0, 0.0, 0.0], 600.0));
        let o = t.on_event(1, "ask", &format!("r1 map A1{goal}"), 2.0, &w, Ctx { exit: Some(&exit), ..Ctx::default() });
        assert!(o[0].payload.starts_with("r1 setback P2,900"), "{o:?}");
    }

    #[test]
    fn the_party_is_not_flown_back_and_forth_between_two_members_objectives() {
        // c32594f3 leg 7: P3's objective near C3 (70000), P2's near A1 (7000); each ask moved the party (118 trips in 47 minutes)
        let w = who(3);
        let mut t = Travel::open(None, false).with_places(places());
        for i in 1..=3 {
            seen(&mut t, i, false, 30000.0, "A1:3,B2:3,C3:3", 1.0, &w);
        }
        let go = |t: &mut Travel, id: u16, req: &str, now: f64| {
            let o = t.on_event(id, "ask", req, now, &w, Ctx::default());
            let tid = o[0].payload.split_whitespace().next().unwrap_or("").to_string();
            for i in 1..=3 {
                t.on_event(i, "done", &tid, now + 1.0, &w, Ctx::default());
            }
            o
        };
        assert_eq!(go(&mut t, 3, "a map C3 g=3C,69000,0", 10.0)[0].name, "go");
        // P2's ask for its own objective far from P3's: refused while the party travels for P3's
        let o = go(&mut t, 2, "b map A1 g=3C,7100,0", 40.0);
        assert_eq!((o[0].to.clone(), o[0].name), (To::One(2), "deny"), "{o:?}");
        assert!(o[0].payload.starts_with("b turnback 1,62000"), "{o:?}");
        // an ask for the same objective (within walking range of it) goes
        assert_eq!(go(&mut t, 2, "c map C3 g=3C,70500,0", 50.0)[0].name, "go");
        // the objective's own asker moving on lifts it (its compass changed)
        assert_eq!(go(&mut t, 3, "d map A1 g=3C,7000,0", 70.0)[0].name, "go");
        // a member reaching the objective lifts it
        assert_eq!(go(&mut t, 1, "e map C3 g=3C,70000,0", 90.0)[0].name, "deny");
        seen(&mut t, 2, false, 7500.0, "=", 101.0, &w);
        assert_eq!(go(&mut t, 1, "g map C3 g=3C,70000,0", 110.0)[0].name, "go");
        // and the hold ends after OBJECTIVE_HOLD
        assert_eq!(go(&mut t, 3, "h map C3 g=3C,70000,0", 120.0)[0].name, "go");
        assert_eq!(go(&mut t, 2, "i map A1 g=3C,7000,0", 130.0)[0].name, "deny");
        assert_eq!(go(&mut t, 2, "j map A1 g=3C,7000,0", 120.0 + OBJECTIVE_HOLD + 1.0)[0].name, "go");
        // no objective named (a human's map pick): not held
        assert_eq!(go(&mut t, 3, "k map C3", 2000.0)[0].name, "go");
    }

    #[test]
    fn an_interior_starts_trip_time_runs_from_its_way_out() {
        // load doors: the interior 5555's door at (0,0) opens at (1000,0) in Tamriel; a deeper room 6666 leads into 5555
        let doors: Vec<Door> = vec![(0x5555, [0.0, 0.0, 0.0], 0x3C, [1000.0, 0.0, 0.0]), (0x6666, [0.0, 300.0, 0.0], 0x5555, [0.0, 400.0, 0.0]), (0x3C, [1000.0, 0.0, 0.0], 0x5555, [0.0, 0.0, 0.0])];
        let ext = |s: u32| s == 0x3C;
        assert_eq!(exit_path(&doors, 0x5555, [0.0, 500.0], &ext), Some((0x3C, [1000.0, 0.0, 0.0], 500.0)));
        assert_eq!(exit_path(&doors, 0x6666, [0.0, 0.0], &ext), Some((0x3C, [1000.0, 0.0, 0.0], 700.0)), "two rooms: 300 to the first door, 400 to the next");
        assert_eq!(exit_path(&doors, 0x7777, [0.0, 0.0], &ext), None);
        let w = who(2);
        let mut t = Travel::open(None, false).with_places(places());
        t.on_event(1, "seen", "0 0 6666 0 0 C3:3", 1.0, &w, Ctx::default());
        let exit = |cell: u32, from: [f64; 2]| exit_path(&doors, cell, from, &ext);
        let o = t.on_event(1, "ask", "r1 map C3", 2.0, &w, Ctx { exit: Some(&exit), ..Ctx::default() });
        assert_eq!(o[0].name, "go");
        // 700 inside, then 69000 from the door to C3 at 70000 (no navmesh here: the straight line)
        assert_eq!(t.clock_hours, Some(69700.0 / WALK_SPEED * 20.0 / 3600.0));
        // no way out known: the fixed time as before
        let mut t = Travel::open(None, false).with_places(places());
        t.on_event(1, "seen", "0 0 7777 0 0 C3:3", 1.0, &w, Ctx::default());
        t.on_event(1, "ask", "r1 map C3", 2.0, &w, Ctx { exit: Some(&exit), ..Ctx::default() });
        assert_eq!(t.clock_hours, Some(OTHER_HOURS));
    }

    /// (mq-run round 145) A stub of landspot.rs: spots 100 apart east of the place, from the arrival when there is one.
    fn land3(world: u32, pos: [f64; 3], arrive: Option<[f64; 3]>, n: usize) -> Option<crate::landspot::Landing> {
        let c = arrive.unwrap_or(pos);
        (world != 0x99).then(|| crate::landspot::Landing {
            spots: (0..n).map(|i| [c[0] as f32 + 100.0 * i as f32, c[1] as f32, c[2] as f32]).collect(),
            from: if arrive.is_some() { "arrival" } else { "marker" },
            how: "spread",
            off: 0.0,
        })
    }

    #[test]
    fn every_game_is_told_every_members_landing_spot_and_a_returning_member_its_own() {
        let w = who(3);
        let path = ledger("land");
        let mut t = Travel::open(Some(path.clone()), false).with_places(places());
        seen(&mut t, 1, false, 0.0, "A1:3", 1.0, &w);
        let o = t.on_event(1, "ask", "r1 map A1", 2.0, &w, Ctx { land: Some(&land3), ..Ctx::default() });
        assert_eq!((o.len(), o[0].to.clone()), (1, To::All));
        assert!(o[0].payload.ends_with(" 3C 0 land=1:7000,0,0;2:7100,0,0;3:7200,0,0"), "{}", o[0].payload);
        assert_eq!(parse_land(o[0].payload.split(' ').next_back().unwrap()).len(), 3);
        // P3 drops before it acks and comes back as #7: told the trip again with its own spot, by its new id
        t.on_event(1, "done", "1", 3.0, &w, Ctx::default());
        t.on_event(2, "done", "1", 3.0, &w, Ctx::default());
        let o = t.on_join(7, "P3", 10.0);
        assert!(o[0].payload.ends_with(" 3C 1 land=7:7200,0,0"), "{}", o[0].payload);
        // a server restart keeps the spots (the ledger's `travel` line)
        let mut t2 = Travel::open(Some(path.clone()), false).with_places(places());
        let o = t2.on_join(8, "P3", 10.0);
        assert!(o[0].payload.ends_with(" land=8:7200,0,0"), "{}", o[0].payload);
        let _ = std::fs::remove_file(&path);
    }

    #[test]
    fn no_navmesh_or_the_switch_off_is_the_marker_as_before() {
        let w = who(2);
        let none = |_: u32, _: [f64; 3], _: Option<[f64; 3]>, _: usize| None;
        for ctx in [Ctx::default(), Ctx { land: Some(&none), ..Ctx::default() }] {
            let mut t = Travel::open(None, false).with_places(places());
            seen(&mut t, 1, false, 0.0, "A1:3", 1.0, &w);
            let o = t.on_event(1, "ask", "r1 map A1", 2.0, &w, ctx);
            assert!(o[0].payload.ends_with(" 3C 0"), "{}", o[0].payload);
        }
    }

    #[test]
    fn a_map_markers_linked_heading_in_its_cell_is_its_arrival() {
        // world.txt: High Hrothgar's marker 00016352 linked (keyword 0) to its XMarkerHeading 00085302 in the same cell; a marker linked
        // to a heading in another cell (not used); one with no link
        let text = "C 00000D74 0 0000003C 0 3 -9\nC 00000D75 0 0000003C 0 3 -8\n\
                    R 00016352 00000010 00000D74 52070.8 -36267.1 22569.3 0.0000 -0.0000 3.0750 00000000:00085302\n\
                    R 00085302 00000034 00000D74 50135.7 -36305.3 22328.4 0.0000 -0.0000 1.3708\n\
                    R 000000A1 00000010 00000D74 1.0 2.0 3.0 0 0 0 00000000:000000A2,0000ABCD:000000A3\n\
                    R 000000A2 00000034 00000D75 9.0 9.0 9.0 0 0 0\n\
                    R 000000B1 00000010 00000D74 5.0 5.0 5.0 0 0 0\n";
        let p = Places::from_world(text);
        assert_eq!(p.markers[&0x16352].arrive, Some([50135.7, -36305.3, 22328.4]));
        assert_eq!(p.markers[&0x16352].world, 0x3C);
        assert_eq!(p.markers[&0xA1].arrive, None);
        assert_eq!(p.markers[&0xB1].arrive, None);
    }
}
