//! The story's trigger volumes across the whole world (the server is the bottled game: a quest's trigger box fires on the
//! server, from where the players stand, not in some game that reports a stage). The sim's region (simhost.rs, zones.rs) runs the
//! engine's trap listener for its own volumes; everywhere else the server has each player's pose stream, so this module tests each
//! pose against the placed volumes the story listens to (`Story::trigger_volumes`: a reference with a box or sphere primitive and a
//! script) with the same overlap rule (zones.rs `overlaps`: the player's character controller against the primitive's phantom,
//! docs/re/AI.md section 18), and reports the crossings for the scripts' `OnTriggerEnter` / `OnTriggerLeave` (host.rs `trigger`).
//!
//! The engine's bookkeeping, per trigger (zones.rs `update`): a body newly overlapping is added and an enter reported; one no longer
//! overlapping is dropped and a leave reported; a disabled trigger is skipped whole and forgets who was inside (its enters are reported
//! again once enabled). Every player's body is `Game.GetPlayer()` to the scripts (the story's player is the party), so a second player
//! walking into a box the first is in reports a second enter, as a second actor would in the engine; the scripts' own doOnce /
//! prerequisite properties decide what that means. `GetTriggerObjectCount` is the players inside.
//!
//! The NPCs the server itself moves (its inn sim, the streamed exteriors' regions, its fights) are bodies too (round 14, `npc_pose`):
//! each is tested where the server has it, every story tick it moved, and its crossings reach the scripts with the NPC as the action
//! reference, as the engine's trap listener does for any actor. That is what sets the stages a specific NPC's walk sets
//! (defaultSetStageTRIGSpecificActor: MQ101's cart horses, MQ104 70 the dragon landing in 000ABD26). `GetTriggerObjectCount` is the
//! bodies inside, players and those NPCs.
//!
//! (r683, `bodies`, `SK_TRIG_GAME_RUN_NPCS`) The NPCs a game runs are bodies too, where the server has them: their owner's latest
//! report (main.rs `npc_owners`: one owner per NPC, ownership.rs `decide`; another game's report of the same NPC is dropped while the
//! owner reports and is healthy). Round 45 tested only the story's alias actors with packages there; a box whose script waits for a
//! named NPC the story holds in no packaged alias, or counts any body, missed every other game-run NPC. The engine's rule is kept: a
//! crossing is reported each time the body's place crosses the volume, no debounce. Still not tested (the shrinking list,
//! out/reports/r683/NOTES.md): a created actor (an 0xFF id: the scripts see no base for it), and a report beyond its player's loaded
//! grid (space 0: the place is unknown).
//!
//! Not ported (as zones.rs): OnTrigger while inside, items in a volume, the activator trigger's conditions. A player's pose is tested
//! as it arrives (18 Hz), not once per physics step. The volumes are indexed on a 2048-unit grid per space (a pose tests the few
//! near it, not every volume of its worldspace).

use sk_sim::zones::{overlaps, Controller, Volume};
use sk_sim::Vec3;
use std::collections::{BTreeMap, BTreeSet};

/// One volume: its reference, the box's centre (the reference's position) and its shape.
#[derive(Clone, Debug)]
pub struct Vol {
    pub form: u32,
    pub centre: Vec3,
    pub vol: Volume,
    /// the farthest a point of the volume is from its centre (a cheap test before `overlaps`)
    reach: f32,
}

/// A crossing to report: the volume, enter or leave, and the players inside after it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Crossing {
    pub volume: u32,
    pub enter: bool,
    pub count: u32,
}

/// The grid the volumes are indexed on (units), and the most cells one volume is entered in (a bigger one is tested from anywhere in
/// its space).
const CELL: f32 = 2048.0;
const MAX_CELLS: i64 = 256;
/// How far a body's feet may be outside a volume's reach and still touch it (the character controller, generously).
const SLACK: f32 = 200.0;
/// An NPC body's key: apart from the players' ids.
const NPC_KEY: u64 = 1 << 32;
/// (r955, racks.rs) An item's key in a rack's box: apart from both.
const ITEM_KEY: u64 = 2 << 32;

/// SkyrimVR.esm's playroom worldspace (050008B8): the VR main-menu room every player stands in before their save loads. It is each
/// player's own, never the shared story's: its trigger volumes (VRPlayroomOnEnterCell starts VRPlayroomQuest) and its locations are
/// not the server's. mq-run round 20: with reference scripts initialised on the server (OnInit) and the Start Up stages known, the
/// first player's playroom trigger set VRPlayroomQuest 0 on the server, every game was told it, and Bjorn's and Freya's games never
/// left the main menu (batch-1123-0258 and -0305: LAUNCH FAILED twice; 2857ff1e launched the same checkpoint at once).
pub const VR_PLAYROOM: u32 = 0x0500_08B8;

/// (mq-run round 402, `SK_TRIGGER_ENABLE_FACTS`, default on; `=0` is the off-switch for an A/B) What a placed trigger's script switches
/// is the server's own fact. The server already ran every scripted box from the players' poses (above), but told the result as a
/// one-shot `ObjectReference.Enable` / `Disable` command; the state pipeline's `enable` fact was the first game's report of the flip
/// (cause `s`, a witness), and a game whose own engine fired a box for its own player that the server did not fire decided the
/// reference for every screen (docs/design/state-pipeline.md, the audit's "`enable` by a script or a trigger"). Helgen's attack is the
/// case: 22 boxes of dunCGEnableDisableScript enable and disable 16 enable parents, the rubble and invisible walls under them.
pub fn enable_facts_on() -> bool {
    on_from(std::env::var("SK_TRIGGER_ENABLE_FACTS").ok().as_deref())
}

/// The switch's value: anything but "0" is on.
pub fn on_from(v: Option<&str>) -> bool {
    v != Some("0")
}

/// The kinds of reference whose enable state only a script changes (markers and statics, movable statics, activators, doors,
/// furniture, sounds, decals, hazards): the ones `ledger_switches` makes the server's. Left out on purpose: actors (an NPC's presence is
/// the story actors' and the fights' to decide) and everything a player's own act or a game's engine takes out of the world (loose
/// items, books, keys, ingredients, harvested flora, a carried light): a game's report that one is gone must not be refused and the
/// thing put back (a duplicate). Those still switch with their enable parent in every game, by the engine's own rule.
pub const SWITCHED_KINDS: [&str; 8] = ["STAT", "MSTT", "ACTI", "DOOR", "FURN", "SOUN", "TXST", "HAZD"];

pub fn switched_kind(st: &crate::story::Story, r: u32) -> bool {
    st.placed_ref(r).is_some() && st.base_type(r).is_some_and(|t| SWITCHED_KINDS.contains(&t) || (t == "LIGH" && fixed_lights_on() && st.light_fixed(r))
        // (r1019) a tree: a harvest takes its fruit, never the tree, so only a script or its enable parent switches it
        || (t == "TREE" && crate::enablefacts::on()))
}

/// (r664, `SK_FIXED_LIGHTS_SWITCHED`, default on; `=0` restores the kinds above alone) A placed light no player can carry (LIGH DATA
/// flags without 0x2, world.txt LG lines) is world furniture only a script switches, as a marker is: its `enable` is the server's
/// scripts' fact. batch-1212-0449 stall-mq105ustengrav-sprint-gates (build 421): dunUstenPuzTrigSCRIPT enables its stone's light
/// (000717CD/CF/D0, base 000717CE, flags 129) as a body enters and disables it as the last leaves. The server ran the box, but a light
/// was not a switched kind, so its call was a one-shot command; a game's own report of the light (cause `s`) was refused by the
/// `world_strict` rule, which seeded the placed state (disabled) as the server's value (`#0 a seq 237`), and every later report was
/// refused against that seed: the games were put back to "off" while the server's own script had it on; #1 was wrong 82.70 s.
/// A carried light (a torch) and a light with no record line stay out: a player takes one out of the world, and that report must not
/// be refused.
pub fn fixed_lights_on() -> bool {
    on_from(std::env::var("SK_FIXED_LIGHTS_SWITCHED").ok().as_deref())
}

/// The rule, for any box and any script (nothing here names a form): each `Enable` / `Disable` (and the NoWait kinds) among `calls` on
/// a placed reference of a script-switched kind (`SWITCHED_KINDS`) is ledgered as the server's `enable` fact (`Pipe::set_vm_enable`) when
/// - `trigger`: the calls are a trigger crossing's outcome (main.rs `story_crossings_by`: the box's own script, and whatever a stage it
///   set ran). Its whole enable-parent subtree is ledgered with it, each child as the server's model has it after the call
///   (`Story::enable_tree`: the engine switches them with the parent, and the rows of tools/linux/barriers.json are those children); or
/// - the reference is VM-switched already (`Pipe::vm_switches`): any later script of the server's on it (a stage fragment's Disable of
///   a marker a box enabled) moves the fact too, so the ledger never keeps a value the server's scripts have left.
/// A reference no box has switched is left to the old path (the command, a game's witness). Returns the sets for every game and one
/// line per reference whose fact changed (its children counted, not listed).
pub fn ledger_switches(pipe: &mut crate::statepipe::Pipe, st: &crate::story::Story, calls: &[crate::story::Call], now: f64, trigger: bool) -> (Vec<crate::statepipe::Out>, Vec<String>) {
    let (mut outs, mut lines) = (Vec::new(), Vec::new());
    if !enable_facts_on() {
        return (outs, lines);
    }
    for c in calls.iter().filter(|c| c.alias < 0 && c.target != 0 && c.target < 0xFF00_0000) {
        let on = match c.native.to_ascii_lowercase().as_str() {
            "objectreference.enable" | "objectreference.enablenowait" => true,
            "objectreference.disable" | "objectreference.disablenowait" => false,
            _ => continue,
        };
        let r = c.target;
        if !(trigger || pipe.vm_switches(r)) || !switched_kind(st, r) {
            continue;
        }
        let (cell, space) = st.place_of(r);
        let (o, line) = pipe.set_vm_enable(r, on as i32, now, cell, space);
        let mut kids = 0;
        outs.extend(o);
        for k in st.enable_tree(r).into_iter().filter(|&k| switched_kind(st, k)) {
            let (cell, space) = st.place_of(k);
            let (o, l) = pipe.set_vm_enable(k, st.ref_enabled(k) as i32, now, cell, space);
            kids += !l.is_empty() as usize;
            outs.extend(o);
        }
        if !line.is_empty() || kids > 0 {
            let why = if trigger { "a trigger's script on the server" } else { "a script of the server's on a trigger-switched reference" };
            lines.push(format!("{why} {} {r:08X}{}: the server's own enable fact, every game told (SK_TRIGGER_ENABLE_FACTS=0: a game's report)", if on { "enables" } else { "disables" }, if kids > 0 { format!(" and {kids} of its enable children") } else { String::new() }));
        }
    }
    (outs, lines)
}

/// (r747) Why a volume the server runs is, or is not, the server's ALONE: a volume that is has its OnTriggerEnter / OnTriggerLeave run on
/// the server only, and every game's own engine copy of it is told not to fire (the `hold` list below, sent to each game at its join;
/// client ServerTriggers, r747, productionized by r760; sk/net/StatePipe.h `DropOwnTrigger`). batch-1214-0224 stall-mq204-81-activate: 000B39C6
/// (defaultSetStageTrigSCRIPT, disableWhenDone) fired in Freya's and Bjorn's own engines at their entries, disabled itself there and set
/// MQ204 82 (refused, put back), while the server's party gate held its own copy 11.2 s for the whole party: two screens wrong 13.8 s and
/// 9.2 s (r744 NOTES cause B). The class: a box whose script changes the story's ledgered state (a stage, an enable fact: what the server
/// tells every game from its own run, `ledger_switches` and the stage it sets) is the server's alone. The rest stays each game's for now,
/// each reason counted at the server's start (the shrinking list):
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum Hold {
    /// the server's alone: its OnTriggerEnter / OnTriggerLeave sets a stage or switches an enable state, and no reason below holds
    Server,
    /// a script the server cannot load (no pex): the server's run of it does nothing, so each game's engine keeps it
    Unloaded,
    /// a trap's trigger, hit volume or trap (a script extending TrapTriggerBase, TrapHitBase or TrapBase): the traps class's (docs/design/
    /// traps.md: each game blocks the trigger's activation and reports the springing; a player's damage is their own game's)
    Trap,
    /// a script with an OnTrigger event (each 0.5 s while a body is inside): the server does not port OnTrigger (docs/re/AI.md 18), and a
    /// game running OnTrigger without the enter that sets its state up would split one script between the server and the game
    OnTrigger,
    /// its OnTriggerEnter / OnTriggerLeave calls Activate: the server's activate walk (host.rs `activate_ref`) does not carry an actor
    /// child's engine activation (an ambush's draugr, defaultActivateSelf) to the games
    Activates,
    /// it sets no stage and switches no enable state (camera FX, music, a comment, a book shelf): a presentation box, each game's own
    NoState,
}

impl Hold {
    pub fn name(self) -> &'static str {
        match self {
            Hold::Server => "the server's",
            Hold::Unloaded => "no script loaded",
            Hold::Trap => "traps",
            Hold::OnTrigger => "OnTrigger",
            Hold::Activates => "Activate",
            Hold::NoState => "no stage or enable state",
        }
    }
}

/// (r747) The volumes the server runs alone, ascending, and how many of the rest each reason keeps the games' (`Hold::name`).
pub fn server_alone(forms: &[u32], mut class: impl FnMut(u32) -> Hold) -> (Vec<u32>, BTreeMap<&'static str, usize>) {
    let (mut alone, mut kept) = (Vec::new(), BTreeMap::new());
    let mut sorted = forms.to_vec();
    sorted.sort_unstable();
    sorted.dedup();
    for f in sorted {
        match class(f) {
            Hold::Server => alone.push(f),
            h => *kept.entry(h.name()).or_insert(0) += 1,
        }
    }
    (alone, kept)
}

/// (r747) The `hold` message (sk/net/StatePipe.h `ParseTrigHold`): namespace and name, and the forms per part.
pub const HOLD_NS: &str = "shieldkin.trig";
pub const HOLD_NAME: &str = "hold";
pub const HOLD_PART: usize = 400;

/// (r747) The `hold` payloads for a game's join: `<p|pn> <part>/<parts> <form> ..`, `HOLD_PART` forms each (`pn`: the server tests the
/// placed NPCs too, main.rs `tick_npc_triggers` with `SK_TRIG_GAME_RUN_NPCS`). An empty list is one empty part (the game then holds
/// nothing: every box stays its engine's).
pub fn hold_payloads(npcs: bool, forms: &[u32]) -> Vec<String> {
    let who = if npcs { "pn" } else { "p" };
    let chunks: Vec<&[u32]> = if forms.is_empty() { vec![&[][..]] } else { forms.chunks(HOLD_PART).collect() };
    let n = chunks.len();
    chunks
        .iter()
        .enumerate()
        .map(|(i, c)| {
            let mut s = format!("{who} {}/{n}", i + 1);
            for f in c.iter() {
                s.push_str(&format!(" {f:08X}"));
            }
            s
        })
        .collect()
}

#[derive(Default)]
pub struct Triggers {
    vols: Vec<Vol>,
    by_space: BTreeMap<u32, Vec<usize>>,
    /// (space, grid x, grid y) -> the volumes reaching into that cell
    grid: BTreeMap<(u32, i32, i32), Vec<usize>>,
    /// space -> the volumes too big for the grid
    big: BTreeMap<u32, Vec<usize>>,
    /// body (a player's id; NPC_KEY | an NPC's form) -> the volumes it is inside
    inside: BTreeMap<u64, BTreeSet<u32>>,
    /// an NPC body -> where it was last tested (space, feet): one that has not moved is not tested again
    npc_at: BTreeMap<u32, (u32, [f32; 3])>,
    /// (r768, `npc_pose_loaded`) an NPC body out of every loaded cell -> the volumes it stood in there and was not counted in, said once
    unloaded: BTreeMap<u32, BTreeSet<u32>>,
    body: Option<Controller>,
    /// (r981, `Story::shared_boxes`) the boxes a player's leave of is told only when it leaves no other player inside: the scripts' player is
    /// the party, and it is still in the square (Helgen's dragon stops its attack when the last is out, not the first)
    pub last_leave: BTreeSet<u32>,
}

fn cell_of(x: f32) -> i32 {
    (x / CELL).floor() as i32
}

impl Triggers {
    /// From `Story::trigger_volumes` (form, space, position, rotation, (half extents, sphere)).
    pub fn new(list: &[(u32, u32, [f32; 3], [f32; 3], ([f32; 3], bool))]) -> Triggers {
        let mut t = Triggers { body: Some(Controller::human(true)), ..Default::default() };
        for &(form, space, pos, rot, (half, sphere)) in list {
            if space == VR_PLAYROOM {
                continue; // (each player's own main-menu room: not the story's)
            }
            if half.iter().any(|h| !h.is_finite() || *h <= 0.0) || pos.iter().any(|p| !p.is_finite()) {
                continue;
            }
            let reach = if sphere { half[0] } else { (half[0] * half[0] + half[1] * half[1] + half[2] * half[2]).sqrt() };
            let vol = Volume { half: Vec3::new(half[0], half[1], half[2]), rot: Vec3::new(rot[0], rot[1], rot[2]), sphere, items: false };
            let i = t.vols.len();
            t.vols.push(Vol { form, centre: Vec3::new(pos[0], pos[1], pos[2]), vol, reach });
            t.by_space.entry(space).or_default().push(i);
            let r = reach + SLACK;
            let (x0, x1, y0, y1) = (cell_of(pos[0] - r), cell_of(pos[0] + r), cell_of(pos[1] - r), cell_of(pos[1] + r));
            if (x1 as i64 - x0 as i64 + 1) * (y1 as i64 - y0 as i64 + 1) > MAX_CELLS {
                t.big.entry(space).or_default().push(i);
                continue;
            }
            for gx in x0..=x1 {
                for gy in y0..=y1 {
                    t.grid.entry((space, gx, gy)).or_default().push(i);
                }
            }
        }
        t
    }

    /// (round 445, partygate.rs `Place`) A volume's space, centre and reach, for the party gate's notice.
    pub fn place(&self, volume: u32) -> Option<crate::partygate::Place> {
        let i = self.vols.iter().position(|v| v.form == volume)?;
        let space = self.by_space.iter().find(|(_, ix)| ix.contains(&i)).map(|(&s, _)| s)?;
        let v = &self.vols[i];
        let shape = crate::partygate::Shape { half: [v.vol.half.x, v.vol.half.y, v.vol.half.z], rot: [v.vol.rot.x, v.vol.rot.y, v.vol.rot.z], sphere: v.vol.sphere };
        Some(crate::partygate::Place { space, centre: [v.centre.x, v.centre.y, v.centre.z], reach: v.reach, shape: Some(shape) })
    }

    pub fn len(&self) -> usize {
        self.vols.len()
    }

    /// (r747) The volumes this server runs (the playroom's and the degenerate ones left out), ascending.
    pub fn forms(&self) -> Vec<u32> {
        let mut v: Vec<u32> = self.vols.iter().map(|v| v.form).collect();
        v.sort_unstable();
        v.dedup();
        v
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    fn count(&self, volume: u32) -> u32 {
        self.inside.values().filter(|s| s.contains(&volume)).count() as u32
    }

    /// (mq-run round 413, partygate.rs) The players inside `volume` now, ascending (not the NPCs the server moves).
    pub fn players_inside(&self, volume: u32) -> Vec<u32> {
        self.inside.iter().filter(|(k, s)| **k < NPC_KEY && s.contains(&volume)).map(|(k, _)| *k as u32).collect()
    }

    /// The volumes a body at `feet` in `space` is inside.
    fn inside_at(&self, space: u32, feet: Vec3, enabled: &impl Fn(u32) -> bool) -> BTreeSet<u32> {
        let body = self.body.unwrap_or_else(|| Controller::human(true));
        let near = self.grid.get(&(space, cell_of(feet.x), cell_of(feet.y))).into_iter().flatten();
        near.chain(self.big.get(&space).into_iter().flatten())
            .map(|&i| &self.vols[i])
            .filter(|v| {
                let d = feet.sub(v.centre);
                (d.x * d.x + d.y * d.y + d.z * d.z).sqrt() <= v.reach + SLACK && enabled(v.form) && overlaps(&v.vol, v.centre, feet, &body)
            })
            .map(|v| v.form)
            .collect()
    }

    fn cross(&mut self, key: u64, now: BTreeSet<u32>) -> Vec<Crossing> {
        let was = self.inside.get(&key).cloned().unwrap_or_default();
        let mut out = Vec::new();
        for &v in was.difference(&now) {
            self.inside.entry(key).or_default().remove(&v);
            out.push(Crossing { volume: v, enter: false, count: self.count(v) });
        }
        for &v in now.difference(&was) {
            self.inside.entry(key).or_default().insert(v);
            out.push(Crossing { volume: v, enter: true, count: self.count(v) });
        }
        out
    }

    /// A player's pose (`feet` in `space`): the crossings it makes, leaves first then enters, each in ascending volume form.
    /// `enabled` says whether the scripts left a volume enabled (a disabled one is skipped and forgets the player).
    pub fn pose(&mut self, player: u32, space: u32, feet: [f32; 3], enabled: impl Fn(u32) -> bool) -> Vec<Crossing> {
        let now = self.inside_at(space, Vec3::new(feet[0], feet[1], feet[2]), &enabled);
        let out = self.cross(player as u64, now);
        self.party_leaves(out)
    }

    /// (r981, `last_leave`) `out`, less a player's leaves of a box other players are still in.
    fn party_leaves(&self, out: Vec<Crossing>) -> Vec<Crossing> {
        out.into_iter().filter(|c| c.enter || !self.last_leave.contains(&c.volume) || self.players_inside(c.volume).is_empty()).collect()
    }

    /// A player left the game: it leaves every volume it was in.
    pub fn gone(&mut self, player: u32) -> Vec<Crossing> {
        let out = self.gone_key(player as u64);
        self.party_leaves(out)
    }

    fn gone_key(&mut self, key: u64) -> Vec<Crossing> {
        let was = self.inside.remove(&key).unwrap_or_default();
        was.into_iter().map(|v| Crossing { volume: v, enter: false, count: self.count(v) }).collect()
    }

    /// (r955, racks.rs) The items the server has laid in a rack's box.
    pub fn items(&self) -> BTreeSet<u32> {
        self.inside.iter().filter(|(k, s)| **k >= ITEM_KEY && !s.is_empty()).map(|(k, _)| (*k & 0xFFFF_FFFF) as u32).collect()
    }

    /// (r955, racks.rs) An item laid in the box of `volume` by the server's own MoveToNode (None: taken, disabled, or moved off): what it
    /// left, then what it entered. A body like any other: `count` has it, so a player's leave does not empty a box a weapon hangs in.
    pub fn item(&mut self, item: u32, volume: Option<u32>) -> Vec<Crossing> {
        let now = volume.filter(|v| self.vols.iter().any(|x| x.form == *v)).into_iter().collect();
        let out = self.cross(ITEM_KEY | item as u64, now);
        self.inside.retain(|k, s| *k < ITEM_KEY || !s.is_empty());
        out
    }

    /// An NPC the server moves, where the server has it now (`npc_pose`'s caller: every story tick). Its crossings as a player's; an
    /// NPC standing still is tested again too (a volume enabled around it: round 230).
    pub fn npc_pose(&mut self, form: u32, space: u32, feet: [f32; 3], enabled: impl Fn(u32) -> bool) -> Vec<Crossing> {
        // (mq-run round 230) an NPC standing still is tested too (`SK_TRIG_STILL_NPC`): a volume enabled with it already inside
        // reports its enter (the module's rule: a disabled trigger forgets who was inside; its enters come again once enabled).
        // Before, an NPC within 4 units of its last test was skipped, so MQ105's Greybeard box 000C438B (initially disabled) never
        // saw Borri standing on his mark 000C4383 since the outro's phase 1, and 270 never came (leg 06).
        if !trig_still_npc() {
            if let Some((s, p)) = self.npc_at.get(&form) {
                let d = [feet[0] - p[0], feet[1] - p[1], feet[2] - p[2]];
                if *s == space && d[0] * d[0] + d[1] * d[1] + d[2] * d[2] < 16.0 {
                    return Vec::new();
                }
            }
        }
        self.npc_at.insert(form, (space, feet));
        let now = self.inside_at(space, Vec3::new(feet[0], feet[1], feet[2]), &enabled);
        self.cross(NPC_KEY | form as u64, now)
    }

    /// (r768, SK_TRIG_LOADED_ONLY: the model's `trig_tests_body`) `npc_pose` for a body the server moves, only where `loaded` (some
    /// player's game has its cell attached). The engine runs a trigger only while its reference has 3D and counts a living actor only
    /// through its character controller (docs/re/AI.md 18): in a cell no game has loaded no volume fires and no actor is counted.
    /// Elsewhere nothing is tested and what it was inside is kept (the engine skips such a trigger whole: no leave either); its next test
    /// in a loaded cell crosses from there. The line names each volume it would have entered there, once per body and volume (none: no
    /// line), so a story box no game could fire is in the log.
    pub fn npc_pose_loaded(&mut self, form: u32, space: u32, feet: [f32; 3], loaded: bool, enabled: impl Fn(u32) -> bool) -> (Vec<Crossing>, Option<String>) {
        if !loaded {
            let now = self.inside_at(space, Vec3::new(feet[0], feet[1], feet[2]), &enabled);
            let was = self.inside.get(&(NPC_KEY | form as u64)).cloned().unwrap_or_default();
            let said = self.unloaded.entry(form).or_default();
            let fresh: Vec<u32> = now.difference(&was).copied().filter(|v| said.insert(*v)).collect();
            let line = (!fresh.is_empty()).then(|| {
                let vols = fresh.iter().map(|v| format!("{v:08X}")).collect::<Vec<_>>().join(", ");
                format!("story trig: {form:08X} at ({:.0}, {:.0}, {:.0}) in {space:08X} would enter {vols}, but no player's game has that cell loaded: not entered (SK_TRIG_LOADED_ONLY)", feet[0], feet[1], feet[2])
            });
            return (Vec::new(), line);
        }
        self.unloaded.remove(&form);
        (self.npc_pose(form, space, feet, enabled), None)
    }

    /// The NPCs the server drives now (`moved`, whether they moved or not): any other it was testing (released to an owner game, gone, its region
    /// unloaded) leaves the volumes it was in.
    pub fn npcs_kept(&mut self, moved: &BTreeSet<u32>) -> Vec<(u32, Crossing)> {
        let gone: Vec<u32> = self.npc_at.keys().filter(|f| !moved.contains(f)).copied().collect();
        self.unloaded.retain(|f, _| moved.contains(f));
        let mut out = Vec::new();
        for f in gone {
            self.npc_at.remove(&f);
            out.extend(self.gone_key(NPC_KEY | f as u64).into_iter().map(|c| (f, c)));
        }
        out
    }

    /// (r789, 12-17, `SK_TRIG_RECORD_INSIDE`) The volumes each NPC body is counted inside now (the scripts heard its entries), as the
    /// runtime record's lines: `trigin <form> <space> <volume>,..` (main.rs `save_runtime`, beside the scripts' variables it accounts for).
    pub fn npc_record(&self) -> Vec<String> {
        self.inside
            .iter()
            .filter(|(k, s)| **k >= NPC_KEY && **k < ITEM_KEY && !s.is_empty())
            .map(|(k, s)| {
                let form = (*k & 0xFFFF_FFFF) as u32;
                let space = self.npc_at.get(&form).map_or(0, |(sp, _)| *sp);
                let vols: Vec<String> = s.iter().map(|v| format!("{v:08X}")).collect();
                format!("{RECORD_TAG} {form:08X} {space:08X} {}", vols.join(","))
            })
            .collect()
    }

    /// (r789, 12-17, `SK_TRIG_RECORD_INSIDE`) A taken record's occupancy put back, nothing told (the record's script variables already
    /// count these bodies in): a body still in its volumes crosses nothing at its next test; one out of them leaves them (its leave
    /// told, as it would have been before the restart); one the server no longer moves leaves them through `npcs_kept`. Volumes this
    /// server does not run are dropped. Returns the bodies put back.
    pub fn restore_npcs(&mut self, rec: &[(u32, u32, BTreeSet<u32>)]) -> usize {
        let known: BTreeSet<u32> = self.vols.iter().map(|v| v.form).collect();
        let mut n = 0;
        for (form, space, vols) in rec {
            let vols: BTreeSet<u32> = vols.intersection(&known).copied().collect();
            if vols.is_empty() {
                continue;
            }
            self.inside.insert(NPC_KEY | *form as u64, vols);
            // (a body the server was testing: `npcs_kept` sees it; the place is unknown, so its next test is never skipped as "not moved")
            self.npc_at.insert(*form, (*space, [f32::NAN; 3]));
            n += 1;
        }
        n
    }
}

impl Triggers {
    /// (r796, 12-17, `SK_TRIG_RECORD_INSIDE`) A taken record with no `trigin` lines (every section start exported before r789):
    /// each NPC body it placed (`Story::record_npc_bodies`: form, space, feet) is put inside the volumes its recorded place is in,
    /// by this tracker's own test (`inside_at`, only the volumes the scripts left enabled), nothing told: the record's script
    /// variables were written with these bodies there, so a box's script that counted one has it counted already (defaultOnEnter's
    /// targetCountCurrent: section-00-mq101-485-550, Hadvar 1 of 2 in 000BA02E and his entry told again at the keep's load, 500
    /// with no player in the box). A body still in its volumes crosses nothing at its first test here; one out of them gets its
    /// leave then; one in a volume it was not recorded in gets its enter. Unlike `restore_npcs` (the writer's own bodies under
    /// test) a seeded body is not marked tested (`npc_at`): `npcs_kept` does not release it before its first test (an NPC a game
    /// runs, not yet reported after the restart, would get a leave it never made). A body already known (put back from `trigin`
    /// lines) is left as it is. Returns the bodies put in: (form, space, volumes).
    pub fn seed_npcs_at(&mut self, bodies: &[(u32, u32, [f32; 3])], enabled: impl Fn(u32) -> bool) -> Vec<(u32, u32, BTreeSet<u32>)> {
        let mut out = Vec::new();
        for &(form, space, feet) in bodies {
            let key = NPC_KEY | form as u64;
            if space == 0 || feet.iter().any(|p| !p.is_finite()) || self.inside.get(&key).is_some_and(|s| !s.is_empty()) {
                continue;
            }
            let vols = self.inside_at(space, Vec3::new(feet[0], feet[1], feet[2]), &enabled);
            if vols.is_empty() {
                continue;
            }
            self.inside.insert(key, vols.clone());
            out.push((form, space, vols));
        }
        out
    }
}

/// (r789, 12-17) The runtime record's line kind for an NPC body's trigger occupancy (`Triggers::npc_record`).
pub const RECORD_TAG: &str = "trigin";

/// (r789, 12-17, batch-1217-0027/021c0a2f, `SK_TRIG_RECORD_INSIDE=1`, default off) The runtime record keeps which volumes each NPC
/// body is counted inside, and a restore that takes the record takes them with it. Section-00-mq101-485-550 with
/// SK_RUNTIME_RECORD_WINS=1: the record (sections/0ca408aa/mqrun-00-mq101--MQ101-485--0ca408aa) restored defaultOnEnter's count on
/// MQ101's bridge box 000BA02E (`targetcountcurrent i:1`: Hadvar, alias 73, already counted, 1 of 2) and Hadvar's body in the box,
/// but this tracker started empty, so at the host's load of the keep (r768's loaded-only test) his entry was told again: 2 of 2,
/// MQ101 500 with no player in the box (server.log 4503-4505), the drawbridge broken with the whole party at the lever, 0001C044
/// (550) out of reach. Off (default): no `trigin` lines are written and a record's are read and left (today's, exactly).
/// LIMIT: a player's occupancy is not kept (a player's id is its connection's; its game reloads where it was and enters again).
/// (r796, 12-17) And a taken record with no `trigin` lines (every section start exported before r789: the fix above needs a fresh
/// export) gets its NPC bodies' occupancy from its own `body` lines: each actor's recorded place against the volumes, nothing told
/// (`Triggers::seed_npcs_at`, main.rs and legreplay.rs after the restore). LIMIT of that: a body that walked into a box while no
/// game had its cell loaded (SK_TRIG_LOADED_ONLY: never counted by the writer) is seeded inside too; its enter at a later load is not
/// told. `trigin` lines, exact, win where a record has them.
pub fn record_inside_on() -> bool {
    // (r789, 12-17, batch-1217-0027) the runtime record keeps the NPC bodies' trigger occupancy, a taken record puts it back.
    // On by default since 12-17 (batch 448; =0 off): in build 447's combined A/B it put occupancy back at the gym's taken records with
    // no regression, and Helgen 485-550 passed in the gym with it (batch-1217-1211/c5c86fd7: 490 -> 500 -> 550 with the party in the box)
    std::env::var("SK_TRIG_RECORD_INSIDE").map_or(true, |v| v != "0")
}

/// (r789) A record's `trigin` lines read: (form, space, volumes). A bad line refuses the record (all or nothing, as its other lines).
pub fn read_record(lines: &[String]) -> Result<Vec<(u32, u32, BTreeSet<u32>)>, String> {
    let hex = |s: &str| u32::from_str_radix(s, 16).ok();
    lines
        .iter()
        .map(|l| {
            let t: Vec<&str> = l.split(' ').collect();
            let bad = || format!("bad {RECORD_TAG} line `{l}`");
            match t[..] {
                [tag, form, space, vols] if tag == RECORD_TAG => {
                    let vols: Option<BTreeSet<u32>> = vols.split(',').map(hex).collect();
                    Ok((hex(form).ok_or_else(bad)?, hex(space).ok_or_else(bad)?, vols.filter(|v| !v.is_empty()).ok_or_else(bad)?))
                }
                _ => Err(bad()),
            }
        })
        .collect()
}

/// (r683) `SK_TRIG_GAME_RUN_NPCS`, default on; `=0` restores round 45's list: of the NPCs a game runs, only the story's alias actors
/// with packages are tested (at their owner's report).
pub fn game_run_npcs_on() -> bool {
    on_from(std::env::var("SK_TRIG_GAME_RUN_NPCS").ok().as_deref())
}

/// An NPC a game runs, as the server keeps its owner's latest report (main.rs `npc_owners`, set in the NPC batch handler: the server
/// keeps one owner per NPC, ownership.rs `decide`; a second game's report of it is dropped unless the owner went quiet (OWNER_STALE)
/// or lags, and then that game is the owner and its report the place). `space` 0: no place (never reported, or reported beyond its
/// player's loaded grid, round 135).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Reported {
    pub form: u32,
    pub owner: u16,
    pub space: u32,
    pub pos: [f32; 3],
}

/// (r683) The NPC bodies the story's trigger volumes test this tick, one place per NPC: the server's own movers first, in the order
/// given (the first that has an NPC decides its place), then the NPCs games run, at their owner's latest report: every one (`all`,
/// `SK_TRIG_GAME_RUN_NPCS`) or, as round 45, only the story's alias actors with packages (`aliases`). A report places nothing for an
/// NPC with no owner or no place (space 0), for a created actor (an 0xFF id), or for an NPC the server moves itself (`server_moves`:
/// the NPC batch handler drops games' reports of those; an old entry must not place it). Its age does not matter: the owner's last
/// report is where every game shows the NPC until a new owner reports it (main.rs keeps it, not erased, when its owner leaves).
pub fn bodies(movers: Vec<(u32, u32, [f32; 3])>, reported: &[Reported], aliases: &BTreeSet<u32>, all: bool, server_moves: impl Fn(u32) -> bool) -> Vec<(u32, u32, [f32; 3])> {
    let mut seen = BTreeSet::new();
    let mut out: Vec<(u32, u32, [f32; 3])> = movers.into_iter().filter(|b| b.1 != 0 && seen.insert(b.0)).collect();
    for r in reported {
        if r.owner == 0 || r.space == 0 || r.form >= 0xFF00_0000 || (!all && !aliases.contains(&r.form)) || seen.contains(&r.form) || server_moves(r.form) {
            continue;
        }
        seen.insert(r.form);
        out.push((r.form, r.space, r.pos));
    }
    out
}

/// (mq-run round 230) `SK_TRIG_STILL_NPC`, default on; 0: off (an NPC within 4 units of its last test is not tested again).
fn trig_still_npc() -> bool {
    !std::env::var("SK_TRIG_STILL_NPC").is_ok_and(|v| v == "0")
}

#[cfg(test)]
mod tests {
    use super::*;

    const SPACE: u32 = 0x3C;
    // MQ101's 000B817D (defaultSetStageTrigSCRIPT, stage 155): an unrotated box, half extents 634 x 284 x 276
    fn one() -> Triggers {
        Triggers::new(&[(0x000B_817D, SPACE, [18074.9, -81334.2, 8467.9], [0.0; 3], ([634.48, 284.36, 275.97], false))])
    }

    /// (mq-run round 230) an NPC standing still in a volume that is enabled later enters it then (leg 06: Borri on his mark in
    /// MQ105's Greybeard box 000C438B, enabled at the outro's end); the old 4-unit skip never tested him again.
    #[test]
    fn round230_an_npc_standing_in_a_volume_enabled_later_enters_it() {
        let mut t = one();
        let at = [18074.9, -81334.2, 8400.0];
        assert!(t.npc_pose(0x886B5, SPACE, at, |_| false).is_empty(), "disabled: nothing");
        assert!(t.npc_pose(0x886B5, SPACE, at, |_| false).is_empty());
        assert_eq!(t.npc_pose(0x886B5, SPACE, at, |_| true), vec![Crossing { volume: 0x000B_817D, enter: true, count: 1 }], "enabled around him: his enter");
        assert!(t.npc_pose(0x886B5, SPACE, at, |_| true).is_empty(), "still inside: no second enter");
    }

    /// (r789, SK_TRIG_RECORD_INSIDE) An NPC body's occupancy through the runtime record: a restarted tracker that takes it does not
    /// tell a body still in its volume its entry again (batch-1217-0027: Hadvar counted twice in MQ101's 000BA02E, 500 with the party
    /// at the lever); one that does not take it tells it again (today's); a body out of it leaves; one no longer moved leaves.
    #[test]
    fn r789_an_npc_bodys_occupancy_survives_the_record_and_its_entry_is_not_told_again() {
        let (inside, out) = ([18074.9, -81334.2, 8400.0], [18074.9, -80000.0, 8400.0]);
        let mut w = one();
        assert_eq!(w.npc_pose_loaded(0x2BFA2, SPACE, inside, true, |_| true).0, vec![Crossing { volume: 0x000B_817D, enter: true, count: 1 }]);
        assert_eq!(w.pose(1, SPACE, inside, |_| true), vec![Crossing { volume: 0x000B_817D, enter: true, count: 2 }]);
        let rec = w.npc_record();
        assert_eq!(rec, vec!["trigin 0002BFA2 0000003C 000B817D".to_string()], "NPC bodies only, a player's id is its connection's");
        let back = read_record(&rec).unwrap();
        // (today's: a fresh tracker tells the entry again)
        let mut fresh = one();
        assert_eq!(fresh.npc_pose_loaded(0x2BFA2, SPACE, inside, true, |_| true).0.len(), 1, "without the occupancy the entry is told again");
        // (the switch's: put back, nothing told; still inside, nothing crosses; out, its leave)
        let mut t = one();
        assert_eq!(t.restore_npcs(&back), 1);
        assert!(t.npc_pose_loaded(0x2BFA2, SPACE, inside, false, |_| true).0.is_empty(), "no game has the cell: nothing");
        assert!(t.npc_pose_loaded(0x2BFA2, SPACE, inside, true, |_| true).0.is_empty(), "still inside: no entry told again");
        assert_eq!(t.npc_pose_loaded(0x2BFA2, SPACE, out, true, |_| true).0, vec![Crossing { volume: 0x000B_817D, enter: false, count: 0 }]);
        // (put back, then no longer moved by the server: it leaves, as one the server was testing)
        let mut t = one();
        t.restore_npcs(&back);
        assert_eq!(t.npcs_kept(&BTreeSet::new()), vec![(0x2BFA2, Crossing { volume: 0x000B_817D, enter: false, count: 0 })]);
        // (a volume this server does not run is dropped; bad lines refuse the record)
        let mut t = one();
        assert_eq!(t.restore_npcs(&[(0x2BFA2, SPACE, [0x0012_3456u32].into_iter().collect())]), 0);
        assert!(t.npc_record().is_empty());
        for bad in ["trigin 0002BFA2 0000003C", "trigin 0002BFA2 0000003C ", "trigin xyz 0000003C 000B817D", "trigin 0002BFA2 0000003C 000B817D,zz"] {
            assert!(read_record(&[bad.to_string()]).is_err(), "{bad}");
        }
    }

    /// (r796, SK_TRIG_RECORD_INSIDE) A record with no `trigin` lines (every section start exported so far): its NPC bodies' occupancy
    /// is their recorded places against the volumes, nothing told. A body still in its box crosses nothing at its first test (Hadvar's
    /// entry not told again: batch-1217-0027); one that has left gets its leave; a body never tested here is not released before its
    /// first test (its owner game may not have reported it yet: a leave then would be one it never made); a disabled volume or a place
    /// in none seeds nothing (its enter is told as before); a body already put back from `trigin` lines is left as they have it.
    #[test]
    fn r796_a_record_without_occupancy_lines_seeds_it_from_its_bodies_places_nothing_told() {
        let (inside, out) = ([18074.9, -81334.2, 8400.0], [18074.9, -80000.0, 8400.0]);
        const BOX: u32 = 0x000B_817D;
        let mut t = one();
        let seeded = t.seed_npcs_at(&[(0x2BFA2, SPACE, inside), (0x1AA68, SPACE, out)], |_| true);
        assert_eq!(seeded, vec![(0x2BFA2, SPACE, [BOX].into_iter().collect())], "the body in the box only");
        assert!(t.npc_pose_loaded(0x2BFA2, SPACE, inside, false, |_| true) == (Vec::new(), None), "no game has the cell: nothing, no withheld enter said");
        assert!(t.npc_pose_loaded(0x2BFA2, SPACE, inside, true, |_| true).0.is_empty(), "still inside: its entry is not told again");
        assert_eq!(t.pose(1, SPACE, inside, |_| true), vec![Crossing { volume: BOX, enter: true, count: 2 }], "a player beside it: two bodies inside");
        assert_eq!(t.npc_pose_loaded(0x2BFA2, SPACE, out, true, |_| true).0, vec![Crossing { volume: BOX, enter: false, count: 1 }], "left: its leave");
        assert_eq!(t.npc_pose_loaded(0x1AA68, SPACE, inside, true, |_| true).0, vec![Crossing { volume: BOX, enter: true, count: 2 }], "a body seeded in nothing enters as before");
        // (seeded, not yet tested here: not released; once tested, released as any body the server tests)
        let mut t = one();
        t.seed_npcs_at(&[(0x2BFA2, SPACE, inside)], |_| true);
        assert!(t.npcs_kept(&BTreeSet::new()).is_empty(), "not yet tested: no leave it never made");
        assert!(t.npc_pose(0x2BFA2, SPACE, inside, |_| true).is_empty());
        assert_eq!(t.npcs_kept(&BTreeSet::new()), vec![(0x2BFA2, Crossing { volume: BOX, enter: false, count: 0 })], "tested, then no longer moved: it leaves");
        // (a volume the scripts disabled seeds nothing: its enter comes once enabled, the module's rule)
        let mut t = one();
        assert!(t.seed_npcs_at(&[(0x2BFA2, SPACE, inside)], |_| false).is_empty());
        assert_eq!(t.npc_pose(0x2BFA2, SPACE, inside, |_| true), vec![Crossing { volume: BOX, enter: true, count: 1 }]);
        // (another space's coordinates: nothing)
        let mut t = one();
        assert!(t.seed_npcs_at(&[(0x2BFA2, 0x1234, inside)], |_| true).is_empty());
        // (`trigin` lines win: a body they put back is left as they have it)
        let mut t = one();
        assert_eq!(t.restore_npcs(&[(0x2BFA2, SPACE, [BOX].into_iter().collect())]), 1);
        assert!(t.seed_npcs_at(&[(0x2BFA2, SPACE, inside)], |_| true).is_empty(), "already put back: not seeded again");
        assert_eq!(t.npc_record(), vec!["trigin 0002BFA2 0000003C 000B817D".to_string()]);
    }

    /// (r768, SK_TRIG_LOADED_ONLY) A body the server moves in a cell no player's game has loaded is not tested (the engine has no trigger
    /// and no actor body there, docs/re/AI.md 18): no enter, no leave; the enter it would have made is said once per volume; once a game
    /// has its cell it crosses from what it was inside. Leg 12 (r768): Morthal's scene walkers entered CWThreatTriggerScript volumes with
    /// the party in Dragonsreach.
    #[test]
    fn r768_a_body_in_no_loaded_cell_crosses_nothing_until_a_game_has_its_cell() {
        let mut t = one();
        let (inside, out) = ([18074.9, -81334.2, 8400.0], [18074.9, -80000.0, 8400.0]);
        let (c, line) = t.npc_pose_loaded(0x1AA68, SPACE, inside, false, |_| true);
        assert!(c.is_empty(), "unloaded: walking into the volume crosses nothing");
        assert!(line.is_some_and(|l| l.contains("0001AA68") && l.contains("would enter 000B817D") && l.contains("not entered")), "the withheld enter is said");
        let (c, line) = t.npc_pose_loaded(0x1AA68, SPACE, inside, false, |_| true);
        assert!(c.is_empty() && line.is_none(), "said once per volume while it stays out of every loaded cell");
        assert!(t.npc_pose_loaded(0x1AA68, SPACE, inside, false, |_| false).1.is_none(), "a disabled volume would not be entered: nothing said");
        // a game loads its cell with the body inside: its enter now (the engine's first step with the trigger and the actor loaded)
        let (c, line) = t.npc_pose_loaded(0x1AA68, SPACE, inside, true, |_| true);
        assert_eq!(c, vec![Crossing { volume: 0x000B_817D, enter: true, count: 1 }]);
        assert!(line.is_none());
        // out of every loaded cell again, it walks out: no leave there (the engine skips the trigger whole), nothing withheld to say ...
        let (c, line) = t.npc_pose_loaded(0x1AA68, SPACE, out, false, |_| true);
        assert!(c.is_empty() && line.is_none(), "no leave unloaded, and a leave is no withheld enter");
        // ... and its leave once a game has the cell again
        assert_eq!(t.npc_pose_loaded(0x1AA68, SPACE, out, true, |_| true).0, vec![Crossing { volume: 0x000B_817D, enter: false, count: 0 }]);
        // tested in a loaded cell since: a new withheld enter is said again
        assert!(t.npc_pose_loaded(0x1AA68, SPACE, inside, false, |_| true).1.is_some());
        // released while out of every loaded cell (npcs_kept): forgotten, so a withheld enter is said again
        t.npcs_kept(&BTreeSet::new());
        assert!(t.npc_pose_loaded(0x1AA68, SPACE, inside, false, |_| true).1.is_some());
    }

    #[test]
    fn a_player_walking_in_enters_once_and_out_leaves() {
        let mut t = one();
        assert!(t.pose(1, SPACE, [18074.9, -80000.0, 8400.0], |_| true).is_empty(), "far away: nothing");
        assert_eq!(t.pose(1, SPACE, [18074.9, -81334.2, 8400.0], |_| true), vec![Crossing { volume: 0x000B_817D, enter: true, count: 1 }]);
        assert!(t.pose(1, SPACE, [18100.0, -81334.2, 8400.0], |_| true).is_empty(), "still inside: no second enter");
        assert_eq!(t.pose(1, SPACE, [18074.9, -80000.0, 8400.0], |_| true), vec![Crossing { volume: 0x000B_817D, enter: false, count: 0 }]);
    }

    #[test]
    fn each_player_is_a_body_of_its_own_and_the_count_is_the_players_inside() {
        let mut t = one();
        let at = [18074.9, -81334.2, 8400.0];
        assert_eq!(t.pose(1, SPACE, at, |_| true)[0].count, 1);
        assert_eq!(t.pose(2, SPACE, at, |_| true), vec![Crossing { volume: 0x000B_817D, enter: true, count: 2 }]);
        assert_eq!(t.gone(1), vec![Crossing { volume: 0x000B_817D, enter: false, count: 1 }]);
    }

    #[test]
    fn another_space_or_a_disabled_volume_is_not_entered() {
        let mut t = one();
        let at = [18074.9, -81334.2, 8400.0];
        assert!(t.pose(1, 0x1234, at, |_| true).is_empty(), "the same coordinates in an interior: not this box");
        assert!(t.pose(1, SPACE, at, |_| false).is_empty(), "disabled: skipped");
        assert_eq!(t.pose(1, SPACE, at, |_| true).len(), 1, "enabled later: the enter is reported then");
    }

    #[test]
    fn the_vr_playroom_is_never_the_storys() {
        // (batch-1123-0258: the playroom's VRPlayroomOnEnterCell set VRPlayroomQuest 0 on the server and two games never left the menu)
        let mut t = Triggers::new(&[(0x0500_1888, VR_PLAYROOM, [0.0, 0.0, 0.0], [0.0; 3], ([500.0; 3], false))]);
        assert!(t.is_empty(), "no playroom volume is kept");
        assert!(t.pose(1, VR_PLAYROOM, [0.0, 0.0, 0.0], |_| true).is_empty());
    }

    #[test]
    fn the_box_edge_is_the_controller_against_the_box() {
        // the player's hull is ~22 units in radius: standing 10 units outside the box's face still touches it; 100 units out does not
        let mut t = one();
        assert_eq!(t.pose(1, SPACE, [18074.9 + 634.48 + 10.0, -81334.2, 8400.0], |_| true).len(), 1);
        let mut t = one();
        assert!(t.pose(1, SPACE, [18074.9 + 634.48 + 100.0, -81334.2, 8400.0], |_| true).is_empty());
    }

    #[test]
    fn an_npc_the_server_moves_enters_and_leaves_as_a_body_of_its_own() {
        let mut t = one();
        let (inside, out) = ([18074.9, -81334.2, 8400.0], [18074.9, -80000.0, 8400.0]);
        const HORSE: u32 = 0x000B_9E1D;
        assert!(t.npc_pose(HORSE, SPACE, out, |_| true).is_empty());
        assert_eq!(t.npc_pose(HORSE, SPACE, inside, |_| true), vec![Crossing { volume: 0x000B_817D, enter: true, count: 1 }]);
        assert!(t.npc_pose(HORSE, SPACE, [18076.0, -81334.2, 8400.0], |_| true).is_empty(), "moved 1 unit: not tested again");
        // a player in beside it: two bodies inside (GetTriggerObjectCount); player 1 and an NPC of form 1 are not the same body
        assert_eq!(t.pose(1, SPACE, inside, |_| true)[0].count, 2);
        assert_eq!(t.npc_pose(1, SPACE, inside, |_| true)[0].count, 3);
        // released to an owner game (or gone): it leaves what it was in
        let kept: BTreeSet<u32> = [1u32].into_iter().collect();
        assert_eq!(t.npcs_kept(&kept), vec![(HORSE, Crossing { volume: 0x000B_817D, enter: false, count: 2 })]);
        assert!(t.npcs_kept(&kept).is_empty(), "once");
    }

    const INSIDE: [f32; 3] = [18074.9, -81334.2, 8400.0];
    const OUTSIDE: [f32; 3] = [18074.9, -80000.0, 8400.0];

    /// One tick of main.rs `tick_npc_triggers` with `bodies`: the crossings of the reported NPCs (no server movers).
    fn tick(t: &mut Triggers, reported: &[Reported], aliases: &BTreeSet<u32>, all: bool) -> Vec<(u32, Crossing)> {
        let b = bodies(Vec::new(), reported, aliases, all, |_| false);
        let kept: BTreeSet<u32> = b.iter().map(|x| x.0).collect();
        let mut out = Vec::new();
        for (f, s, p) in b {
            out.extend(t.npc_pose(f, s, p, |_| true).into_iter().map(|c| (f, c)));
        }
        out.extend(t.npcs_kept(&kept));
        out
    }

    /// (r683) An NPC a game runs that is no packaged alias actor (a script's named NPC, a bystander a body-counting box counts) is a body
    /// at its owner's report; round 45's list (`SK_TRIG_GAME_RUN_NPCS=0`) left it out, so its box never counted it.
    #[test]
    fn r683_every_npc_a_game_runs_is_a_body_at_its_owners_latest_report() {
        const NPC: u32 = 0x0001_3485;
        let rep = [Reported { form: NPC, owner: 2, space: SPACE, pos: INSIDE }];
        let mut t = one();
        let c = tick(&mut t, &rep, &BTreeSet::new(), game_run_npcs_on());
        assert_eq!(c, vec![(NPC, Crossing { volume: 0x000B_817D, enter: true, count: 1 })], "not an alias actor, game-run: counted where its owner reports it");
        // round 45's list: only the story's packaged alias actors
        let mut t = one();
        assert!(tick(&mut t, &rep, &BTreeSet::new(), false).is_empty(), "the old list: not tested");
        let mut t = one();
        assert_eq!(tick(&mut t, &rep, &[NPC].into_iter().collect(), false).len(), 1, "the old list: an alias actor is");
        // no place: no owner, space 0 (beyond its player's grid), a created actor (0xFF id)
        let none = [
            Reported { form: 0x0002_0001, owner: 0, space: SPACE, pos: INSIDE },
            Reported { form: 0x0002_0002, owner: 1, space: 0, pos: INSIDE },
            Reported { form: 0xFF00_0123, owner: 1, space: SPACE, pos: INSIDE },
        ];
        assert!(bodies(Vec::new(), &none, &BTreeSet::new(), true, |_| false).is_empty());
        // a mover of the server's places its NPC first; an NPC the server moves is never placed by a game's old entry
        let b = bodies(vec![(NPC, SPACE, OUTSIDE)], &rep, &BTreeSet::new(), true, |_| false);
        assert_eq!(b, vec![(NPC, SPACE, OUTSIDE)], "the server's mover decides its place");
        assert!(bodies(Vec::new(), &rep, &BTreeSet::new(), true, |f| f == NPC).is_empty(), "the server moves it: a game's entry places nothing");
    }

    /// (r683) The race: two games report one NPC at different places (one inside, one outside). The server keeps one owner (ownership.rs
    /// `decide`, as main.rs's NPC batch handler): the other game's reports are dropped while the owner reports, so the box hears the
    /// owner's crossings only, never a flip per report. And the engine's rule at the edge: each real crossing of the owner's place is
    /// reported, in or out, no debounce.
    #[test]
    fn r683_only_the_owners_report_moves_the_body_and_each_crossing_is_reported_once() {
        use crate::ownership::{decide, Report, Take};
        const NPC: u32 = 0x0001_3485;
        let mut t = one();
        let mut store: Option<Reported> = None;
        let mut last = 0.0;
        let mut heard = Vec::new();
        // (time, reporter, place): game 2 owns it (first report, no host), game 3 keeps reporting another place 0.1 s later
        let mut reports = Vec::new();
        for i in 0..10 {
            let at = i as f64 * 0.2;
            reports.push((at, 2u16, if i < 5 { INSIDE } else { OUTSIDE }));
            reports.push((at + 0.1, 3u16, if i < 5 { OUTSIDE } else { INSIDE }));
        }
        for (now, me, pos) in reports {
            let owner = store.map_or(0, |s| s.owner);
            let r = Report { me, me_lagging: false, owner, owner_lagging: false, last_report: store.map(|_| last), first_seen: 0.0, host: 0, host_healthy: false, now };
            if matches!(decide(&r), Take::Keep | Take::Take { .. }) {
                store = Some(Reported { form: NPC, owner: me, space: SPACE, pos });
                last = now;
            }
            heard.extend(tick(&mut t, &store.into_iter().collect::<Vec<_>>(), &BTreeSet::new(), true).into_iter().map(|(_, c)| c.enter));
        }
        assert_eq!(store.map(|s| s.owner), Some(2), "game 2 stayed the owner");
        assert_eq!(heard, vec![true, false], "the owner's walk in, then out: one enter, one leave; game 3's reports moved nothing");
        // the edge: the owner's place crosses the face back and forth: the engine reports each crossing
        let mut t = one();
        let face = 18074.9 + 634.48;
        let mut seen = Vec::new();
        for x in [face - 50.0, face + 100.0, face - 50.0, face - 40.0, face + 100.0] {
            let rep = [Reported { form: NPC, owner: 2, space: SPACE, pos: [x, -81334.2, 8400.0] }];
            seen.extend(tick(&mut t, &rep, &BTreeSet::new(), true).into_iter().map(|(_, c)| c.enter));
        }
        assert_eq!(seen, vec![true, false, true, false], "in, out, in, (still in: nothing), out");
    }

    /// (r747) batch-1214-0224 stall-mq204-81-activate: 000B39C6 (a set-stage box that disables itself) fired in two games' own engines while
    /// the server's party gate held it. A box whose script changes the ledgered state is the server's alone (every game told to drop its own
    /// copy); every other reason keeps the games' engine copy and is counted.
    #[test]
    fn r747_a_box_that_sets_a_stage_or_switches_a_state_is_the_servers_alone_the_rest_counted() {
        let class = |f: u32| match f {
            0x000B_39C6 | 0x000B_817D => Hold::Server, // defaultSetStageTrigSCRIPT
            0x0006_F648 => Hold::Trap,                  // a pressure plate (the traps class's)
            0x0001_1111 => Hold::OnTrigger,
            0x0002_2222 => Hold::Activates,              // defaultActivateSelf: an ambush
            0x0003_3333 => Hold::Unloaded,
            _ => Hold::NoState,                          // FXCameraAttachScript, music
        };
        let forms = [0x000B_817D, 0x0006_F648, 0x000B_39C6, 0x0001_1111, 0x0002_2222, 0x0003_3333, 0x0004_4444, 0x000B_39C6];
        let (alone, kept) = server_alone(&forms, class);
        assert_eq!(alone, vec![0x000B_39C6, 0x000B_817D], "the two set-stage boxes, ascending, once each");
        assert_eq!(kept.get("traps"), Some(&1));
        assert_eq!(kept.get("OnTrigger"), Some(&1));
        assert_eq!(kept.get("Activate"), Some(&1));
        assert_eq!(kept.get("no script loaded"), Some(&1));
        assert_eq!(kept.get("no stage or enable state"), Some(&1));
        assert!(!kept.contains_key("the server's"), "only the rest is counted as kept");
    }

    /// (r747) The wire (sk/net/StatePipe.h `ParseTrigHold`): `<p|pn> <part>/<parts> <form> ..`, HOLD_PART forms a part, every part numbered.
    #[test]
    fn r747_the_hold_list_goes_in_numbered_parts_and_an_empty_list_is_one_empty_part() {
        assert_eq!(hold_payloads(true, &[0x000B_39C6, 0x0010_660B]), vec!["pn 1/1 000B39C6 0010660B".to_string()]);
        assert_eq!(hold_payloads(false, &[]), vec!["p 1/1".to_string()], "nothing alone: one empty part (the game holds nothing)");
        let many: Vec<u32> = (1..=(HOLD_PART as u32 * 2 + 3)).collect();
        let parts = hold_payloads(true, &many);
        assert_eq!(parts.len(), 3);
        assert!(parts[0].starts_with("pn 1/3 00000001 ") && parts[2].starts_with("pn 3/3 "));
        assert_eq!(parts.iter().map(|p| p.split(' ').count() - 2).sum::<usize>(), many.len(), "every form once");
        assert!(parts.iter().all(|p| p.len() < 65_000), "each part fits one message (u16 lengths)");
    }

    #[test]
    fn the_grid_finds_a_volume_from_any_cell_it_reaches_and_a_huge_one_from_anywhere() {
        // a box straddling grid lines, and a 30000-unit sphere (past MAX_CELLS)
        let mut t = Triggers::new(&[
            (0xA, SPACE, [2040.0, 2040.0, 0.0], [0.0; 3], ([300.0, 300.0, 300.0], false)),
            (0xB, SPACE, [100000.0, 0.0, 0.0], [0.0; 3], ([30000.0, 30000.0, 30000.0], true)),
        ]);
        assert_eq!(t.pose(1, SPACE, [1800.0, 2300.0, 0.0], |_| true).len(), 1, "from the cell west and north of its centre's");
        assert_eq!(t.pose(2, SPACE, [2300.0, 1800.0, 0.0], |_| true).len(), 1, "and from the east");
        assert_eq!(t.pose(3, SPACE, [120000.0, 10000.0, 0.0], |_| true), vec![Crossing { volume: 0xB, enter: true, count: 1 }]);
        assert!(t.pose(4, SPACE, [60000.0, 60000.0, 0.0], |_| true).is_empty(), "outside both");
    }
}
