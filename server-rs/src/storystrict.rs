//! (r591) The strict story rule: in a story campaign the server is the only one that starts or advances a quest.
//!
//! The class: a game's engine starts or advances a quest by itself (an alias trigger the server did not hear, a Story Manager event,
//! another quest's fragment that ran in that game alone), reports the stage, and the server accepted it "after the grace" (main.rs
//! `stage_verdict`): the quest then ran in that game's engine only, its NPCs, forced greetings and objectives on one screen
//! (gym census, out/reports/r591/census.md: TG00MiscHandler 10, DLC2MQ02FreaTempleSceneQuest 0, SolitudeOpening 10 / 31, Favor013 /
//! Favor017 200, DLC2CultistAmbush 255, MGScrollSwap 0, DLC1ScrollHandlingChangeLoc 0).
//!
//! The rule, after round 508's strict world rule (statepipe.rs `unprompted_set_open`: a change its player did not cause is refused
//! and the reporter alone is put back):
//! - a stage the server reached itself: the report is redundant (nothing adopted, nothing stopped);
//! - a stage of a quest the server runs but has not reached: refused (the server's own rule will set it, or not; never adopted);
//! - a stage of a quest the server is not running at all: refused, and the reporter alone is told to stop its own copy (one
//!   `Quest.Stop` per quest and game: a second report is refused quietly);
//! - the main quest keeps strict.rs guard 1 (refused, never stopped in a game).
//! (r984) No switch: SK_STORY_STRICT=0, the old path (accepted after the grace), is gone.

use std::collections::BTreeSet;

/// What the server knows about a game's stage report once the grace is over.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Judge {
    /// the server's story runs the quest (its VM has it running)
    pub server_runs: bool,
    /// the server's own run reached this stage (or past it)
    pub server_reached: bool,
    /// a main-quest stage (strict.rs guard 1 owns it)
    pub main_quest: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Ruling {
    /// the server reached it: the report says nothing new
    Redundant,
    /// refused, never adopted; the reporter keeps its copy until the server's own rule speaks
    Refuse,
    /// refused, never adopted, and the reporter alone is told to stop its own copy of the quest
    RefuseAndStop,
}

pub fn judge(j: Judge) -> Ruling {
    if j.server_reached {
        return Ruling::Redundant;
    }
    if j.server_runs || j.main_quest {
        Ruling::Refuse
    } else {
        Ruling::RefuseAndStop
    }
}

/// The put-back sent to the reporter alone: the engine's own `Quest.Stop` on the quest (a native today's client runs from any
/// story command: client Quests.cpp `Run` dispatches `Quest.Stop` on the target quest). Native name and target.
pub fn put_back_call(quest: u32) -> (&'static str, u32) {
    ("Quest.Stop", quest)
}

/// The put-backs already sent: one per (quest, game).
#[derive(Default, Debug)]
pub struct PutBacks {
    sent: BTreeSet<(u32, u32)>,
}

impl PutBacks {
    /// True the first time this game reports this quest (send the put-back and log it); false after (refused quietly).
    pub fn first(&mut self, quest: u32, player: u32) -> bool {
        self.sent.insert((quest, player))
    }

    /// A game left: its put-backs are forgotten (a rejoin is a fresh game).
    pub fn forget_player(&mut self, player: u32) {
        self.sent.retain(|&(_, p)| p != player);
    }

    pub fn len(&self) -> usize {
        self.sent.len()
    }

    pub fn is_empty(&self) -> bool {
        self.sent.is_empty()
    }
}
