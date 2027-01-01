//! (mq-run round 307) The scenes the server plays, told to every game: `shieldkin.scene playing`.
//!
//! The server is the only one to play a story quest's scenes (sk-papyrus scenes.rs: their phases, actions and fragments). Each game's
//! engine still had its own copy: a scene the game's save had playing (round 296: every game's saved MQ301DragonAttackScene 00046EF5
//! flew Odahviing while the server's never began), a scene its own stage fragment started, and each copy's phase fragments ran in the
//! game (round 300: the host's own fragment set MQ302 120 42 s before the server). With this fact a game knows which of a server
//! quest's scenes the server plays and at which phase; the client (`[Experimental] ServerScenes`, Quests.cpp `SceneGuard`) stops its
//! engine's copy of one the server does not play and drops every scene fragment (SF_) of a server quest's scene, so its copy only shows
//! (its dialogue lines, the puppets' poses come from the server's streams).
//!
//!   `shieldkin.scene playing` payload `<seq> [<SCENE>:<QUEST>:<phase> ...]` (hex form ids, phase decimal, -1 before the first)
//!
//! **Delivery (docs/design/delivery.md): a fact stream, the whole set each time.** Latest wins by `seq` (a line with a lower seq than the
//! last one taken is stale: a reordered line; the client takes any seq after it (re)connects); sent on each change and every
//! SCENE_SET_EVERY (2 s) so a lost line is mended in 2 s; the current set is replayed to a game that joins or resumes (`snapshot`). An
//! empty set is a line too: it says "the server plays none" (and that this server sends the stream: a client never stops a scene before
//! it has heard one line). An older client ignores the unknown `shieldkin.scene` namespace. `SK_SCENE_STREAM=0`: off, nothing sent (and
//! a client that heard none stops nothing).

use std::collections::BTreeMap;

/// The whole set again this often (seconds), changed or not.
pub const SCENE_SET_EVERY: f64 = 2.0;

/// `SK_SCENE_STREAM` (default on; 0: no `shieldkin.scene playing` line is sent).
pub fn on() -> bool {
    std::env::var("SK_SCENE_STREAM").map_or(true, |v| v != "0")
}

/// The payload for `seq` and the set (scene -> (quest, phase)).
pub fn payload(seq: u32, set: &BTreeMap<u32, (u32, i32)>) -> String {
    let mut s = format!("{seq}");
    for (scene, (quest, phase)) in set {
        s.push_str(&format!(" {scene:08X}:{quest:08X}:{phase}"));
    }
    s
}

/// A payload read back (the client's rule, here for the tests and the netbot case): (seq, set). None: malformed.
pub fn parse(p: &str) -> Option<(u32, BTreeMap<u32, (u32, i32)>)> {
    let mut it = p.split_whitespace();
    let seq = it.next()?.parse().ok()?;
    let mut set = BTreeMap::new();
    for t in it {
        let mut f = t.split(':');
        let scene = u32::from_str_radix(f.next()?, 16).ok()?;
        let quest = u32::from_str_radix(f.next()?, 16).ok()?;
        let phase = f.next()?.parse().ok()?;
        set.insert(scene, (quest, phase));
    }
    Some((seq, set))
}

/// A game's copy of the set (the client's rule, Quests.cpp `OnWorldEvent`'s `shieldkin.scene playing`): take a line newer than the last
/// taken, or a seq of 1 (a restarted server's first line; a late reordered 1 is mended by the next 2 s repeat). Returns whether taken.
#[derive(Default, Debug, Clone)]
pub struct Copy {
    pub seq: Option<u32>,
    pub set: BTreeMap<u32, (u32, i32)>,
}

impl Copy {
    pub fn take(&mut self, payload: &str) -> bool {
        let Some((seq, set)) = parse(payload) else { return false };
        if self.seq.is_some_and(|s| seq <= s) && seq != 1 {
            return false;
        }
        self.seq = Some(seq);
        self.set = set;
        true
    }
}

/// What every game was last told.
#[derive(Default)]
pub struct SceneStream {
    cur: BTreeMap<u32, (u32, i32)>,
    seq: u32,
    all_at: Option<f64>,
    /// the last step's change, for the server's log
    pub changed: Option<String>,
}

impl SceneStream {
    /// The line to send every joined game at `now` for the scenes the server plays (`playing`: scene, quest, phase): at once on a change,
    /// else every SCENE_SET_EVERY. `on` false: nothing, and nothing remembered.
    pub fn step(&mut self, on: bool, now: f64, playing: &[(u32, u32, i32)]) -> Option<String> {
        self.changed = None;
        if !on {
            self.cur.clear();
            self.all_at = None;
            return None;
        }
        let set: BTreeMap<u32, (u32, i32)> = playing.iter().map(|&(s, q, p)| (s, (q, p))).collect();
        let first = self.all_at.is_none();
        let changed = set != self.cur;
        if !first && !changed && now - self.all_at.unwrap_or(now) < SCENE_SET_EVERY {
            return None;
        }
        self.seq += 1;
        self.cur = set;
        self.all_at = Some(now);
        let p = payload(self.seq, &self.cur);
        if changed || first {
            self.changed = Some(p.clone());
        }
        Some(p)
    }

    /// The current set, for a game that joins or resumes (None before the first step or with the stream off).
    pub fn snapshot(&self) -> Option<String> {
        self.all_at.map(|_| payload(self.seq, &self.cur))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const SCENE: u32 = 0x46EF5; // MQ301DragonAttackScene
    const MQ301: u32 = 0x44C56;
    const OTHER: u32 = 0x4A9B6; // (any second scene and its quest: test ids)
    const OTHER_Q: u32 = 0x36193;

    #[test]
    fn a_change_is_sent_at_once_and_the_set_every_two_seconds() {
        let mut s = SceneStream::default();
        assert_eq!(s.step(true, 0.0, &[]).as_deref(), Some("1"), "the first line, empty: the server plays none (and streams)");
        for k in 1..30 {
            assert!(s.step(true, k as f64 / 15.0, &[]).is_none(), "tick {k}");
        }
        assert_eq!(s.step(true, 2.0, &[]).as_deref(), Some("2"));
        assert_eq!(s.step(true, 2.1, &[(SCENE, MQ301, -1)]).as_deref(), Some("3 00046EF5:00044C56:-1"), "begun: at once");
        assert!(s.changed.is_some());
        assert!(s.step(true, 2.2, &[(SCENE, MQ301, -1)]).is_none());
        assert_eq!(s.step(true, 2.3, &[(SCENE, MQ301, 3)]).as_deref(), Some("4 00046EF5:00044C56:3"), "a phase: at once");
        assert_eq!(s.step(true, 2.4, &[(SCENE, MQ301, 3), (OTHER, OTHER_Q, 0)]).as_deref(), Some("5 00046EF5:00044C56:3 0004A9B6:00036193:0"));
        assert_eq!(s.step(true, 2.5, &[(OTHER, OTHER_Q, 0)]).as_deref(), Some("6 0004A9B6:00036193:0"), "ended: gone from the set");
        assert!(s.step(true, 4.4, &[(OTHER, OTHER_Q, 0)]).is_none());
        assert_eq!(s.step(true, 4.5, &[(OTHER, OTHER_Q, 0)]).as_deref(), Some("7 0004A9B6:00036193:0"), "the 2 s repeat");
        assert!(s.changed.is_none(), "a repeat is no change");
    }

    #[test]
    fn a_game_ends_with_the_current_set_under_loss_reorder_resume_and_late_join() {
        let mut s = SceneStream::default();
        let mut sent = Vec::new();
        let plays: [&[(u32, u32, i32)]; 6] = [&[], &[(SCENE, MQ301, -1)], &[(SCENE, MQ301, 0)], &[(SCENE, MQ301, 3)], &[(SCENE, MQ301, 8)], &[]];
        for (k, p) in plays.iter().enumerate() {
            sent.extend(s.step(true, k as f64 * 0.3, p));
        }
        // loss: every second line dropped, then the 2 s repeat
        let mut lossy = Copy::default();
        for l in sent.iter().step_by(2) {
            lossy.take(l);
        }
        lossy.take(&s.step(true, 5.0, &[]).unwrap());
        assert!(lossy.set.is_empty(), "the repeat mends a lost end: {lossy:?}");
        // reorder: the lines backwards: the newest is taken, the older ones are stale
        let mut back = Copy::default();
        for l in sent.iter().rev() {
            back.take(l);
        }
        assert_eq!(back.set, BTreeMap::new());
        let mut mid = Copy::default();
        mid.take(&sent[3]);
        assert!(!mid.take(&sent[1]), "an older line after a newer one is stale");
        assert_eq!(mid.set, BTreeMap::from([(SCENE, (MQ301, 3))]));
        // resume: cut after line 2, the server's seq goes on: the snapshot is taken
        let mut resumed = Copy::default();
        resumed.take(&sent[1]);
        s.step(true, 6.0, &[(SCENE, MQ301, 8)]);
        assert!(resumed.take(&s.snapshot().unwrap()));
        assert_eq!(resumed.set, BTreeMap::from([(SCENE, (MQ301, 8))]));
        // a restarted server counts from 1: a game takes its first line
        let mut r2 = SceneStream::default();
        assert!(resumed.take(&r2.step(true, 0.0, &[]).unwrap()) && resumed.set.is_empty());
        // late join: the snapshot alone
        let mut late = Copy::default();
        assert!(late.take(&s.snapshot().unwrap()));
        assert_eq!(late.set, BTreeMap::from([(SCENE, (MQ301, 8))]));
        assert!(parse("x").is_none() && parse("3 zz:1:2").is_none(), "malformed lines are dropped");
    }

    #[test]
    fn off_sends_nothing_and_has_no_snapshot() {
        let mut s = SceneStream::default();
        for k in 0..30 {
            assert!(s.step(false, k as f64 * 0.5, &[(SCENE, MQ301, 3)]).is_none());
        }
        assert!(s.snapshot().is_none(), "a client that heard no line stops nothing");
        assert_eq!(s.step(true, 20.0, &[(SCENE, MQ301, 3)]).as_deref(), Some("1 00046EF5:00044C56:3"));
    }
}
