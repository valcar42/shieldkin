//! Forced greets, decided by the server (`--no-server-forcegreet` turns it off). An NPC's ForceGreet package is the story's way of
//! starting a conversation: MQ206 15 is set only by Paarthurnax's greeting, which only his package MQ206PaarthurnaxForceGreet
//! (000C64FB) starts. Until this, that package ran in whichever game happened to own him, so a story stage hung on one client's engine
//! (the gym's stall-mq205-10-read on stack/bk: no game owned him, nobody was greeted). Now the server decides it from the game's data,
//! for every story NPC, whoever simulates (or nobody):
//!
//! - **Which package.** The NPC's quest aliases' package stacks (`Story::alias_actors`, the engine's alias packages first, SE 36404),
//!   in order: the first whose schedule is "any" and whose own conditions (its `C` lines) pass on the server's model. A package whose
//!   conditions read what the server doesn't know stops the walk (said once, nothing decided).
//! - **Which branch.** Its template's procedure tree (packages.txt `T`/`TC` lines, the conditions on every node, not just the leaves):
//!   a Stacked node runs its first child whose conditions pass; a Sequence starts at its first child that applies. When the branch
//!   reached is a `ForceGreet` procedure the NPC greets. The tree reads "the player" (input `Player` = PlayerRef): each player in the
//!   party is tried in turn, nearest the NPC first, and the first one the branch fires for is the one greeted. For the
//!   ForceGreetFromSitting template (0009C220: Paarthurnax's, MQ101's Hadvar and Ralof, MQ102's Balgruuf, MQ301/MQ306's Paarthurnax) the
//!   branch is: GetDetected(player) and GetWithinPackageLocation(NpcWaitLocation, run on the player: 1800 round his perch 0009C21F for
//!   000C64FB) and not IsPlayerMovingIntoNewSpace -> ForceGreet (from the seat); otherwise Sit on the perch.
//! - **The greeting.** Started through the server's own conversations (talk.rs `force_greet`: the greeting, its fragments in the VM,
//!   every game told; the greeted player's game opens it as ours, client/src/Talk.cpp). 000C64FB's greeting is MQ206PaarthurnaxBlocking's
//!   000C64EC (a Goodbye: said and ended at once), whose End fragment sets MQ206 15, once, on the server.
//! - **Once.** The ForceGreet procedure completes its package (FNAM bit 0). A package that greeted is not greeted from again while it
//!   stays the one selected; it greets again only after something else was selected in between (a stage moved, the player left).
//! - **The seat.** The selected package's tree's own Sit (the tree's fallback: ForceGreetFromSitting's, SitTarget's) names the furniture
//!   the NPC sits on: the server holds that seat as its fact (`furn`), and a game's report of another seat for him is denied (main.rs).
//!
//! What is not the engine's yet, said plainly: GetDetected for an NPC the server does not simulate is not computed (its owner's engine
//! knows it; the server does not): a player who is not sneaking and is in the NPC's space (round 406) counts as detected, so only
//! the location gates it. The `ForceGreet`
//! procedure itself (SE, not decompiled: docs/re/AI.md "Not decompiled") is taken as "greet now"; a template whose ForceGreet branch is
//! reached by the NPC's own walk (the generic ForceGreet 0003C1C4: Travel to the player, then ForceGreet once within its location) works
//! when a game simulates the NPC's walk and reports its position; the server does not walk it.

use crate::papyrus::model::{ModelEnv, PLAYER_REF};
use sk_sim::ai::conditions::{list_true, Item, PackageValue, Solution, Unsupported};
use sk_sim::packages::Packages;
use sk_sim::rng::{stream, Rolls};
use std::collections::{BTreeMap, BTreeSet};

/// A player the server could greet.
#[derive(Clone, Debug, PartialEq)]
pub struct Candidate {
    pub conn: u16,
    pub pos: [f32; 3],
    pub space: u32,
    /// sneaking (GetDetected's stand-in, see the module doc); false when unknown
    pub sneaking: bool,
}

/// A greet the server starts: `npc` greets the player on `conn`, its package `package`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Greet {
    pub npc: u32,
    pub package: u32,
    pub conn: u16,
}

#[derive(Clone, Debug)]
enum Kind {
    Branch,
    Proc(String),
}

#[derive(Clone, Debug)]
struct Node {
    kind: Kind,
    conds: Vec<Item>,
    children: Vec<usize>,
    params: Vec<u8>,
}

/// A template's procedure tree with every node's conditions.
#[derive(Clone, Debug)]
struct Tree {
    nodes: Vec<Node>,
}

fn hex(s: &str) -> Option<u32> {
    u32::from_str_radix(s, 16).ok()
}

impl Tree {
    fn parse(form: u32, text: &str) -> Option<Tree> {
        let key = format!("{form:08X}");
        let mut nodes: Vec<Node> = Vec::new();
        let mut parents: Vec<i64> = Vec::new();
        for line in text.lines() {
            let w: Vec<&str> = line.split_whitespace().collect();
            match w.as_slice() {
                ["T", f, idx, parent, kind, rest @ ..] if *f == key => {
                    if idx.parse::<usize>().ok()? != nodes.len() {
                        return None;
                    }
                    parents.push(parent.parse().ok()?);
                    let (kind, params) = if *kind == "Procedure" {
                        let params = rest.iter().find_map(|x| x.strip_prefix("p=")).map(|p| p.split(',').filter_map(|h| u8::from_str_radix(h, 16).ok()).collect()).unwrap_or_default();
                        (Kind::Proc(rest.first()?.to_string()), params)
                    } else {
                        (Kind::Branch, Vec::new())
                    };
                    nodes.push(Node { kind, conds: Vec::new(), children: Vec::new(), params });
                }
                ["TC", f, idx, c] if *f == key => {
                    let n = nodes.get_mut(idx.parse::<usize>().ok()?)?;
                    n.conds.push(Item::from_export(&[c])?);
                }
                _ => {}
            }
        }
        for (i, &p) in parents.iter().enumerate() {
            if p >= 0 {
                nodes.get_mut(p as usize)?.children.push(i);
            }
        }
        (!nodes.is_empty()).then_some(Tree { nodes })
    }

    fn has_proc(&self, name: &str) -> bool {
        self.nodes.iter().any(|n| matches!(&n.kind, Kind::Proc(p) if p == name))
    }

    /// The leaf this tree runs now (a fresh evaluation): None when no branch applies.
    fn active(&self, i: usize, sol: &Solution, env: &ModelEnv, rolls: &mut Rolls) -> Result<Option<usize>, Unsupported> {
        let n = &self.nodes[i];
        if !n.conds.is_empty() && !list_true(&n.conds, sol, env, rolls)? {
            return Ok(None);
        }
        match n.kind {
            Kind::Proc(_) => Ok(Some(i)),
            Kind::Branch => {
                for &c in &n.children {
                    if let Some(l) = self.active(c, sol, env, rolls)? {
                        return Ok(Some(l));
                    }
                }
                Ok(None)
            }
        }
    }

    /// (r876, `SK_PUPPET_FIND`) A seat the tree finds: a Sit or Sleep anywhere in it whose furniture input is the output list of a Find
    /// procedure of the same tree (template 00019715: Sequence[ Simultaneous[ Find(00 Location, 01 criteria, 02 list), Sequence[ Travel,
    /// Wander ] ], Simultaneous[ Sit(02), Wait ] ]). Some((the Find's Location input, its criteria input)).
    fn find_sit(&self) -> Option<(u8, u8)> {
        let seated: Vec<u8> = self.nodes.iter().filter_map(|n| match &n.kind {
            Kind::Proc(p) if p == "Sit" || p == "Sleep" => n.params.first().copied(),
            _ => None,
        }).collect();
        self.nodes.iter().find_map(|n| match &n.kind {
            Kind::Proc(p) if p == "Find" && n.params.len() >= 3 && seated.contains(&n.params[2]) => Some((n.params[0], n.params[1])),
            _ => None,
        })
    }

    /// The tree's fallback seat: a Sit procedure among the root's own children (or the root itself), its first input.
    fn sit_input(&self) -> Option<u8> {
        let root = self.nodes.first()?;
        let mut cands = vec![0usize];
        cands.extend(root.children.iter().copied());
        cands.into_iter().find_map(|i| match &self.nodes[i].kind {
            Kind::Proc(p) if p == "Sit" => self.nodes[i].params.first().copied(),
            _ => None,
        })
    }
}

/// An input's value as packages.txt writes it (`SingleRef tgt=0,<ref>,0`, `Bool b1`, `Float f50`, `Int i3`).
fn input_value(ty: &str, v: &str) -> PackageValue {
    match ty {
        "SingleRef" => {
            let f: Vec<&str> = v.trim_start_matches("tgt=").split(',').collect();
            match (f.first(), f.get(1).and_then(|x| hex(x))) {
                (Some(&"0"), Some(r)) if r != 0 => PackageValue::Ref(r),
                _ => PackageValue::Other,
            }
        }
        "Bool" => PackageValue::Bool(v.trim_start_matches('b').parse::<i64>().map(|x| x != 0).unwrap_or(false)),
        "Float" => v.trim_start_matches('f').parse().map(PackageValue::Float).unwrap_or(PackageValue::Other),
        "Int" => v.trim_start_matches('i').parse().map(PackageValue::Int).unwrap_or(PackageValue::Other),
        _ => PackageValue::Other,
    }
}

/// A `Location loc=0,<ref>,<radius>` input (near a reference): (the reference, the radius). Other kinds are not resolved.
fn input_location(ty: &str, v: &str) -> Option<(u32, f32)> {
    if ty != "Location" {
        return None;
    }
    let f: Vec<&str> = v.trim_start_matches("loc=").split(',').collect();
    match f.as_slice() {
        ["0", r, radius] => Some((hex(r).filter(|&r| r != 0)?, radius.parse().ok()?)),
        _ => None,
    }
}

/// (r581, `SK_SERVER_FLIGHT`) A flight package's target by the actor's linked reference by keyword: a SingleRef `tgt=3,<keyword>`
/// (PTDA 3) or a Location `loc=6,<keyword>,<radius>` (PLDT 6), looked up in `links` (the actor's (keyword, reference) links,
/// world.txt R). MQ104's Mirmulnir: Patrol 0003F515 `tgt=3,572B0` -> 0005A6CD, Orbit 000AF1D9 `loc=6,A76B3,50` -> 000A27C9 (r580).
fn input_linked(ty: &str, v: &str, links: &[(u32, u32)]) -> Option<u32> {
    if !crate::flyers::server_flight_on() {
        return None;
    }
    let f: Vec<&str> = match ty {
        "SingleRef" => v.trim_start_matches("tgt=").split(',').collect(),
        "Location" => v.trim_start_matches("loc=").split(',').collect(),
        _ => return None,
    };
    let kind = if ty == "SingleRef" { "3" } else { "6" };
    match f.as_slice() {
        [k, kw, ..] if *k == kind => {
            let kw = hex(kw).filter(|&k| k != 0)?;
            links.iter().find(|&&(k, _)| k == kw).map(|&(_, r)| r).filter(|&r| r != 0)
        }
        _ => None,
    }
}

/// (mq-run round 196) A `Location loc=12,0,<radius>` input (near the package's own actor: None) or `loc=8,<alias>,<radius>` (near a
/// reference alias of the package's quest: Some(alias)), with its radius.
fn input_near_actor(ty: &str, v: &str) -> Option<(Option<i32>, f32)> {
    if ty != "Location" {
        return None;
    }
    let f: Vec<&str> = v.trim_start_matches("loc=").split(',').collect();
    match f.as_slice() {
        ["12", _, radius] => Some((None, radius.parse().ok()?)),
        // (r574, SK_GREET_PLDT2) near current location: the actor's own position, as near self
        ["2", _, radius] if greet_pldt2_on() => Some((None, radius.parse().ok()?)),
        ["8", a, radius] => Some((Some(hex(a)? as i32), radius.parse().ok()?)),
        _ => None,
    }
}

#[derive(Default)]
pub struct ForceGreets {
    text: Option<std::rc::Rc<String>>,
    packages: Packages,
    parsed: BTreeSet<u32>,
    /// (r807) every package's names and tree lines are in `packages` (the first `ensure` copies them from the one parse)
    names_in: bool,
    trees: BTreeMap<u32, Option<Tree>>,
    /// NPC -> the package it greeted from (completed): not again while that package stays selected
    done: BTreeMap<u32, u32>,
    /// (mq-run round 294) NPC -> the clock at which its completed greet may run again: its conversation ended with nothing picked
    /// (`greet_again`)
    retry: BTreeMap<u32, f64>,
    /// (mq-run round 301) greets run again at once after an engine close: NPC -> (how many in a row, the clock of the last); bounded
    /// by AT_ONCE_MAX within AT_ONCE_WINDOW, then the engine's wait (REGREET_SECS)
    at_once: BTreeMap<u32, (u32, f64)>,
    /// (mq-run round 301) greets that run again only once a game reports the NPC again (its holder's game lost it)
    when_back: BTreeSet<u32>,
    /// NPC -> the reason last logged for not deciding (said once)
    said: BTreeMap<u32, String>,
    pub greets: u64,
    /// the caller's clock (seconds), set before each pass: the walk stand-in's timer
    pub clock: f64,
    /// the walk stand-in on (server --no-forcegreet-scenes turns it off with the scenes' packages); off by default here, main.rs sets it
    pub walk: bool,
    /// NPC -> (package, the player walked to, when the walk began): a Travel-to-the-player branch running (the walk stand-in)
    walks: BTreeMap<u32, (u32, u16, f64)>,
    /// (r1129, SK_GREET_WALKS_DOOR) the greeters walking to a player through a load door
    door_walks: BTreeMap<u32, DoorWalk>,
    /// (r1129) the greeters whose shown body follows the story's place (the story actors' puppets, none on a walk of its own or in a held
    /// seat), set by the caller before each pass: moved step by step. Any other is put down where the walk ends, when its time has run.
    pub movable: BTreeSet<u32>,
    /// (r1129) where the server has each character's body, with its space (serverplace.rs), set by the caller before each pass. The story can
    /// have one in another space than its body: Whiterun's gate guard is placed in the city and stands outside its gate.
    pub bodies: BTreeMap<u32, (u32, [f32; 3])>,
    /// (mq-run round 316) NPC -> its walk as the last pass measured it (the coming fact, coming.rs): only the walks that pass ran
    running: BTreeMap<u32, crate::coming::Coming>,
    /// (mq-run round 189) NPC base -> its own package list (packages.txt `N` lines, the NPC record's PKID), read once
    base_lists: Option<BTreeMap<u32, Vec<u32>>>,
    /// (r807, SK_GREET_PACKAGES_ONCE) the one parse `base_lists` is filled from, a base at a time as games report its NPCs
    base_lists_from: Option<std::rc::Rc<sk_sim::packages::ParsedText>>,
    /// NPC base -> whether a package of its own list is a ForceGreet one (its template's tree has the ForceGreet procedure)
    base_greets: BTreeMap<u32, bool>,
    /// (mq-run round 196) package -> the quest whose scene or alias runs it (Story::package_quests), set before each pass: its
    /// conditions run in that quest, so a run-on-alias subject (MQ302's council ForceGreets: GetInFaction on the Player alias 43) is
    /// the quest's alias. Read when the story's model has `scene_quest_conds` on (SK_SCENE_QUEST_CONDS=0: no quest, as before).
    pub quests: BTreeMap<u32, u32>,
    /// (r795, 12-17) the NPCs whose decision each pass explains (main.rs: the cross-world NPCs the regions run, SK_CROSS_WORLD_NPCS):
    /// a `forcegreet: trace` line when the decision changes, and its places every TRACE_EVERY s
    pub trace: BTreeSet<u32>,
    /// (r876, SK_GREET_PASS_HOURS) the story's clock is the server's world clock (main.rs `--world-clock`, on since r874; the leg replays'
    /// own clock): a package scheduled by the hour is judged on it
    pub world_clock: bool,
    /// (r876, SK_PUPPET_FIND) a Find's candidates by criteria ((kind, object id or type) -> the world's references), scanned once
    find_cands: BTreeMap<(u8, u32), Vec<u32>>,
    /// NPC (bit 31 set: main.rs's part) -> (the decision last traced, the clock it was said)
    traced: BTreeMap<u32, (String, f64)>,
}

/// (r795) How often a traced NPC's unchanged decision is said again (seconds of the caller's clock), with its places.
const TRACE_EVERY: f64 = 20.0;

/// (r795, 12-17) One traced candidate's tree, as `Tree::active` reads it: each branch of the root with its conditions judged one by one
/// (T, F, or ? for a function the server does not serve; `|` before an OR item), and the leaf it runs. Its own rolls (the pass's are
/// not drawn from).
fn explain_tree(tree: &Tree, sol: &Solution, env: &ModelEnv, npc: u32, tick: u64) -> String {
    let mut rolls = Rolls { seed: 0x7472_6163, entity: npc, stream: stream::AI, tick, n: 0 };
    let mut parts = Vec::new();
    let mut walk = vec![0usize];
    walk.extend(tree.nodes[0].children.iter().copied());
    for i in walk {
        let n = &tree.nodes[i];
        let name = match &n.kind {
            Kind::Proc(p) => p.clone(),
            Kind::Branch => "branch".into(),
        };
        let conds: Vec<String> = n
            .conds
            .iter()
            .map(|it| {
                let r = match list_true(std::slice::from_ref(it), sol, env, &mut rolls) {
                    Ok(true) => "T".to_string(),
                    Ok(false) => "F".to_string(),
                    Err(u) => format!("?{}", u.func),
                };
                format!("{}{}={r}", if it.op_flags & 1 != 0 { "|" } else { "" }, it.func)
            })
            .collect();
        parts.push(format!("{i}:{name}[{}]", conds.join(",")));
    }
    let leaf = match tree.active(0, sol, env, &mut rolls) {
        Ok(Some(l)) => match &tree.nodes[l].kind {
            Kind::Proc(p) => format!("{l}:{p}"),
            Kind::Branch => format!("{l}:branch"),
        },
        Ok(None) => "none".into(),
        Err(u) => format!("?{}", u.func),
    };
    format!("leaf {leaf} <- {}", parts.join(" "))
}

/// Does the server hold a story package's seat (forcegreet.rs `seats`) for an NPC the server does not simulate? (mq-run round 56.)
/// `seat_space` / `npc_space`: the seat's space and where the server knows the NPC is (its owner's report, else its placed cell); `owned`:
/// the ledger's seat for it when a game owns it, with whether that entry is the owner's word (not the server's own hold). A seat in another
/// space is no hold: the package would walk the NPC there first, and holding it denies every game's seat where the NPC is (bfe45c7b
/// leg 7: MQ103DelphineHoldPosition's chair 000D8B7E in Dragonsreach held for Delphine in the Sleeping Giant, 840 seat reports refused,
/// her copies in and out of chairs in every replica for 60 min, no use opened a menu). An owned NPC's hold starts only on its owner's own
/// report of that seat (round 53), never on the server's own entry, which would keep the hold for good once taken.
/// (mq-run round 246: here, so the leg replay's `tick_seats` holds seats by the same rule as main.rs.)
pub fn seat_hold(seat: u32, seat_space: u32, npc_space: u32, owned: Option<(u32, bool)>, enabled: bool) -> Result<(), &'static str> {
    // (mq-run round 72, leg 14: Odahviing 00045921 is initially disabled and MQ301's AdvanceDragonAttackScene(2) enables him; the seed
    // qMQ302az set MQ301 150-200 by stage walks, so the story's record has him disabled at OdahviingStartMarker, and the server still held
    // his yoke 000A85C3: a `furn` fact no game can show. The server's state is one a game can be in)
    if !enabled {
        return Err("the NPC is disabled (the story's record): nothing sits");
    }
    if seat_space != 0 && npc_space != 0 && seat_space != npc_space {
        return Err("the seat is in another space than the NPC");
    }
    match owned {
        Some((v, by_owner)) if v != seat || !by_owner => Err("a game owns it: its owner's engine seats it"),
        _ => Ok(()),
    }
}

/// (mq-run round 359) The seats the server held (`held`: NPC -> furniture) and holds no more (`now`): no package of the NPC's seats it,
/// or `seat_hold` refuses it (the story moved it to another space, it is disabled, a game owns it). Each is let go in the state ledger
/// (statepipe.rs `release_seat`). An NPC seated on another seat now is not here: the new hold's fact replaces the old.
pub fn seats_released(held: &BTreeMap<u32, u32>, now: &BTreeMap<u32, u32>) -> Vec<(u32, u32)> {
    held.iter().filter(|(n, _)| !now.contains_key(n)).map(|(&n, &s)| (n, s)).collect()
}

/// (mq-run round 294) How long after a greet's conversation ended with nothing picked the greeter greets again: the engine's ForceGreet
/// procedure's own wait between greeting requests (0x1404116D0 resets its timer to the float at 0x141E965C8, 20.0, each request;
/// docs/re/AI.md 4.6). The re-greet itself is the server's co-op rule (the engine completes the procedure on any dialogue end).
pub const REGREET_SECS: f64 = 20.0;
/// (mq-run round 301) an engine-closed greet runs again at once at most this many times in AT_ONCE_WINDOW seconds
pub const AT_ONCE_MAX: u32 = 3;
pub const AT_ONCE_WINDOW: f64 = 60.0;

/// (r876, 12-20, `SK_GREET_PASS_HOURS`, default on; =0 off, as before: any scheduled package leaves the NPC undecided) The forced-greet
/// pass judges an alias package scheduled by the hour alone (no month, weekday or date) on the server's world clock (`world_clock`),
/// as the engine's selection does: outside its window the next package of the stack. Alvor 00013482 has the tutorial's
/// TutorialBlacksmithingAlvorSitPackage8x12 0010538F before MQ102AlvorHoldPosition: at night his MQ102 package is the one he runs.
pub fn pass_hours_on() -> bool {
    std::env::var("SK_GREET_PASS_HOURS").map_or(true, |v| v.trim() != "0") // (r876, 12-20)
}

/// (r876, 12-20, `SK_PUPPET_FIND`, default on; =0 off, as before: a Find-fed seat is no seat and its actor stays a game's) The forced-greet
/// pass's seats also take the seat a story package's own Find finds (`find_seat`, the engine's rule, docs/re/AI.md 2.2) for its Sit /
/// Sleep, and a story actor on such a package is the server's puppet in that seat (storyactors.rs `puppet_runs`). Build 456e's canary
/// (gym batch-1220-1710: melee-orgnar, travel-map-riverwood): Alvor 00013482 on MQ102's RiverwoodFriend alias package
/// MQ102AlvorHoldPosition 0002C30A (template 00019715: Find base 0006E9C2 within 0 of 0001C785, then Sit in what it found) was KEPT
/// standing, "game-run for its package's procedure Find (not a story puppet's)".
pub fn puppet_find_on() -> bool {
    std::env::var("SK_PUPPET_FIND").map_or(true, |v| v.trim() != "0") // (r876, 12-20)
}

/// (mq-run round 294) Does a forced greet whose conversation ended with nothing picked greet again (`SK_GREET_SILENT_END=0`: off,
/// the conversation's end completes it, rounds 196/203)? Default on.
pub fn greet_silent_end_on() -> bool {
    std::env::var("SK_GREET_SILENT_END").map_or(true, |v| v != "0")
}

/// (r807, 12-17) `SK_GREET_PACKAGES_ONCE=1`: the forced greets take each package they meet from packages.txt's one parse as its record
/// alone (sk-sim `ParsedText::records_with`), the names and trees of every package once, and each base's own list from the same parse.
/// Off (the default, as before): every new base (`base_greeters`, one a base a game reports) and every pass that meets a new package
/// copied every package's names and tree lines again with the records of all the packages met so far, and the first pass scanned the
/// export's lines for the bases' lists: Helgen's first greet pass (MQ101 160, a hundred and more NPCs reported) took 0.74-0.96 s on the
/// PC's sim lane, later ones 0.13-0.31 s as new NPCs came. The packages the pass reads are the same either way (the same records of
/// the same parse, the same names and trees), so every greet, seat and follower decided is the same.
/// On by default since 12-17 (batch 449; =0 off): its in-game proof, dev/r807 with the S2 switches (batch-1217-1401/0ca239e3): helgen-release-after-load, host-puppet-helgen-release, nav-helgen-keep, stall-mq101-368-soldiers and stall-mq101-485-activate 5/5 PASS with it on, the servers' stalls 7 + 3 (longest 972 ms).
pub fn packages_once_on() -> bool {
    match PACKAGES_ONCE.load(std::sync::atomic::Ordering::Relaxed) {
        1 => false,
        2 => true,
        _ => std::env::var("SK_GREET_PACKAGES_ONCE").map_or(true, |v| v != "0"), // (on by default since batch 449, =0 off: the doc line above)
    }
}
static PACKAGES_ONCE: std::sync::atomic::AtomicU8 = std::sync::atomic::AtomicU8::new(0);
/// (r807) Tests: `SK_GREET_PACKAGES_ONCE` for this process (None: the environment's).
pub fn set_packages_once(v: Option<bool>) {
    PACKAGES_ONCE.store(match v { None => 0, Some(false) => 1, Some(true) => 2 }, std::sync::atomic::Ordering::Relaxed);
}

/// (r1122, 12-29) `SK_GREET_ENABLED_ONLY` (default on; `0` off): a character the server has disabled (a script's Delete included) neither
/// walks to a player nor greets: the engine runs no package of a disabled reference. dev/d475d (28 Dec, server.log:6062, 6982): the
/// bounty collector FD000055 was deleted (enable 0), its quest started again with the same fill, and the pass timed an 86.2 s walk of it
/// to player #3, whose end would have opened a conversation with nobody.
pub fn greet_enabled_only_on() -> bool {
    match ENABLED_ONLY.load(std::sync::atomic::Ordering::Relaxed) {
        1 => false,
        2 => true,
        _ => std::env::var("SK_GREET_ENABLED_ONLY").map_or(true, |v| v.trim() != "0"),
    }
}
static ENABLED_ONLY: std::sync::atomic::AtomicU8 = std::sync::atomic::AtomicU8::new(0);
/// (r1122) Tests: `SK_GREET_ENABLED_ONLY` for this process (None: the environment's).
pub fn set_greet_enabled_only(v: Option<bool>) {
    ENABLED_ONLY.store(match v { None => 0, Some(false) => 1, Some(true) => 2 }, std::sync::atomic::Ordering::Relaxed);
}

/// (r1129, 12-29) `SK_GREET_WALKS_DOOR` (default on; `0` off: a walk to a player through a load door is a timer, the greeter's body stays
/// where it was, and the greet opens across the door). On: a greet opens in one space only. The server takes the greeter through the
/// door as it walks (`door_step`; one no puppet follows is put down at the walk's end), and a package's Locations gate only the players in
/// their own space. Leg 06 (batch-1229-1635): MQ106 70, Iddra 0001B085 in the inn 00013907 was "walked" 80 s to a player outside and
/// greeted them with her body still at her counter; the conversation never ended and 72 never came.
pub fn greet_walks_door_on() -> bool {
    match WALKS_DOOR.load(std::sync::atomic::Ordering::Relaxed) {
        1 => false,
        2 => true,
        _ => std::env::var("SK_GREET_WALKS_DOOR").map_or(true, |v| v.trim() != "0"), // (r1129, 12-29) default on; 0: off
    }
}
static WALKS_DOOR: std::sync::atomic::AtomicU8 = std::sync::atomic::AtomicU8::new(0);
/// (r1129) Tests: `SK_GREET_WALKS_DOOR` for this process (None: the environment's).
pub fn set_greet_walks_door(v: Option<bool>) {
    WALKS_DOOR.store(match v { None => 0, Some(false) => 1, Some(true) => 2 }, std::sync::atomic::Ordering::Relaxed);
}
/// (r1129) How far short of the player such a walk ends, on the way: inside the generic ForceGreet's 300 (its input 4B), where its own
/// ForceGreet branch takes over.
const DOOR_WALK_SHORT: f32 = 250.0;
/// (r1129) The player moved this far (or to another space): the way is taken anew from where the greeter is (the engine's Travel re-paths
/// past fAIMoveDistanceToRecalcTravelPath, 300; docs/re/AI.md 7).
const DOOR_WALK_REPATH: f32 = 300.0;
/// (r1129) No walk through a door begins to a player further off than this by the way: no game has the greeter and them loaded together,
/// so it stays where it is and waits (server rule, not decompiled). MQ302's Tullius 000198BA in High Hrothgar was else taken 125854 units
/// over the land, out of the council, to a player who stood by Ulfric in Windhelm (his 0004BA08's trigger place is "near Ulfric").
const DOOR_WALK_FAR: f32 = crate::storyactors::NEAR;

/// (r1129) A greeter's walk to a player in another space, the server's own.
#[derive(Clone, Debug)]
struct DoorWalk {
    pkg: u32,
    conn: u16,
    to: (u32, [f32; 3]),
    way: Vec<(u32, [f32; 3], f32)>,
    /// how far along the way it is
    got: f32,
    /// at its end
    there: bool,
    last: f64,
}

/// (mq-run round 189) Is the server's forced greet extended to the NPCs a game runs whose own (base) package list holds a ForceGreet
/// package (`SK_BASE_FORCEGREET=0`: only the story's alias and scene packages, as before)? Default on.
pub fn base_forcegreet_on() -> bool {
    std::env::var("SK_BASE_FORCEGREET").map_or(true, |v| v != "0")
}

/// The length of a greeter's walk from `here` to `player` (each a space and a position): flat in one space (as the walk always
/// was); across spaces the model's shortest way through the load doors (`walk_length`), the flat number only when no door
/// joins them.
pub fn greet_walk_len(m: &crate::papyrus::model::Model, here: (u32, [f32; 3]), player: (u32, [f32; 3])) -> f32 {
    let flat = ((player.1[0] - here.1[0]).powi(2) + (player.1[1] - here.1[1]).powi(2)).sqrt();
    if here.0 == player.0 {
        return flat;
    }
    m.walk_length(here, player).unwrap_or(flat)
}

/// (r574) Is a package Location of PLDT 2 ("near current location": the actor's own position) placed at the greeter, as PLDT 12 is
/// (`SK_GREET_PLDT2=0`: unresolved, as before: GetWithinPackageLocation reads false and no such greet fires)? Default on. Leg 10's
/// MQ204ArngeirIntroForceGreet 000B3A41 gates 08/3E this way (201 packages of the catalogue). Approximation, said: the engine takes the
/// position when the package starts; the pass takes the greeter's position now (it stands until its ForceGreet's walk).
pub fn greet_pldt2_on() -> bool {
    match GREET_PLDT2.load(std::sync::atomic::Ordering::Relaxed) {
        1 => false,
        2 => true,
        _ => std::env::var("SK_GREET_PLDT2").map_or(true, |v| v != "0"),
    }
}
static GREET_PLDT2: std::sync::atomic::AtomicU8 = std::sync::atomic::AtomicU8::new(0);
/// (tests) force `greet_pldt2_on` (None: the environment's).
pub fn set_greet_pldt2(v: Option<bool>) {
    GREET_PLDT2.store(match v { None => 0, Some(false) => 1, Some(true) => 2 }, std::sync::atomic::Ordering::Relaxed);
}

/// (mq-run round 224) Does the server answer IsPlayerMovingIntoNewSpace (condition 358) with 0 when it selects a story package
/// (`SK_PLAYER_SPACE_KNOWN=0`: only for a ForceGreet candidate, as before)? The engine (`0x1402ED760`) reads the player's own
/// between-spaces flag, set only while a load door or a cell load moves them; on the server every player stands in the space its
/// game reports (a game mid-load sends no pose and evaluates nothing), so none is between spaces. Leg 13 (batch-1202-0930): Arngeir's
/// MQ302CouncilForceGreet1Arngeir 00086CC7 lists `IsPlayerMovingIntoNewSpace == 0`; unserved, his package was never selected (no
/// greet, no walk) and MQ302CouncilSceneBegin's phase 0 waited for 55 for good. Default on.
pub fn player_space_known_on() -> bool {
    std::env::var("SK_PLAYER_SPACE_KNOWN").map_or(true, |v| v != "0")
}

/// (r738, C6: the talks and lines that move a quest) The owners' reports (NPC, the report's space, its position) the greet pass may
/// read as an NPC's place (`pass`'s `reported`, main.rs `tick_forcegreet`).
///
/// Leg 13 on f04382b3 (batch-1214-0011) stood 361 s at MQ302 60: the council scene 000D9519 held phase 15 ("Elenwen Decision", ends
/// on GetStage MQ302 >= 70) on its action 28, Ulfric 0001B131's MQ302CouncilForceGreet1Ulfric 00028DB7 (the generic ForceGreet
/// 0003C1C4: greet a player inside 3E, 1500 round himself), and no greet came. The server held him (the story actors' puppet at
/// (2451,-1676,-896) in High Hrothgar 00087764) while main.rs handed the pass every NpcOwner's position: #1's first claim of him, made
/// in the Palace of the Kings 0001677C at (-2496,-1283,117) after the story actors let him go there. No game reports an NPC the server
/// holds (main.rs drops its batch entries), so that report never changed; the pass measured 3E from Windhelm's coordinates in High
/// Hrothgar's space, no player was ever inside it, and his tree ran its Travel to his wait spot, silently. The headless proofs
/// (legreplay's pass, tests/mq301_mq302.rs rounds 196/203) hand the pass no reports at all, so they greet.
///
/// The rule, as tick_story already feeds the story's model (`Model::set_live_positions`: an owner's report moves an actor only in the
/// space the story has it in, and none the story actors hold): a report counts only while no part of the server holds the NPC (`held`:
/// the story actors' puppet, the sim, a region) and only in the space the server has it in (`server_place`'s; a report of space 0, an
/// entry made before any report, never). Otherwise the entry carries the server's own place (`ref_place`), so the map keeps every
/// owner's NPC (`pass` reads its keys too: round 301's "reported again" for a greet its holder's game lost; no game ever reports a held
/// NPC); one the server has no place for keeps its report, or is left out with no report of a space. (`SK_GREET_SERVER_PLACE`, r738,
/// productionized by r760: leg 13, its target, passed in full with it on build 433, batch-1214-1117/07e18a40, MQ302 60 -> 70 by the council
/// greet; stall-mq302-60-greet on 433b went on to 140 with it, failing only its A1-only answer check (fixed at 0ca408aa), and fails without
/// it on 0ca408aa. The switch and its off path, every owner's report, are gone.)
pub fn greet_reports(owners: impl IntoIterator<Item = (u32, u32, [f32; 3])>, held: impl Fn(u32) -> bool, server_place: impl Fn(u32) -> Option<(u32, [f32; 3])>) -> BTreeMap<u32, [f32; 3]> {
    let mut out = BTreeMap::new();
    for (f, space, pos) in owners {
        let server = server_place(f);
        let counts = space != 0 && !held(f) && server.is_none_or(|(s, _)| s == space);
        match (counts, server) {
            (true, _) => {
                out.insert(f, pos);
            }
            (false, Some((_, p))) => {
                out.insert(f, p);
            }
            (false, None) => {}
        }
    }
    out
}

/// (r852) `SK_GREET_FALLBACK` (default on; 0: off, only `SK_CROSS_WORLD_NPCS`' actors): a region runs every NPC whose package greets: the
/// package's own fallback (0003C1C4's Sandbox or Travel at its wait location, the sitting templates' Sit), its greeting's nodes never
/// (simhost `greet_sequence_nodes`); the greeting stays this module's, its only writer, which reads every NPC the server runs (main.rs).
pub fn greet_fallback_on() -> bool {
    match GREET_FALLBACK.load(std::sync::atomic::Ordering::Relaxed) {
        1 => false,
        2 => true,
        _ => std::env::var("SK_GREET_FALLBACK").map_or(true, |v| v != "0"),
    }
}
static GREET_FALLBACK: std::sync::atomic::AtomicU8 = std::sync::atomic::AtomicU8::new(0);
/// (tests) force `greet_fallback_on` (None: the environment's).
pub fn set_greet_fallback(v: Option<bool>) {
    GREET_FALLBACK.store(match v { None => 0, Some(false) => 1, Some(true) => 2 }, std::sync::atomic::Ordering::Relaxed);
}

/// (mq-run round 189; r792, 12-17) The references whose own package lists `ForceGreets::base_greeters` reads (main.rs `tick_forcegreet`):
/// every NPC a game reports (`reported`, round 189), and with `SK_CROSS_WORLD_NPCS` (streamnpcs.rs `cross_world_on`) every NPC placed in
/// another worldspace that a streamed exterior's region runs (`server_run`: no game reports a puppet, so before, a server-run gate guard's
/// WhiterunGateGuardForcegreet 000D198B was nobody's to greet from); each once, in form order, none that the story's stacks hold already
/// (`have`). An empty `server_run` is round 189's list unchanged.
pub fn base_greeter_forms(reported: impl IntoIterator<Item = u32>, server_run: impl IntoIterator<Item = u32>, have: &BTreeSet<u32>) -> Vec<u32> {
    let mut v: BTreeSet<u32> = reported.into_iter().collect();
    v.extend(server_run);
    v.into_iter().filter(|f| !have.contains(f)).collect()
}

/// What one pass decided.
#[derive(Default, Debug)]
pub struct Pass {
    pub greets: Vec<Greet>,
    /// NPC -> the furniture its selected package seats it on (the server's to hold)
    pub seats: BTreeMap<u32, u32>,
    /// log lines
    pub log: Vec<String>,
}

impl ForceGreets {
    /// `packages`: packages.txt's text (None: nothing is decided).
    /// (mq-run round 294) `npc`'s greet ended in a conversation with nothing picked (main.rs, `SK_GREET_SILENT_END`): it greets again
    /// once REGREET_SECS have run, while its package stays selected (a scene's ForceGreet action is still running then, scenes.rs).
    /// False when it had not greeted.
    /// (mq-run round 316) The walks to a player the last pass ran (NPC -> its walk: time left, the server's place for it), for the
    /// coming fact (coming.rs).
    pub fn comings(&self) -> BTreeMap<u32, crate::coming::Coming> {
        self.running.clone()
    }

    pub fn greet_again(&mut self, npc: u32) -> bool {
        if !self.done.contains_key(&npc) {
            return false;
        }
        self.retry.insert(npc, self.clock + REGREET_SECS);
        true
    }

    /// (mq-run round 301, talk.rs `SK_BYE_WHY`) `npc`'s greet ended with nothing picked, and its holder's game said why: `Engine` (the
    /// menu closed by itself) greets again at once (the next pass), at most AT_ONCE_MAX times in AT_ONCE_WINDOW, then after REGREET_SECS;
    /// `Lost` (the game lost the NPC) greets again once a game reports the NPC; `Goodbye` (or none) as `greet_again`. The delay used.
    pub fn greet_again_for(&mut self, npc: u32, why: Option<crate::talk::ByeWhy>) -> Option<f64> {
        use crate::talk::ByeWhy;
        if !self.done.contains_key(&npc) {
            return None;
        }
        let delay = match why {
            Some(ByeWhy::Engine) => {
                let e = self.at_once.entry(npc).or_insert((0, self.clock));
                if self.clock - e.1 > AT_ONCE_WINDOW {
                    *e = (0, self.clock);
                }
                e.0 += 1;
                e.1 = self.clock;
                if e.0 <= AT_ONCE_MAX { 0.0 } else { REGREET_SECS }
            }
            Some(ByeWhy::Lost) => {
                self.when_back.insert(npc);
                0.0
            }
            Some(ByeWhy::Goodbye) | None => REGREET_SECS,
        };
        self.retry.insert(npc, self.clock + delay);
        Some(delay)
    }

    pub fn new(packages: Option<String>) -> ForceGreets {
        ForceGreets { text: packages.map(std::rc::Rc::new), ..Default::default() }
    }

    /// (mq-run round 203) The quest a package's conditions run in (`quests`: its scene's or alias's quest), as `pass` reads it, for
    /// every other condition check here (player_travel, patrol, orbit, followers, picks): a run-on-alias subject is that quest's alias.
    /// 0 (no quest, as before) with SK_SCENE_QUEST_CONDS=0 or a package no running quest names.
    pub fn quest_of(&self, env: &ModelEnv, pkg: u32) -> u32 {
        if env.with_model(|m| m.scene_quest_conds) {
            self.quests.get(&pkg).copied().unwrap_or(0)
        } else {
            0
        }
    }

    pub fn active(&self) -> bool {
        self.text.is_some()
    }

    /// (r876, `SK_PUPPET_FIND`) The furniture a package's Find hands its Sit / Sleep, by the engine's rule (docs/re/AI.md 2.2,
    /// `BGSProcedureFind` 0x140416390, candidate test 0x140416A20, sorted insert 0x140400150; sk-sim ai/find.rs): every reference within
    /// the Location's radius of its centre (an interior cell's Location: everything in the cell) that the criteria matches; a furniture
    /// only with a marker free (here: no other NPC the server seats in it) and only when `IsAnOwner(actor)` (unowned, the actor's, its
    /// base's or a faction of its base's); sorted by (owner class, distance from the actor at the scan). The first is the seat. Criteria
    /// kinds served: 0 a reference, 1 an object id (references of that base), 4 the package quest's alias (not 2, an object type: the
    /// engine's pick among several rests on live markers and reservations). Locations served: 0 near a reference, 1 an interior cell, 3 the actor's editor location. Anything else: Err (no seat; the
    /// actor stays as before).
    #[allow(clippy::too_many_arguments)]
    fn find_seat(&mut self, env: &ModelEnv, npc: u32, at: Option<[f32; 3]>, quest: u32, inputs: &[(u8, String, String)], li: u8, si: u8, taken: &BTreeMap<u32, u32>) -> Result<u32, String> {
        let input = |id: u8, ty: &str| inputs.iter().find(|x| x.0 == id && x.1 == ty).map(|x| x.2.clone());
        let nums = |v: &str, pre: &str| -> Vec<u32> { v.trim_start_matches(pre).split(',').map(|x| u32::from_str_radix(x, 16).unwrap_or(0)).collect() };
        let loc = input(li, "Location").ok_or_else(|| format!("its Location input {li:02X} is not in the package"))?;
        let sel = input(si, "TargetSelector").ok_or_else(|| format!("its criteria input {si:02X} is not in the package"))?;
        let l = nums(&loc, "loc=");
        let radius: f32 = loc.trim_start_matches("loc=").split(',').nth(2).and_then(|r| r.parse().ok()).unwrap_or(0.0);
        let t = nums(&sel, "tgt=");
        let (lk, lv, tk, tv) = (l.first().copied().unwrap_or(99), l.get(1).copied().unwrap_or(0), t.first().copied().unwrap_or(99), t.get(1).copied().unwrap_or(0));
        // the candidates by criteria (an object id's or type's: one scan of the world's references, kept)
        let cands: Vec<u32> = match tk {
            0 if tv != 0 => vec![tv],
            4 if quest != 0 => match env.with_model(|m| m.start_fill(quest, tv as i32)) {
                0 => return Err(format!("its criteria's alias {tv} is not filled")),
                r => vec![r],
            },
            // (r876) an object type (kind 2: any furniture of a kind near the Location) is not served: which of several the engine picks
            // rests on the live markers and reservations, which the story's data does not hold. Leg 00's replay (mq_legs_0_13 leg00a):
            // CivilianIngrid 000AAF9A on MQ101IngridHoldPositionStart 000AAFA8 (any furniture within 150 of 000AAFA5) was seated by it
            // and lost her driver at MQ101 15
            2 => return Err(format!("object type {tv:#X}: which furniture the engine picks rests on live markers and reservations (not served)")),
            1 => {
                if tk == 1 && env.with_model(|m| m.world.types.get(&tv).is_some_and(|ty| ty == "FACT")) {
                    return Err(format!("object id {tv:08X} is a faction (actors, not a seat)"));
                }
                let key = (tk as u8, tv);
                if !self.find_cands.contains_key(&key) {
                    let v = env.with_model(|m| m.world.refs.iter().filter(|(_, r)| r.base == tv).map(|(&id, _)| id).collect::<Vec<u32>>());
                    self.find_cands.insert(key, v);
                }
                self.find_cands[&key].clone()
            }
            k => return Err(format!("criteria kind {k} is not served")),
        };
        env.with_model(|m| {
            // the Location: (space, centre, radius) or an interior cell
            enum Loc {
                Near(u32, [f32; 3], f32),
                Cell(u32),
            }
            let place = match lk {
                0 => m.ref_place(lv).map(|(sp, c)| Loc::Near(sp, c, radius)),
                1 if m.world.cells.get(&lv).is_some_and(|c| c.interior) => Some(Loc::Cell(lv)),
                3 => m.world.refs.get(&npc).map(|r| {
                    let space = m.world.cells.get(&r.cell).map_or(r.cell, |c| if c.interior || c.world == 0 { r.cell } else { c.world });
                    Loc::Near(space, r.pos, radius)
                }),
                _ => None,
            };
            let Some(place) = place else { return Err(format!("its Location (kind {lk}, {lv:08X}) is not placed by the server")) };
            let me = m.ref_place(npc);
            let me_pos = at.or(me.map(|x| x.1)).unwrap_or([0.0; 3]);
            let base = m.base_of(npc);
            let factions: Vec<u32> = m.world.npc_factions.get(&base).map(|v| v.iter().map(|x| x.0).collect()).unwrap_or_default();
            let sq = |a: [f32; 3], b: [f32; 3]| (0..3).map(|i| (a[i] - b[i]) * (a[i] - b[i])).sum::<f32>();
            let refs: Vec<sk_sim::ai::find::FindRef> = cands
                .iter()
                .filter(|&&r| r != npc && m.is_enabled(r))
                .filter_map(|&r| {
                    let (sp, pos) = m.ref_place(r)?;
                    let inside = match place {
                        Loc::Near(s, c, rad) => s == sp && sq(pos, c) <= rad * rad,
                        Loc::Cell(c) => sp == c,
                    };
                    if !inside {
                        return None;
                    }
                    let is_furniture = m.world.types.get(&m.base_of(r)).is_some_and(|ty| ty == "FURN");
                    let owner = m.world.owners.get(&r).copied().unwrap_or(0);
                    let owner_ok = owner == 0 || owner == npc || owner == base || factions.contains(&owner);
                    let free = !taken.iter().any(|(&n, &s)| s == r && n != npc);
                    Some(sk_sim::ai::find::FindRef { id: r, usable: true, matches: true, is_furniture, furniture_ok: free, owner_ok, distance: sq(pos, me_pos).sqrt() })
                })
                .collect();
            let found = sk_sim::ai::find::find(&refs);
            found.iter().map(|f| f.id).find(|&r| m.world.types.get(&m.base_of(r)).is_some_and(|ty| ty == "FURN")).ok_or_else(|| format!("nothing in its Location matches ({} candidates by its criteria)", cands.len()))
        })
    }

    /// (r807) The packages met so far (their records, every package's names and tree lines): tests compare them with
    /// SK_GREET_PACKAGES_ONCE on and off.
    pub fn packages_seen(&self) -> &Packages {
        &self.packages
    }

    fn ensure(&mut self, pkgs: &BTreeSet<u32>) {
        let missing: Vec<u32> = pkgs.iter().copied().filter(|p| !self.parsed.contains(p)).collect();
        if missing.is_empty() {
            return;
        }
        let Some(text) = self.text.as_ref() else { return };
        // (r807, 12-17, SK_GREET_PACKAGES_ONCE) the new packages' records alone, once the names and trees are in (`packages_once_on`)
        if packages_once_on() && self.names_in {
            self.parsed.extend(missing.iter().copied());
            let more = sk_sim::packages::parsed(text).records_with(&missing);
            self.packages.by_form.extend(more);
            return;
        }
        self.names_in = true;
        self.parsed.extend(missing.iter().copied());
        let want: Vec<u32> = self.parsed.iter().copied().collect();
        let more = sk_sim::packages::parsed(text).parse_with(&want); // (mq-run round 171: the text parsed once)
        self.packages.by_form.extend(more.by_form);
        self.packages.tree_lines.extend(more.tree_lines);
        self.packages.names.extend(more.names);
    }

    /// (mq-run round 189) The NPCs (reference, its base) whose own package list (the base's PKID, an `N` line) holds a ForceGreet
    /// package, each with that list as its stack (`pass` selects from it as from an alias stack: the first with an "any" schedule whose
    /// conditions pass). The engine's package selection reads an actor's own list below its aliases' and scenes', and a ForceGreet
    /// package there greets the player just as an alias's does: Whiterun's gate guard 000DC9E4 (base 000D1985) holds
    /// WhiterunGateGuardForcegreet 000D198B (GetStage DialogueWhiterunGuardGateStop 000D1984 == 0, within 2000 of 000D1986) over
    /// WhiterunGateGuardTravel 000D198A; his greeting's DialogueWhiterunGuardGateStopNote line sets 000D1984 10, whose Fragment_2
    /// unlocks the Large Wooden Gate 0001B1F1. The server's greet read only alias and scene packages, the games no longer open an
    /// engine's own dialogue (client Talk.cpp OwnDialogueHold), so nobody greeted and the gate stayed locked (batch-1201-1842 leg 1).
    pub fn base_greeters(&mut self, refs: &[(u32, u32)]) -> Vec<(u32, Vec<u32>)> {
        if self.base_lists.is_none() && packages_once_on() {
            // (r807, SK_GREET_PACKAGES_ONCE) the bases' lists from the one parse (its `N` lines, the last a base has: as the scan below)
            let parsed = self.text.as_ref().map(sk_sim::packages::parsed);
            let mut m = BTreeMap::new();
            for &(_, base) in refs {
                if let Some(l) = parsed.as_ref().and_then(|p| p.own_list(base)) {
                    m.insert(base, l.clone());
                }
            }
            self.base_lists_from = parsed;
            self.base_lists = Some(m);
        } else if let (Some(p), Some(m)) = (self.base_lists_from.as_ref(), self.base_lists.as_mut()) {
            for &(_, base) in refs {
                if !m.contains_key(&base) {
                    if let Some(l) = p.own_list(base) {
                        m.insert(base, l.clone());
                    }
                }
            }
        }
        if self.base_lists.is_none() {
            let mut m = BTreeMap::new();
            if let Some(text) = self.text.as_ref() {
                for line in text.lines() {
                    let t: Vec<&str> = line.split_whitespace().collect();
                    if t.first() == Some(&"N") && t.len() >= 3 {
                        if let Ok(base) = u32::from_str_radix(t[1], 16) {
                            m.insert(base, t[2..].iter().filter_map(|f| u32::from_str_radix(f, 16).ok()).collect::<Vec<u32>>());
                        }
                    }
                }
            }
            self.base_lists = Some(m);
        }
        let mut out = Vec::new();
        for &(r, base) in refs {
            let Some(list) = self.base_lists.as_ref().and_then(|m| m.get(&base)).cloned() else { continue };
            if !self.base_greets.contains_key(&base) {
                self.ensure(&list.iter().copied().collect());
                // (r722) each package's tree form: its template, or with SK_PACKAGE_OWN_TREE a template-less package's own tree
                let templates: Vec<u32> = list.iter().filter_map(|p| self.packages.tree_form(*p)).collect();
                let greets = templates.into_iter().any(|t| self.tree(t).is_some_and(|t| t.has_proc("ForceGreet")));
                self.base_greets.insert(base, greets);
            }
            if self.base_greets[&base] {
                out.push((r, list));
            }
        }
        out
    }

    fn tree(&mut self, template: u32) -> Option<&Tree> {
        if !self.trees.contains_key(&template) {
            let t = self.packages.tree_lines.get(&template).and_then(|l| Tree::parse(template, l));
            self.trees.insert(template, t);
        }
        self.trees.get(&template).and_then(|t| t.as_ref())
    }

    fn note(&mut self, npc: u32, why: String, log: &mut Vec<String>) {
        if self.said.get(&npc) != Some(&why) {
            log.push(format!("forcegreet: {npc:08X}: {why}"));
            self.said.insert(npc, why);
        }
    }

    /// (r795, 12-17) A traced NPC's decision (`trace`): said when `decision` changes, and every TRACE_EVERY s with `places`. main.rs
    /// traces its own part (the candidates, the NPC's stack) with `who` "main", this pass with "pass".
    pub fn trace_note(&mut self, npc: u32, who: &str, decision: String, places: &str) -> Option<String> {
        if !self.trace.contains(&npc) {
            return None;
        }
        let key = (npc ^ if who == "main" { 0x8000_0000 } else { 0 }, decision.clone());
        let again = self.traced.get(&key.0).is_some_and(|(d, t)| *d == key.1 && self.clock - t < TRACE_EVERY);
        if again {
            return None;
        }
        self.traced.insert(key.0, (decision.clone(), self.clock));
        Some(format!("forcegreet: trace {npc:08X} {who} t={:.1}: {decision} | {places}", self.clock))
    }

    /// One pass over the story's NPCs, on the server's model (`env`). `npcs`: (NPC, its alias package stack) as `Story::alias_actors`;
    /// `reported`: where a game reports the NPC is (its owner's), else the model's place for it is used; `players`: the players who may be
    /// greeted (joined, not in a conversation); `busy`: NPCs in a conversation now (no greet).
    /// The story NPCs whose selected alias package (as `pass` selects it: the first of the stack with an "any" schedule whose
    /// conditions pass) follows or escorts the player (a `Follow` / `Escort` procedure in its template's tree, its target input the
    /// player 0x14): (NPC, package). The story moves such an NPC with the party, so the server places it where the party is (main.rs
    /// `follow_party`): MQ203's Esbern (MQ203EsbernEscortPlayerThroughRatway 000A0E45, MQ203EsbernFollowPlayerToRiverwood 00037BFB)
    /// walks from the Ratway to the Sleeping Giant with the player, and the server's model had him in the Ratway Warrens (0003B696)
    /// still when MQ203's scene sent Delphine to him at stage 30 (mq-run round 14, leg 9: `alias 52 ... has no reference here`).
    /// An Escort package's lead (a package `followers` returned): its destination reference (the first near-a-reference Location
    /// input) and its "Distance to Wait for Player" (the template's input of that name: the escort walks ahead toward the destination
    /// and waits when the player is farther than this). None for a Follow package or when either is missing.
    /// MQ102HadvarEscortPlayerToRiverwood 0005421A (EscortPlayerWhenNear 00069665): Riverwood's marker 00038B08, 600 units.
    pub fn escort_lead(&mut self, pkg: u32) -> Option<(u32, f32)> {
        let p = self.packages.by_form.get(&pkg)?.clone();
        let template = if p.template != 0 { p.template } else { pkg };
        if !self.tree(template).is_some_and(|t| t.has_proc("Escort")) {
            return None;
        }
        let dest = p.inputs.iter().find_map(|(_, ty, v)| input_location(ty, v))?.0;
        let lead = p.inputs.iter().find_map(|(id, ty, v)| {
            let named = self.packages.names.get(&(template, *id)).is_some_and(|n| n.starts_with("Distance to Wait for Player"));
            match (named, input_value(ty, v)) {
                (true, PackageValue::Float(f)) => Some(f as f32),
                _ => None,
            }
        })?;
        Some((dest, lead))
    }

    /// The player's own alias package that takes the player to a reference (a `Sit` or `Travel` procedure in its template's tree, its
    /// target a reference input), selected as an NPC's is (the first of `stack` with an "any" schedule whose conditions pass, the
    /// player as the subject): (package, the reference). The game runs it on its own AI-driven player and its end fragment sets the
    /// stage when the player gets there; the server ends it where a player's pose reaches the reference (main.rs
    /// `tick_player_packages`). MQ101's PF_MQ101PlayerToChoppingBlock 00065C94 (alias 119, GetStage MQ101 95..200; Sit on the block
    /// 000AA7CC): its end sets 97 (mq-run round 48; leg 0 had it by the host's report).
    pub fn player_travel(&mut self, env: &mut ModelEnv, stack: &[u32], tick: u64) -> Option<(u32, u32)> {
        let all: BTreeSet<u32> = stack.iter().copied().collect();
        self.ensure(&all);
        let mut rolls = Rolls { seed: 0x706c_6179, entity: PLAYER_REF, stream: stream::AI, tick, n: 0 };
        for &pkg in stack {
            let p = self.packages.by_form.get(&pkg)?.clone();
            if p.month != -1 || p.dow != -1 || p.date != 0 || p.hour != -1 {
                return None;
            }
            let sol = Solution { subject: PLAYER_REF, package: pkg, quest: self.quest_of(env, pkg), ..Default::default() };
            match list_true(&p.conds, &sol, env, &mut rolls) {
                Ok(true) => {
                    let template = if p.template != 0 { p.template } else { pkg };
                    if !self.tree(template).is_some_and(|t| t.has_proc("Sit") || t.has_proc("Travel")) {
                        return None;
                    }
                    return p.inputs.iter().find_map(|(_, ty, v)| match input_value(ty, v) {
                        PackageValue::Ref(r) if r != PLAYER_REF => Some((pkg, r)),
                        _ => input_location(ty, v).map(|(r, _)| (pkg, r)),
                    });
                }
                Ok(false) => {}
                Err(_) => return None,
            }
        }
        None
    }

    /// An NPC's selected alias package (as `followers` selects it) when it is a Patrol (a `Patrol` procedure in its template's tree) to
    /// a reference (its SingleRef input): (package, the patrol's first marker). flyers.rs flies a flying race's patrol on the server:
    /// MQ101AlduinApproachPatrol 000D07F4 (alias 30, Alduin; GetStage MQ101 < 130; target 000D07F0), mq-run round 50.
    /// (r581) `links`: the NPC's linked references by keyword (a `tgt=3` target, `input_linked`).
    pub fn patrol(&mut self, env: &mut ModelEnv, npc: u32, stack: &[u32], links: &[(u32, u32)], tick: u64) -> Option<(u32, u32)> {
        let all: BTreeSet<u32> = stack.iter().copied().collect();
        self.ensure(&all);
        let mut rolls = Rolls { seed: 0x7061_7472, entity: npc, stream: stream::AI, tick, n: 0 };
        for &pkg in stack {
            let p = self.packages.by_form.get(&pkg)?.clone();
            if p.month != -1 || p.dow != -1 || p.date != 0 || p.hour != -1 {
                return None;
            }
            let sol = Solution { subject: npc, package: pkg, quest: self.quest_of(env, pkg), ..Default::default() };
            match list_true(&p.conds, &sol, env, &mut rolls) {
                Ok(true) => {
                    let template = if p.template != 0 { p.template } else { pkg };
                    if !self.tree(template).is_some_and(|t| t.has_proc("Patrol")) {
                        return None;
                    }
                    return p.inputs.iter().find_map(|(_, ty, v)| match input_value(ty, v) {
                        PackageValue::Ref(r) if ty == "SingleRef" && r != PLAYER_REF && r != npc => Some((pkg, r)),
                        _ => input_linked(ty, v, links).filter(|_| ty == "SingleRef").map(|r| (pkg, r)),
                    });
                }
                Ok(false) => {}
                Err(_) => return None,
            }
        }
        None
    }

    /// (mq-run round 98) An NPC's first alias package with an Orbit procedure in its template's tree (Orbit 00015B84: TargetLocation 01,
    /// InnerRadius 02, OuterRadius 03, Height 04) whose conditions are not false: (package, the Location's reference, inner radius,
    /// height, whether its conditions were refused). flyers.rs `Aloft` flies a story dragon's combat orbit on it: MQ301DragonOrbitDragonsreach
    /// 00048BB1 (MQ301 alias 4, Odahviing: 000485CE, 3000, 2000). Packages before it whose conditions hold and that are no orbit stop the
    /// search (that package is his, not an orbit).
    pub fn orbit(&mut self, env: &mut ModelEnv, npc: u32, stack: &[u32], tick: u64) -> Option<(u32, u32, f32, f32, bool)> {
        let all: BTreeSet<u32> = stack.iter().copied().collect();
        self.ensure(&all);
        let mut rolls = Rolls { seed: 0x6f72_6269, entity: npc, stream: stream::AI, tick, n: 0 };
        for &pkg in stack {
            let p = self.packages.by_form.get(&pkg)?.clone();
            let sol = Solution { subject: npc, package: pkg, quest: self.quest_of(env, pkg), ..Default::default() };
            let refused = match list_true(&p.conds, &sol, env, &mut rolls) {
                Ok(true) => false,
                Ok(false) => continue,
                Err(_) => true,
            };
            let template = if p.template != 0 { p.template } else { pkg };
            if !self.tree(template).is_some_and(|t| t.has_proc("Orbit")) {
                if refused {
                    continue;
                }
                return None;
            }
            let float = |id: u8| p.inputs.iter().find(|(i, ty, _)| *i == id && ty == "Float").and_then(|(_, _, v)| v.trim_start_matches('f').parse::<f32>().ok());
            let loc = p.inputs.iter().find_map(|(_, ty, v)| input_location(ty, v)).map(|(r, _)| r)?;
            return Some((pkg, loc, float(2).unwrap_or(0.0), float(4).unwrap_or(0.0), refused));
        }
        None
    }

    /// (mq-run round 299) The flight package a story-held flyer runs now, by the engine's stack order (the first whose conditions hold):
    /// an Orbit (the Orbit template 00015B84's procedure Orbit, inputs 01 TargetLocation, 02 InnerRadius, 03 OuterRadius, 04 Height)
    /// or a Hover (the Hover template 000C895C's procedure Hover, inputs 05 Hover Location, 06 Height), packages.txt. Any other first
    /// package: None (not a flight this module flies). -> (package, orbit?, its location reference, InnerRadius, OuterRadius (Hover: 0,
    /// 0), the height). (round 305) An absent Orbit input takes the Orbit procedure's own default (0x140426090: Inner 3000, Outer 3500,
    /// Height 1000) under `SK_FLIGHT_ENGINE_RULES`, else 0 as before; an absent Hover Height is 0 either way (0x140422EE0).
    #[allow(clippy::type_complexity)]
    /// (r581) `links`: the NPC's linked references by keyword (a `loc=6` Location, `input_linked`).
    pub fn flight_package(&mut self, env: &mut ModelEnv, npc: u32, stack: &[u32], links: &[(u32, u32)], tick: u64) -> Option<(u32, bool, u32, f32, f32, f32)> {
        let all: BTreeSet<u32> = stack.iter().copied().collect();
        self.ensure(&all);
        let mut rolls = Rolls { seed: 0x666c_7974, entity: npc, stream: stream::AI, tick, n: 0 };
        for &pkg in stack {
            let p = self.packages.by_form.get(&pkg)?.clone();
            let sol = Solution { subject: npc, package: pkg, quest: self.quest_of(env, pkg), ..Default::default() };
            match list_true(&p.conds, &sol, env, &mut rolls) {
                Ok(true) => {}
                Ok(false) | Err(_) => continue,
            }
            let template = if p.template != 0 { p.template } else { pkg };
            let orbit = self.tree(template).is_some_and(|t| t.has_proc("Orbit"));
            let hover = !orbit && self.tree(template).is_some_and(|t| t.has_proc("Hover"));
            if !orbit && !hover {
                return None;
            }
            let float = |id: u8| p.inputs.iter().find(|(i, ty, _)| *i == id && ty == "Float").and_then(|(_, _, v)| v.trim_start_matches('f').parse::<f32>().ok());
            let loc = p.inputs.iter().find_map(|(_, ty, v)| input_location(ty, v).map(|(r, _)| r).or_else(|| input_linked(ty, v, links).filter(|_| ty == "Location")))?;
            let d = |v: f32| if crate::flyers::flight_engine_rules_on() { v } else { 0.0 };
            return Some(if orbit {
                (pkg, true, loc, float(2).unwrap_or(d(3000.0)), float(3).unwrap_or(d(3500.0)), float(4).unwrap_or(d(1000.0)))
            } else {
                (pkg, false, loc, 0.0, 0.0, float(6).unwrap_or(0.0))
            });
        }
        None
    }

    pub fn followers(&mut self, env: &mut ModelEnv, npcs: &[(u32, Vec<u32>)], tick: u64) -> Vec<(u32, u32)> {
        let all: BTreeSet<u32> = npcs.iter().flat_map(|(_, v)| v.iter().copied()).collect();
        self.ensure(&all);
        let mut out = Vec::new();
        for (npc, stack) in npcs {
            let npc = *npc;
            let mut rolls = Rolls { seed: 0x666f_6c6c, entity: npc, stream: stream::AI, tick, n: 0 };
            let mut selected = None;
            for &pkg in stack {
                let Some(p) = self.packages.by_form.get(&pkg) else { break };
                if p.month != -1 || p.dow != -1 || p.date != 0 || p.hour != -1 {
                    break;
                }
                let sol = Solution { subject: npc, package: pkg, quest: self.quest_of(env, pkg), ..Default::default() };
                let conds = p.conds.clone();
                match list_true(&conds, &sol, env, &mut rolls) {
                    Ok(true) => {
                        selected = Some(pkg);
                        break;
                    }
                    Ok(false) => {}
                    Err(_) => break,
                }
            }
            let Some(pkg) = selected else { continue };
            let p = self.packages.by_form[&pkg].clone();
            let at_player = p.inputs.iter().any(|(_, ty, v)| ty == "SingleRef" && input_value(ty, v) == PackageValue::Ref(PLAYER_REF));
            let template = if p.template != 0 { p.template } else { pkg };
            if at_player && self.tree(template).is_some_and(|t| t.has_proc("Follow") || t.has_proc("Escort")) {
                out.push((npc, pkg));
            }
        }
        out
    }

    /// The seed lint (mq-run round 59): each story NPC's selected alias package (as `pass` selects it: the first of the stack with an
    /// "any" schedule whose own conditions pass) and the stages its conditions want NOT done (`GetStageDone(Q, s) == 0`, or `!= 1`). A
    /// package selected because a stage below its quest's current stage is missing from the ledger is the stale pick of round 56 (leg 7's
    /// MQ103DelphineHoldPosition: GetStageDone MQ104 12 == 0 with MQ104 at 15, the seed's ledger lacking 12): the caller compares each
    /// wanted-not-done stage with the quest's current stage. -> (npc, package, its editor id, [(quest, stage)]); an NPC whose walk stops
    /// (a schedule, a condition the server does not serve, no package selected) is left out.
    pub fn picks(&mut self, env: &mut ModelEnv, npcs: &[(u32, Vec<u32>)]) -> Vec<(u32, u32, String, Vec<(u32, u16)>)> {
        let all: BTreeSet<u32> = npcs.iter().flat_map(|(_, v)| v.iter().copied()).collect();
        self.ensure(&all);
        let mut out = Vec::new();
        for (npc, stack) in npcs {
            let mut rolls = Rolls { seed: 0x6f72_6365, entity: *npc, stream: stream::AI, tick: 0, n: 0 };
            for &pkg in stack {
                let Some(p) = self.packages.by_form.get(&pkg) else { break };
                if p.month != -1 || p.dow != -1 || p.date != 0 || p.hour != -1 {
                    break;
                }
                let sol = Solution { subject: *npc, package: pkg, quest: self.quest_of(env, pkg), ..Default::default() };
                match list_true(&p.conds, &sol, env, &mut rolls) {
                    Ok(true) => {
                        let not_done = p.conds.iter().filter(|c| c.func == 59 && c.op_flags & 0x04 == 0).filter_map(|c| {
                            let v = f32::from_bits(c.value_bits);
                            ((c.op() == 0 && v == 0.0) || (c.op() == 1 && v == 1.0)).then_some((c.p1, c.p2 as u16))
                        }).collect();
                        out.push((*npc, pkg, p.edid.clone(), not_done));
                        break;
                    }
                    Ok(false) => {}
                    Err(_) => break,
                }
            }
        }
        out
    }

    /// (r1129, SK_GREET_WALKS_DOOR) One pass of `npc`'s walk from `here` to player `c` through the load doors between them, at `pace`: the
    /// story's place for it goes along the way, its space changing at the door. Returns the seconds left, None when no way is known.
    fn door_step(&mut self, env: &ModelEnv, npc: u32, pkg: u32, here: (u32, [f32; 3]), c: &Candidate, pace: f32, log: &mut Vec<String>) -> Option<f64> {
        let to = (c.space, c.pos);
        let steps = self.movable.contains(&npc);
        let far = |w: &DoorWalk| w.to.0 != to.0 || (0..3).map(|k| (w.to.1[k] - to.1[k]).powi(2)).sum::<f32>() > DOOR_WALK_REPATH * DOOR_WALK_REPATH;
        let old = self.door_walks.get(&npc).filter(|w| w.pkg == pkg && w.conn == c.conn).cloned();
        let mut w = match old {
            // (at its end and still told to walk: the player moved on a little; the way is taken anew)
            Some(w) if !far(&w) && !w.there => w,
            old => {
                let Some(way) = env.with_model(|m| m.way_points(here, to)) else {
                    self.door_walks.remove(&npc);
                    return None;
                };
                let left = way.last().map_or(0.0, |p| p.2);
                if here.0 != to.0 && left > DOOR_WALK_FAR {
                    self.door_walks.remove(&npc);
                    return None;
                }
                if old.is_none() || here.0 != to.0 {
                    log.push(format!("forcegreet: {npc:08X} on {pkg:08X}: walks from {:08X} ({:.0},{:.0},{:.0}) to player #{} in {:08X}, {left:.0} units by the load door: greeted once there (SK_GREET_WALKS_DOOR)", here.0, here.1[0], here.1[1], here.1[2], c.conn, to.0));
                }
                // (one put down only at the end has walked its time already: kept; one that steps starts from where it is)
                DoorWalk { pkg, conn: c.conn, to, way, got: old.as_ref().filter(|w| !steps && !w.there).map_or(0.0, |w| w.got), there: false, last: old.map_or(self.clock, |w| w.last) }
            }
        };
        let total = w.way.last().map_or(0.0, |p| p.2);
        // (the end is in the player's space, however near its door they stand)
        let landing = w.way.iter().rposition(|p| p.0 != to.0).and_then(|i| w.way.get(i + 1)).map_or(0.0, |p| p.2);
        let end = (total - DOOR_WALK_SHORT).max(landing).max(0.0);
        w.got = (w.got + pace * (self.clock - w.last).clamp(0.0, 2.0) as f32).min(end);
        w.last = self.clock;
        w.there = w.got >= end;
        if steps || w.there {
            if let Some((space, pos)) = crate::papyrus::model::along_way(&w.way, w.got) {
                if !env.with_model(|m| m.place_on_way(npc, space, pos)) {
                    self.door_walks.remove(&npc);
                    return None;
                }
                if space != here.0 {
                    log.push(format!("forcegreet: {npc:08X} on {pkg:08X}: through the load door from {:08X} into {space:08X} at ({:.0},{:.0},{:.0}): the server's place for it, on its way to player #{}", here.0, pos[0], pos[1], pos[2], c.conn));
                }
            }
        }
        let left = ((end - w.got) / pace.max(1.0)) as f64;
        self.door_walks.insert(npc, w); // (at its end its own ForceGreet branch decides from the next pass on)
        Some(left)
    }

    pub fn pass(&mut self, env: &mut ModelEnv, npcs: &[(u32, Vec<u32>)], reported: &BTreeMap<u32, [f32; 3]>, players: &[Candidate], busy: &BTreeSet<u32>, tick: u64) -> Pass {
        let mut out = Pass::default();
        self.running.clear();
        let all: BTreeSet<u32> = npcs.iter().flat_map(|(_, v)| v.iter().copied()).collect();
        self.ensure(&all);
        let live: BTreeSet<u32> = npcs.iter().map(|n| n.0).collect();
        self.done.retain(|n, _| live.contains(n));
        self.door_walks.retain(|n, _| live.contains(n));
        let by_door = greet_walks_door_on();
        // (round 294) a greet whose conversation ended with nothing picked runs again once its wait is over
        let clock = self.clock;
        let back = |n: &u32| !self.when_back.contains(n) || reported.contains_key(n);
        let due: Vec<u32> = self.retry.iter().filter(|(n, &t)| clock >= t && back(n)).map(|(&n, _)| n).collect();
        for n in due {
            self.retry.remove(&n);
            let lost = self.when_back.remove(&n);
            if self.done.remove(&n).is_some() {
                out.log.push(if lost {
                    format!("forcegreet: {n:08X}: its last greet's conversation ended when its holder's game lost it; reported again: it may greet again")
                } else {
                    format!("forcegreet: {n:08X}: its last greet's conversation ended with nothing picked: it may greet again")
                });
            }
        }
        let quest_of = |pkg: u32| if env.with_model(|m| m.scene_quest_conds) { self.quests.get(&pkg).copied().unwrap_or(0) } else { 0 };
        let quest_of: BTreeMap<u32, u32> = all.iter().map(|&p| (p, quest_of(p))).filter(|x| x.1 != 0).collect();
        for (npc, stack) in npcs {
            let npc = *npc;
            // only the NPCs one of whose story packages greets or seats them (the rest are not this module's)
            // (r722) each package's tree form: its template, or with SK_PACKAGE_OWN_TREE a template-less package's own tree
            let templates: Vec<u32> = stack.iter().filter_map(|p| self.packages.tree_form(*p)).collect();
            let tracing = self.trace.contains(&npc);
            let finds = puppet_find_on();
            if !templates.into_iter().any(|t| self.tree(t).is_some_and(|t| t.has_proc("ForceGreet") || t.sit_input().is_some() || (finds && t.find_sit().is_some()))) {
                if tracing {
                    out.log.extend(self.trace_note(npc, "pass", format!("no ForceGreet or seat in the trees of {stack:08X?}"), ""));
                }
                continue;
            }
            let mut rolls = Rolls { seed: 0x6f72_6365, entity: npc, stream: stream::AI, tick, n: 0 };
            // the selected alias package: the first of the stack whose schedule is any and whose own conditions pass
            let mut selected = None;
            let mut undecided = None;
            // (r795) a traced NPC's packages as the selection judged them
            let mut judged: Vec<String> = Vec::new();
            for &pkg in stack {
                let Some(p) = self.packages.by_form.get(&pkg) else {
                    undecided = Some(format!("package {pkg:08X} is not in packages.txt"));
                    break;
                };
                if p.month != -1 || p.dow != -1 || p.date != 0 || p.hour != -1 {
                    // (r876, SK_GREET_PASS_HOURS) a package scheduled by the hour alone, on the server's world clock: the engine's window
                    // (`TESPackage::IsValid` 0x14044A990 -> 0x14044B750, sk-sim select.rs `in_window`); outside it the next package
                    if p.month == -1 && p.dow == -1 && p.date == 0 && self.world_clock && pass_hours_on() {
                        let start = p.minute as f32 * 0.016_666_668 + p.hour as f32;
                        let now = sk_sim::ai::conditions::CondEnv::game_hour(&*env);
                        if !sk_sim::ai::select::in_window(start, p.duration, now) {
                            if tracing {
                                judged.push(format!("{pkg:08X} not in its hours at {now:.2}"));
                            }
                            continue;
                        }
                    } else {
                        undecided = Some(format!("{} ({pkg:08X}) runs on a schedule: not decided here", p.edid));
                        break;
                    }
                }
                let sol = Solution { subject: npc, package: pkg, quest: quest_of.get(&pkg).copied().unwrap_or(0), ..Default::default() };
                let conds = p.conds.clone();
                env.positions.remove(&PLAYER_REF);
                // (round 224) no player is between spaces on the server (`player_space_known_on`)
                env.moving_into_new_space = player_space_known_on().then_some(false);
                let r = list_true(&conds, &sol, env, &mut rolls);
                if tracing {
                    let mut own = Rolls { seed: 0x7472_6163, entity: npc, stream: stream::AI, tick, n: 0 };
                    let each: Vec<String> = conds
                        .iter()
                        .map(|it| match list_true(std::slice::from_ref(it), &sol, env, &mut own) {
                            Ok(b) => format!("{}({:X},{})={}", it.func, it.p1, it.p2, if b { "T" } else { "F" }),
                            Err(u) => format!("{}=?{}", it.func, u.func),
                        })
                        .collect();
                    judged.push(format!("{pkg:08X} {} [{}]", match &r { Ok(true) => "T", Ok(false) => "F", Err(_) => "?" }, each.join(",")));
                }
                env.moving_into_new_space = None;
                match r {
                    Ok(true) => {
                        selected = Some(pkg);
                        break;
                    }
                    Ok(false) => {}
                    Err(u) => {
                        undecided = Some(format!("{} ({pkg:08X})'s conditions read function {} the server does not serve", p.edid, u.func));
                        break;
                    }
                }
            }
            let Some(pkg) = selected else {
                if tracing {
                    out.log.extend(self.trace_note(npc, "pass", format!("no package selected: {} ({undecided:?})", judged.join("; ")), ""));
                }
                self.done.remove(&npc);
                if let Some(why) = undecided {
                    self.note(npc, why, &mut out.log);
                } else {
                    self.said.remove(&npc);
                }
                continue;
            };
            if self.done.get(&npc).is_some_and(|&d| d != pkg) {
                self.done.remove(&npc); // (another package was selected in between: the completed one may run again)
            }
            let p = self.packages.by_form[&pkg].clone();
            let form = self.packages.tree_form(pkg).unwrap_or(p.template); // (r722: a template-less package's own tree with SK_PACKAGE_OWN_TREE)
            let Some(tree) = self.tree(form).cloned() else {
                self.note(npc, format!("{} ({pkg:08X}): its template {:08X}'s tree is not in packages.txt", p.edid, p.template), &mut out.log);
                continue;
            };
            // where it is: its own reported position, in the story's space for it
            let placed = env.with_model(|m| m.ref_place(npc));
            let here = match (reported.get(&npc), placed) {
                (Some(p), Some((space, _))) => Some((space, *p)),
                (_, placed) => placed,
            };
            // (r1129, SK_GREET_WALKS_DOOR) and its body's space, where the server has a body for it the story does not hold itself. With
            // neither, only the story's space is known, and a city's worldspace has its parent's coordinates: not told apart
            let known = self.bodies.get(&npc).copied().filter(|_| by_door && !self.movable.contains(&npc));
            let body = known.filter(|b| placed.is_none_or(|p| p.0 != b.0)); // (in one space: as before)
            let here = body.or(here);
            let exact = known.is_some() || self.movable.contains(&npc) || !reported.contains_key(&npc);
            let one_space = |a: u32, b: u32| a == b || (!exact && crate::travel::root_space(a) == crate::travel::root_space(b));
            // the package's inputs, for its conditions (run-on 6, flag 0x08, GetNumericPackageData, GetWithinPackageLocation)
            env.package_inputs.retain(|k, _| k.0 != pkg);
            env.package_locations.retain(|k, _| k.0 != pkg);
            let mut loc_space = BTreeMap::new();
            // the inputs near the player (`loc=0,14,R`: the generic ForceGreet's 4B, within 300 of the player), placed per candidate below
            let mut near_player: Vec<(u8, f32)> = Vec::new();
            let mut near_self: BTreeSet<u8> = BTreeSet::new(); // (r1129) the inputs near the greeter itself
            // (mq-run round 196) an input the package does not list is its template's (the package carries only the template's
            // public inputs): MQ302CouncilForceGreet1Ulfric 00028DB7 lists no 4B, so its Travel to within 300 of the player read no
            // location and the greet never came. Off with SK_SCENE_QUEST_CONDS=0 (the package's own inputs only, as before).
            let mut inputs = p.inputs.clone();
            if env.with_model(|m| m.scene_quest_conds) {
                self.ensure(&[p.template].into_iter().collect());
                if let Some(t) = self.packages.by_form.get(&p.template) {
                    for x in &t.inputs {
                        if !inputs.iter().any(|y| y.0 == x.0) {
                            inputs.push(x.clone());
                        }
                    }
                }
            }
            for (id, ty, v) in &inputs {
                env.package_inputs.insert((pkg, *id), input_value(ty, v));
                if let Some((r, radius)) = input_location(ty, v).filter(|l| l.0 == PLAYER_REF) {
                    near_player.push((*id, radius));
                    let _ = r;
                } else if let Some((r, radius)) = input_location(ty, v) {
                    if let Some((space, c)) = env.with_model(|m| m.ref_place(r)) {
                        env.package_locations.insert((pkg, *id), (c, radius));
                        loc_space.insert(*id, space);
                    }
                } else if let Some((alias, radius)) = input_near_actor(ty, v).filter(|_| env.with_model(|m| m.scene_quest_conds)) {
                    // (mq-run round 196) near the package's own actor (PLDT 12) or its quest's reference alias (8): MQ302's council
                    // ForceGreets' 3E (the player within 1500 of the greeter) gates their ForceGreet branches
                    let quest = quest_of.get(&pkg).copied().unwrap_or(0);
                    let r = match alias {
                        None => npc,
                        Some(a) if quest != 0 => env.with_model(|m| m.start_fill(quest, a)),
                        Some(_) => 0,
                    };
                    let place = (r != 0).then(|| env.with_model(|m| m.ref_place(r))).flatten();
                    let place = place.map(|(s, p)| (s, if r == npc { reported.get(&npc).copied().unwrap_or(p) } else { p }));
                    let place = if r == npc && body.is_some() { body } else { place };
                    if r == npc {
                        near_self.insert(*id);
                    }
                    if let Some((space, c)) = place {
                        env.package_locations.insert((pkg, *id), (c, radius));
                        loc_space.insert(*id, space);
                    }
                }
            }
            // the seat its tree falls back on
            if let Some(PackageValue::Ref(seat)) = tree.sit_input().and_then(|i| env.package_inputs.get(&(pkg, i)).copied()) {
                if seat != PLAYER_REF {
                    out.seats.insert(npc, seat);
                }
            } else if let Some((li, si)) = tree.find_sit().filter(|_| finds) {
                // (r876, SK_PUPPET_FIND) the seat its Find finds, by the engine's rule (`find_seat`)
                let quest = quest_of.get(&pkg).copied().unwrap_or(0);
                let at = reported.get(&npc).copied();
                match self.find_seat(env, npc, at, quest, &inputs, li, si, &out.seats) {
                    Ok(seat) => {
                        out.seats.insert(npc, seat);
                    }
                    Err(why) => self.note(npc, format!("{} ({pkg:08X}): its Find finds no seat the server can hold: {why}", p.edid), &mut out.log),
                }
            }
            if !tree.has_proc("ForceGreet") || busy.contains(&npc) || self.done.get(&npc) == Some(&pkg) {
                if tracing {
                    let why = format!("{pkg:08X} selected ({}); no greet: ForceGreet in its tree {}, in a conversation {}, greeted from it already {}", judged.join("; "), tree.has_proc("ForceGreet"), busy.contains(&npc), self.done.get(&npc) == Some(&pkg));
                    out.log.extend(self.trace_note(npc, "pass", why, ""));
                }
                continue;
            }
            // (r1122, SK_GREET_ENABLED_ONLY) nobody is there to walk or to speak
            if greet_enabled_only_on() && !env.with_model(|m| m.is_enabled(npc)) {
                self.walks.remove(&npc);
                self.note(npc, format!("{} ({pkg:08X}): no greet and no walk to one: the NPC is disabled (the story's record)", p.edid), &mut out.log);
                continue;
            }
            // the player the branch fires for: each in turn, nearest the NPC first, in the NPC's space (or a location's)
            let spaces: BTreeSet<u32> = here.map(|h| h.0).into_iter().chain(loc_space.values().copied()).collect();
            let mut order: Vec<&Candidate> = players.iter().filter(|c| spaces.contains(&c.space)).collect();
            // (r795) a traced NPC: where the pass has it, which players it tries, and each one's tree
            let mut tried: Vec<String> = Vec::new();
            let mut tried_at: Vec<String> = Vec::new();
            let d2 = |c: &Candidate| here.map_or(0.0, |(_, h)| (0..3).map(|k| (c.pos[k] - h[k]).powi(2)).sum::<f32>());
            // (r1129, SK_GREET_WALKS_DOOR) its own space's players first: a distance across a load door says nothing
            let across = |c: &Candidate| by_door && here.is_some_and(|h| !one_space(h.0, c.space));
            order.sort_by(|a, b| across(a).cmp(&across(b)).then(d2(a).total_cmp(&d2(b))).then(a.conn.cmp(&b.conn)));
            // (mq-run round 406) the player its walk goes to already is tried first: another coming nearer does not restart the walk
            if let Some(kept) = self.door_walks.get(&npc).filter(|w| w.pkg == pkg).map(|w| w.conn).or_else(|| self.walks.get(&npc).filter(|w| w.0 == pkg).map(|w| w.1)) {
                order.sort_by_key(|c| c.conn != kept);
            }
            let sol = Solution { subject: npc, package: pkg, quest: quest_of.get(&pkg).copied().unwrap_or(0), ..Default::default() };
            let mut walking = None;
            // (r1129) the player in another space it walks to, by its Travel or already its ForceGreet
            let mut door: Option<Candidate> = None;
            let placed_locs: Vec<(u8, u32, ([f32; 3], f32))> = loc_space.iter().filter_map(|(&id, &s)| env.package_locations.get(&(pkg, id)).map(|&l| (id, s, l))).collect();
            for c in order {
                // (r1129) a Location holds only who is in its space
                if by_door {
                    for &(id, s, l) in &placed_locs {
                        if s == c.space || (near_self.contains(&id) && one_space(s, c.space)) {
                            env.package_locations.insert((pkg, id), l);
                        } else {
                            env.package_locations.remove(&(pkg, id));
                        }
                    }
                }
                env.positions.insert(PLAYER_REF, c.pos);
                for &(id, radius) in &near_player {
                    env.package_locations.insert((pkg, id), (c.pos, radius));
                }
                env.asker.set(c.conn);
                env.moving_into_new_space = Some(false);
                env.riding_mount = Some(false); // (the party's rides are carts: no mount; the generic ForceGreet tree reads it)
                // (mq-run round 406) nor one in another space than the greeter: it detects nobody through a load door
                let elsewhere = here.is_some_and(|h| h.0 != c.space);
                env.detection_of_player.insert(npc, if c.sneaking || elsewhere { 0 } else { 1 });
                if tracing {
                    tried.push(format!("#{} {}", c.conn, explain_tree(&tree, &sol, env, npc, tick)));
                    tried_at.push(format!("#{} {:08X} ({:.0},{:.0},{:.0}) {:.0} off", c.conn, c.space, c.pos[0], c.pos[1], c.pos[2], d2(c).sqrt()));
                }
                match tree.active(0, &sol, env, &mut rolls) {
                    Ok(Some(leaf)) if across(c) && matches!(&tree.nodes[leaf].kind, Kind::Proc(n) if n == "ForceGreet") => {
                        door = door.or(Some(c.clone())); // (r1129: never a greet across a load door; it walks to them)
                    }
                    Ok(Some(leaf)) if matches!(&tree.nodes[leaf].kind, Kind::Proc(n) if n == "ForceGreet") => {
                        self.door_walks.remove(&npc);
                        out.greets.push(Greet { npc, package: pkg, conn: c.conn });
                        out.log.push(format!("forcegreet: {npc:08X} on {} ({pkg:08X}): its ForceGreet branch fires for player #{} : the server greets", p.edid, c.conn));
                        self.done.insert(npc, pkg);
                        self.greets += 1;
                        break;
                    }
                    // its Travel to the player (the generic ForceGreet 0003C1C4: walk to within 300 of the player, then greet): the
                    // walk's time (stand-in below), for the nearest player it applies to
                    Ok(Some(leaf)) if walking.is_none() && matches!(&tree.nodes[leaf].kind, Kind::Proc(n) if n == "Travel") && tree.nodes[leaf].params.first().is_some_and(|i| near_player.iter().any(|n| n.0 == *i)) => {
                        let radius = near_player.iter().find(|n| Some(&n.0) == tree.nodes[leaf].params.first()).map_or(0.0, |n| n.1);
                        let d = here.map_or(0.0, |h| env.with_model(|m| greet_walk_len(m, h, (c.space, c.pos))));
                        walking = Some((c.conn, (d - radius).max(0.0) / crate::papyrus::scenes::WALK));
                        if across(c) || (by_door && self.door_walks.get(&npc).is_some_and(|w| w.pkg == pkg && w.conn == c.conn)) {
                            door = door.or(Some(c.clone()));
                        }
                    }
                    Ok(_) => {}
                    Err(u) => {
                        self.note(npc, format!("{} ({pkg:08X}): its tree reads function {} the server does not serve", p.edid, u.func), &mut out.log);
                        break;
                    }
                }
            }
            // The walk to the player (server rule, not decompiled: the server does not walk an NPC a game simulates; forcegreet.rs's
            // module doc). The engine's NPC walks to within the location's radius of the player at NPC_Default_MT's walk (80.1 units/s)
            // and greets there; the server greets when that walk's time from where it has the NPC has run (re-measured each pass while
            // the same player stays the one walked to). MQ102IrilethForcegreetPlayer (000D39C4, scene 000D39C2's action 7): her
            // greeting's choice (topic 000D398B) sets MQ102 90 (mq-run round 44).
            // (r1129, SK_GREET_WALKS_DOOR) the walk's target, when it is the walked-to player (or the only one, its ForceGreet across a door)
            let door = door.filter(|d| walking.is_none_or(|w| w.0 == d.conn));
            if let (Some(c), Some(h), true) = (door, here, self.walk && self.done.get(&npc) != Some(&pkg) && !out.greets.iter().any(|g| g.npc == npc)) {
                self.walks.remove(&npc);
                let pace = if p.flags & 0x2000 != 0 { p.speed.map_or(crate::papyrus::scenes::WALK, crate::papyrus::scenes::package_pace) } else { crate::papyrus::scenes::WALK };
                match self.door_step(env, npc, pkg, h, &c, pace, &mut out.log) {
                    Some(eta) => {
                        let (space, pos) = env.with_model(|m| m.ref_place(npc)).unwrap_or(h);
                        let interior = env.with_model(|m| m.world.cells.contains_key(&space));
                        self.running.insert(npc, crate::coming::Coming { to: c.conn, eta, space, cell: if interior { space } else { 0 }, pos, waits: false });
                    }
                    None => self.note(npc, format!("{} ({pkg:08X}): no way known through the load doors, or none within {DOOR_WALK_FAR:.0}, from {:08X} to player #{} in {:08X}: it waits, no greet (never one across a door)", p.edid, h.0, c.conn, c.space), &mut out.log),
                }
            } else if self.done.get(&npc) != Some(&pkg) && !out.greets.iter().any(|g| g.npc == npc) {
                self.door_walks.remove(&npc);
                match walking.filter(|_| self.walk) {
                    Some((conn, secs)) => {
                        let start = match self.walks.get(&npc) {
                            Some(&(pk, cn, t0)) if pk == pkg && cn == conn => t0,
                            _ => {
                                out.log.push(format!("forcegreet: {npc:08X} on {} ({pkg:08X}): its Travel to player #{conn} runs ({secs:.1} s of walk): greeted when it is done", p.edid));
                                self.walks.insert(npc, (pkg, conn, self.clock));
                                self.clock
                            }
                        };
                        if self.clock - start >= secs as f64 {
                            out.greets.push(Greet { npc, package: pkg, conn });
                            out.log.push(format!("forcegreet: {npc:08X} on {} ({pkg:08X}): walked to player #{conn} ({:.1} s): the server greets", p.edid, self.clock - start));
                            self.done.insert(npc, pkg);
                            self.walks.remove(&npc);
                            self.greets += 1;
                        } else {
                            // (round 316) the walk's time left and the server's place for the NPC (the stand-in does not move it:
                            // the place the walk is measured from); the cell when that place is an interior
                            if let Some((space, pos)) = here {
                                let interior = env.with_model(|m| m.world.cells.contains_key(&space));
                                let eta = (secs as f64 - (self.clock - start)).max(0.0);
                                let cell = if interior { space } else { 0 };
                                self.running.insert(npc, crate::coming::Coming { to: conn, eta, space, cell, pos, waits: false });
                            }
                        }
                    }
                    None => {
                        self.walks.remove(&npc);
                    }
                }
            }
            if tracing {
                // (in the players' order, not the pass's nearest-first: the line is said again only when the decision changes; leg 01's run
                // re-said it each pass as the party's order to the guard changed, 183 lines)
                tried.sort();
                tried_at.sort();
                let greeted = out.greets.iter().any(|g| g.npc == npc);
                let why = format!(
                    "{pkg:08X} selected ({}); spaces {spaces:08X?}; {} of {} players tried; greeted {greeted}, walking {:?}; {}",
                    judged.join("; "),
                    tried.len(),
                    players.len(),
                    self.walks.get(&npc),
                    tried.join(" ; ")
                );
                let at = format!("here {:?} ({}); {}", here.map(|(s, p)| (format!("{s:08X}"), p.map(|x| x.round()))), if reported.contains_key(&npc) { "reported" } else { "the model's" }, tried_at.join(", "));
                out.log.extend(self.trace_note(npc, "pass", why, &at));
            }
            env.positions.remove(&PLAYER_REF);
            env.detection_of_player.remove(&npc);
            env.moving_into_new_space = None;
            env.riding_mount = None;
        }
        out
    }
}

/// How far a story follower may be from the nearest player in its space before the server puts it back with the party
/// (`follow_party`). A Follow package keeps the actor within a few hundred units of the player; past this the server's place for it
/// is stale (it moved with the party while the server only re-placed it on a change of space). An Escort package's own
/// "Distance to Wait for Player" replaces it (`ForceGreets::escort_lead`).
pub const FOLLOW_STALE: f32 = 512.0;

/// Where the server puts a story follower of the party (`ForceGreets::followers`): in the space most of the party is in (the first
/// player's, on a tie), at its owner's reported pose when that is in that space too, else by the nearest player there: an escort
/// (`lead`: its destination's position and its "Distance to Wait for Player") that far ahead of the player toward its destination
/// (no farther than the destination), a follower beside the player. None when the server's place for it (`story`: space and
/// position) is already in that space within the lead (FOLLOW_STALE for a follower) of a player.
/// mq-run round 27, leg 1 (MQ102A 40): the follower was only re-placed on a change of space, so Hadvar's place stayed at the cave
/// mouth (13605, -53666) while the party walked to Riverwood in the same worldspace; scene 0002BFAC's Travel to Riverwood then walked
/// him ~7200 units (~90 s) where the game's Hadvar, escorting the party (MQ102HadvarEscortPlayerToRiverwood, ahead of it by up to
/// 600), finished the scene's walk ~40 s after the party crossed its trigger.
pub fn follow_party(story: Option<(u32, [f32; 3])>, owner: Option<(u32, [f32; 3])>, party: &[(u32, [f32; 3])], lead: Option<([f32; 3], f32)>) -> Option<(u32, [f32; 3])> {
    let count = |s: u32| party.iter().filter(|p| p.0 == s).count();
    let mut space = None;
    for p in party {
        if space.is_none_or(|s| count(p.0) > count(s)) {
            space = Some(p.0);
        }
    }
    let space = space?;
    let d2 = |a: [f32; 3], b: [f32; 3]| (a[0] - b[0]).powi(2) + (a[1] - b[1]).powi(2) + (a[2] - b[2]).powi(2);
    let here: Vec<[f32; 3]> = party.iter().filter(|p| p.0 == space).map(|p| p.1).collect();
    let nearest = |at: [f32; 3]| here.iter().copied().min_by(|a, b| d2(*a, at).total_cmp(&d2(*b, at)));
    let keep = lead.map_or(FOLLOW_STALE, |l| l.1.max(FOLLOW_STALE));
    let first = match story.filter(|p| p.0 == space) {
        Some((_, at)) => {
            let n = nearest(at)?;
            if d2(n, at) <= keep * keep {
                return None;
            }
            n
        }
        None => *here.first()?,
    };
    if let Some(o) = owner.filter(|o| o.0 == space) {
        return Some((space, o.1));
    }
    let pos = match lead {
        Some((dest, ahead)) => {
            let d = d2(first, dest).sqrt();
            let k = if d > 0.0 { ahead.min(d) / d } else { 0.0 };
            [first[0] + (dest[0] - first[0]) * k, first[1] + (dest[1] - first[1]) * k, first[2] + (dest[2] - first[2]) * k]
        }
        None => [first[0] + 60.0, first[1], first[2]],
    };
    Some((space, pos))
}

/// (mq-run round 123) Whether a playing scene's cast is left to its scene by `place_followers` (SK_FOLLOW_SCENE_CAST=0: off).
pub fn follow_skips_scene_cast() -> bool {
    std::env::var("SK_FOLLOW_SCENE_CAST").map_or(true, |v| v != "0")
}

/// Places the story's followers (`ForceGreets::followers`' (NPC, package)) with the party on the server's model (`follow_party`), but
/// not one on a scene's walk away from the sim (the walk puts it at its destination on arrival, scenes.rs `Away`). `owners`: each
/// NPC's owner's reported (space, pose). `escorting`: the actors the server walks on their alias Escort (simhost `escort_walkers`,
/// mq-run round 151): that walk places them, not this rule. Returns the log lines.
pub fn place_followers(st: &mut crate::story::Story, greets: &mut ForceGreets, followers: &[(u32, u32)], owners: &BTreeMap<u32, (u32, [f32; 3])>, party: &[(u32, [f32; 3])], escorting: &BTreeSet<u32>) -> Vec<String> {
    // (mq-run round 169) the one held set (simhost `held_by_scenes`; the region's sim-run scene packages come in `escorting`)
    let walking = crate::simhost::held_by_scenes(None, st);
    // (mq-run round 123) an actor a playing scene names runs the scene's packages, not its alias's Follow (the engine's scene package
    // outranks the alias stack): leg 9's Esbern, put with the party in Tamriel while MQ202's search scene 00031900 still had him at his
    // trunks in the Ratway Warrens, so each SitTarget walk was measured from Riverwood (the scene took 477 s and ended with his MoveTo
    // back to the Warrens, his follow window MQ203 10..20 then past). SK_FOLLOW_SCENE_CAST=0: followed whatever plays.
    let cast: BTreeSet<u32> = if follow_skips_scene_cast() { st.scene_cast().into_iter().map(|c| c.2).collect() } else { BTreeSet::new() };
    let (model, _, _) = st.parts();
    let mut log = Vec::new();
    for &(npc, pkg) in followers {
        if walking.contains(&npc) || cast.contains(&npc) || escorting.contains(&npc) {
            continue;
        }
        let escort = greets.escort_lead(pkg);
        let lead = escort.and_then(|(dest, ahead)| model.ref_place(dest).map(|(_, at)| (at, ahead)));
        if let Some((space, pos)) = follow_party(model.ref_place(npc), owners.get(&npc).copied(), party, lead) {
            // (r757, SK_ESCORT_LEAF) an escort is not taken through a load door by this rule: the engine's escorter does not follow the
            // player into another cell (no player within its radius: its template's Travel takes it on to the Destination), and a region
            // runs it once the party is near it again. Leg 01: the lead toward Riverwood's marker, a Tamriel point, measured in Alvor's
            // house put Hadvar outside the house's floor, where the house's region then held him over the void (r534)
            if escort.is_some() && crate::interiors::escort_leaf_on() && model.ref_place(npc).is_some_and(|(s, _)| s != space) {
                continue;
            }
            if model.place_in(npc, space, pos) {
                log.push(format!("story: {npc:08X} follows the party on {pkg:08X}: placed in {space:08X} at ({:.0}, {:.0}, {:.0})", pos[0], pos[1], pos[2]));
            }
        }
    }
    log
}

#[cfg(test)]
mod follow_party_tests {
    use super::follow_party;

    #[test]
    fn a_follower_goes_where_most_of_the_party_is() {
        let inn = 0x133C6;
        let party = [(inn, [-500.0, 0.0, 0.0]), (inn, [-400.0, 0.0, 0.0]), (0x3C, [23000.0, -44000.0, 0.0])];
        let warrens = Some((0x3B696, [0.0, 0.0, 0.0]));
        // the model has Esbern in the Ratway Warrens; the party is in the inn: he is put beside the first player there
        assert_eq!(follow_party(warrens, None, &party, None), Some((inn, [-440.0, 0.0, 0.0])));
        // his owner's pose in that space is where he stands
        assert_eq!(follow_party(warrens, Some((inn, [-900.0, 90.0, 0.0])), &party, None), Some((inn, [-900.0, 90.0, 0.0])));
        // an owner's pose elsewhere is not taken
        assert_eq!(follow_party(warrens, Some((0x3C, [1.0, 2.0, 3.0])), &party, None), Some((inn, [-440.0, 0.0, 0.0])));
        // already in the party's space near a player: nothing to move
        assert_eq!(follow_party(Some((inn, [-300.0, 0.0, 0.0])), None, &party, None), None);
        assert_eq!(follow_party(warrens, None, &[], None), None);
    }

    /// mq-run round 27, leg 1 (MQ102A 40): Hadvar's place stayed at the cave mouth while the party walked to Riverwood's edge in the
    /// same worldspace (only a change of space re-placed him). A follower in the party's space but far from every player is stale:
    /// it is put beside the nearest player. Fails on the old rule (None for any follower already in the party's space).
    #[test]
    fn a_follower_left_behind_in_the_partys_own_space_is_put_beside_the_nearest_player() {
        let tamriel = 0x3C;
        let party = [(tamriel, [20500.0, -45200.0, -80.0]), (tamriel, [20700.0, -45300.0, -80.0])];
        let cave_mouth = Some((tamriel, [13605.0, -53666.0, 968.0]));
        assert_eq!(follow_party(cave_mouth, None, &party, None), Some((tamriel, [20560.0, -45200.0, -80.0])));
        // its owner's pose in the space is taken when there is one
        assert_eq!(follow_party(cave_mouth, Some((tamriel, [20600.0, -45100.0, -80.0])), &party, None), Some((tamriel, [20600.0, -45100.0, -80.0])));
        // an escort (Hadvar's MQ102HadvarEscortPlayerToRiverwood: Riverwood's marker, 600) leads: 600 ahead toward the marker
        let marker = [21100.0, -45200.0, -80.0];
        assert_eq!(follow_party(cave_mouth, None, &party, Some((marker, 600.0))), Some((tamriel, [21100.0, -45200.0, -80.0])));
        let far = [30500.0, -45200.0, -80.0];
        assert_eq!(follow_party(cave_mouth, None, &party, Some((far, 600.0))), Some((tamriel, [21100.0, -45200.0, -80.0])));
        // within its lead of a player: where it is
        assert_eq!(follow_party(Some((tamriel, [21050.0, -45200.0, -80.0])), None, &party, Some((far, 600.0))), None);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const FG: &str = "\
P 0009C220 ForceGreetFromSitting type=19 flags=1000 template=00000000 sched=-1,-1,0,-1,-1,0 loc=2,0,500 target=2,0,0 loc2=0,14,5000 target2=0,14,0 iflags=24
T 0009C220 0 -1 Stacked 3 0
T 0009C220 1 0 Sequence 1 0
TC 0009C220 1 086808050000803f2d00000011000000000000000000000000000000ffffffff
TC 0009C220 1 006808050000803f450100003e00000000000000060000000000000011000000
TC 0009C220 1 00680805000000006601000000000000000000000000000000000000ffffffff
T 0009C220 2 1 Procedure ForceGreet 1 p=07,16,16
T 0009C220 3 0 Sequence 1 0
TC 0009C220 3 0068080500000000640200004d000000000000000000000000000000ffffffff
TC 0009C220 3 006808050000803f450100003e00000000000000060000000000000011000000
TC 0009C220 3 00680805000000006601000000000000000000000000000000000000ffffffff
T 0009C220 4 3 Procedure ForceGreet 1 p=07,16,16
T 0009C220 5 0 Procedure Sit 0 p=50
";

    #[test]
    fn the_from_sitting_tree_keeps_every_nodes_conditions_and_its_seat() {
        let t = Tree::parse(0x9C220, FG).expect("parses");
        assert_eq!(t.nodes.len(), 6);
        assert_eq!(t.nodes[1].conds.len(), 3, "the branch's own conditions (sk-sim's tree drops them)");
        assert_eq!(t.nodes[1].conds[0].func, 45);
        assert_eq!(t.nodes[1].conds[1].func, 325);
        assert_eq!(t.nodes[1].conds[2].func, 358);
        assert!(t.has_proc("ForceGreet"));
        assert_eq!(t.sit_input(), Some(0x50));
    }

    /// (mq-run round 203) every condition check here (pass, player_travel, patrol, orbit, followers, picks) runs a package in the quest
    /// `quests` names for it; none with SK_SCENE_QUEST_CONDS off or for a package no quest names.
    #[test]
    fn the_condition_checks_run_a_package_in_its_quest() {
        let mut g = ForceGreets::new(None);
        g.quests.insert(0x0002_8DB3, 0x0004_5923);
        let mut m = crate::papyrus::model::Model::default();
        m.scene_quest_conds = true;
        assert_eq!(g.quest_of(&ModelEnv::new(&mut m), 0x0002_8DB3), 0x0004_5923);
        assert_eq!(g.quest_of(&ModelEnv::new(&mut m), 0x0002_8DB7), 0);
        m.scene_quest_conds = false;
        assert_eq!(g.quest_of(&ModelEnv::new(&mut m), 0x0002_8DB3), 0);
    }

    /// (mq-run round 294, leg 13 MQ302 120) Ulfric 000198BA greeted #2 from MQ302CouncilForceGreet2 0004B27B; the conversation ended
    /// with nothing picked: not again at once (the completed mark holds), again once REGREET_SECS have run; a greeter that never
    /// greeted is not re-armed (main.rs then ends its scene action as before).
    #[test]
    fn a_greet_whose_conversation_ended_with_nothing_picked_greets_again_after_the_engines_wait() {
        let (npc, pkg) = (0x0001_98BA, 0x0004_B27B);
        let mut g = ForceGreets::new(None);
        let mut m = crate::papyrus::model::Model::default();
        assert!(!g.greet_again(npc), "never greeted: nothing to run again");
        g.done.insert(npc, pkg);
        g.clock = 100.0;
        assert!(g.greet_again(npc));
        let npcs = vec![(npc, vec![])];
        g.clock = 119.0;
        let p = g.pass(&mut ModelEnv::new(&mut m), &npcs, &BTreeMap::new(), &[], &BTreeSet::new(), 1);
        assert_eq!(g.done.get(&npc), Some(&pkg), "still inside the wait: {:?}", p.log);
        g.clock = 120.0;
        let p = g.pass(&mut ModelEnv::new(&mut m), &npcs, &BTreeMap::new(), &[], &BTreeSet::new(), 2);
        assert!(!g.done.contains_key(&npc), "the wait is over: it may greet again");
        assert!(p.log.iter().any(|l| l.contains("may greet again")), "{:?}", p.log);
        assert_eq!(REGREET_SECS, 20.0);
    }

    /// (mq-run round 301, batch-1203-1207's sequence) the greet's conversation opened, its menu closed by the engine 0.45 s later
    /// (`byewhy engine`): the greet runs again at the next pass, not after REGREET_SECS; bounded (the fourth in a minute waits); a
    /// goodbye waits as before; a lost NPC waits until a game reports it.
    #[test]
    fn an_engine_close_greets_again_at_once_a_goodbye_waits_a_lost_npc_when_back() {
        use crate::talk::ByeWhy;
        let (npc, pkg) = (0x0001_98BA, 0x0004_B27B);
        let mut g = ForceGreets::new(None);
        let mut m = crate::papyrus::model::Model::default();
        let npcs = vec![(npc, vec![])];
        assert_eq!(g.greet_again_for(npc, Some(ByeWhy::Engine)), None, "never greeted");
        g.clock = 100.0;
        g.done.insert(npc, pkg);
        assert_eq!(g.greet_again_for(npc, Some(ByeWhy::Engine)), Some(0.0));
        let p = g.pass(&mut ModelEnv::new(&mut m), &npcs, &BTreeMap::new(), &[], &BTreeSet::new(), 1);
        assert!(!g.done.contains_key(&npc), "at once: {:?}", p.log);
        for k in 2..=3 {
            g.done.insert(npc, pkg);
            g.clock += 1.0;
            assert_eq!(g.greet_again_for(npc, Some(ByeWhy::Engine)), Some(0.0), "engine close {k}");
            g.pass(&mut ModelEnv::new(&mut m), &npcs, &BTreeMap::new(), &[], &BTreeSet::new(), k as u64);
        }
        g.done.insert(npc, pkg);
        assert_eq!(g.greet_again_for(npc, Some(ByeWhy::Engine)), Some(REGREET_SECS), "the fourth in a minute waits");
        g.retry.clear();
        g.clock += AT_ONCE_WINDOW + 1.0;
        assert_eq!(g.greet_again_for(npc, Some(ByeWhy::Engine)), Some(0.0), "a minute later: at once again");
        g.retry.clear();
        assert_eq!(g.greet_again_for(npc, Some(ByeWhy::Goodbye)), Some(REGREET_SECS));
        assert_eq!(g.greet_again_for(npc, None), Some(REGREET_SECS));
        g.retry.clear();
        assert_eq!(g.greet_again_for(npc, Some(ByeWhy::Lost)), Some(0.0));
        g.pass(&mut ModelEnv::new(&mut m), &npcs, &BTreeMap::new(), &[], &BTreeSet::new(), 9);
        assert!(g.done.contains_key(&npc), "not reported by any game: waits");
        let reported = BTreeMap::from([(npc, [0.0f32; 3])]);
        let p = g.pass(&mut ModelEnv::new(&mut m), &npcs, &reported, &[], &BTreeSet::new(), 10);
        assert!(!g.done.contains_key(&npc), "{:?}", p.log);
        assert!(p.log.iter().any(|l| l.contains("lost it")), "{:?}", p.log);
    }

    /// (mq-run round 294) the scene's ForceGreet action waits on `greet_ends`: on, only a conversation that ended with a line picked
    /// (`conversation_ended`) moves it on, not the greeter's own greeting line; off, any line or conversation end (rounds 196/203).
    #[test]
    fn the_scene_greet_action_moves_on_only_with_a_picked_conversation() {
        let npc = 0x0001_98BA;
        let mut m = crate::papyrus::model::Model::default();
        m.greet_silent_end = true;
        *m.line_ends.entry(npc).or_default() += 1; // the greeting line ended (the menu opened)
        assert_eq!(m.greet_ends(npc), 0, "on: the greeting line alone does not finish it");
        m.conversation_ended(npc); // a pick, then the end
        assert_eq!(m.greet_ends(npc), 1);
        m.greet_silent_end = false;
        assert_eq!(m.greet_ends(npc), 2, "off: line and conversation ends, as before");
    }

    /// (mq-run round 361) Leg 07's numbers: Delphine at the Sleeping Giant's door outside, a player in the inn's room.
    #[test]
    fn round361_a_greeters_walk_to_a_player_indoors_goes_through_the_load_door() {
        let mut m = crate::papyrus::model::Model::default();
        const INN: u32 = 0x133C6;
        m.doors = std::rc::Rc::new(vec![(0x3C, [23320.0, -44530.0, -8.0], INN, [-64.0, -560.0, 0.0]), (INN, [-64.0, -560.0, 0.0], 0x3C, [23320.0, -44530.0, -8.0])]);
        let delphine = (0x3C, [23182.0, -44409.0, -8.0]);
        let freya = (INN, [205.0, 972.0, -256.0]);
        let d = greet_walk_len(&m, delphine, freya);
        assert!(d < 2000.0, "the walk is to the door and through the inn, not the two spaces' coordinates subtracted: {d}");
        assert!(d > 183.0, "at least the way to the door: {d}");
        let secs = (d - 300.0).max(0.0) / crate::papyrus::scenes::WALK;
        assert!(secs < 30.0, "the greet is seconds away, not 632 s: {secs}");
        // one space: the flat distance, as before
        assert_eq!(greet_walk_len(&m, (INN, [0.0, 0.0, 0.0]), (INN, [30.0, 40.0, 500.0])), 50.0);
        // no door between them: the flat number stays (nothing better is known)
        assert_eq!(greet_walk_len(&m, (0x1605E, [0.0, 0.0, 0.0]), (INN, [3.0, 4.0, 0.0])), 5.0);
    }

    /// (r738) `greet_reports`: a report is the place only of an NPC no part of the server holds, reported in the space the server has it
    /// in (or one the server has no place for); the rest carry the server's own place, so the keys stay every owner's NPC
    /// (tests/forcegreet.rs r738_*: the council). (r760: the off case, every report as before, went with SK_GREET_SERVER_PLACE's off path.)
    #[test]
    fn r738_greet_reports_keep_a_game_run_npcs_report_in_the_servers_space_only() {
        let (hh, palace) = (0x0008_7764, 0x0001_677C);
        let ours = [9.0, 9.0, 9.0];
        let owners = [(1, palace, [1.0, 0.0, 0.0]), (2, hh, [2.0, 0.0, 0.0]), (3, hh, [3.0, 0.0, 0.0]), (4, 0, [4.0, 0.0, 0.0]), (5, palace, [5.0, 0.0, 0.0]), (6, 0, [6.0, 0.0, 0.0])];
        let held = |f: u32| f == 3;
        let server = |f: u32| (f <= 4).then_some((hh, ours));
        let on = greet_reports(owners, held, server);
        // 1 another space, 3 held, 4 space 0: the server's place; 2 counts; 5 has no server place: its report; 6 neither: out
        assert_eq!(on, BTreeMap::from([(1, ours), (2, [2.0, 0.0, 0.0]), (3, ours), (4, ours), (5, [5.0, 0.0, 0.0])]));
    }

    /// (r792) `base_greeter_forms`: the reported NPCs as round 189 read them (an empty `server_run`: the same list), and with
    /// SK_CROSS_WORLD_NPCS the server-run cross-world NPCs too, each once, in form order, none the story's stacks hold.
    #[test]
    fn r792_the_forced_greets_read_the_server_run_cross_world_npcs_too() {
        let have: BTreeSet<u32> = [0x30].into_iter().collect();
        assert_eq!(base_greeter_forms([0x20, 0x10, 0x30], Vec::new(), &have), vec![0x10, 0x20], "round 189's list: the reported, none held");
        assert_eq!(base_greeter_forms([0x20, 0x10], vec![0xDC9E4, 0x10, 0x30], &have), vec![0x10, 0x20, 0xDC9E4], "and the server-run guard, once each");
        assert_eq!(base_greeter_forms(std::iter::empty(), vec![0xDC9E4], &BTreeSet::new()), vec![0xDC9E4], "the sim: no game reports him");
    }

    #[test]
    fn inputs_read_as_the_export_writes_them() {
        assert_eq!(input_value("SingleRef", "tgt=0,9C21F,0"), PackageValue::Ref(0x9C21F));
        assert_eq!(input_value("SingleRef", "tgt=0,14,0"), PackageValue::Ref(0x14));
        assert_eq!(input_value("SingleRef", "tgt=2,0,0"), PackageValue::Other);
        assert_eq!(input_value("Bool", "b1"), PackageValue::Bool(true));
        assert_eq!(input_value("Bool", "b0"), PackageValue::Bool(false));
        assert_eq!(input_value("Float", "f50"), PackageValue::Float(50.0));
        assert_eq!(input_location("Location", "loc=0,9C21F,1800"), Some((0x9C21F, 1800.0)));
        assert_eq!(input_location("Location", "loc=2,0,500"), None);
    }
}
