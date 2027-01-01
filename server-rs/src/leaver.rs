//! (r1121, r1122, 12-29, `SK_LEAVER_TOLD`, default on; `0`: off) A player who changes space is told to the players left behind.
//!
//! The relay sends a pose only to the players in its space (main.rs `interested`), so the first pose from the new space went to nobody in
//! the old one: their games kept the last pose from the old space and stood the leaver's body there, solid, for as long as they stayed.
//! Leg 00 on g8 (batch-1229-1059/38d6ce33), Helgen's cave exit: Bjorn went out at 11:26:58 and Clara at 11:27:04, both by door 00091608;
//! Freya's game kept both bodies live in 0005DE24, Bjorn's at (-4550,-20312,-3230) before the door, and her use pressed it 38 times until
//! box 000BECD0's 45 s bound moved her. The game already takes a body down when the newest pose is of another space (client Net.cpp
//! `RemoteReplicas`, Avatars.cpp `Update`): it only has to hear of it, so the pose is the server's word and no client change is needed.
//!
//! Every player hears, not only those in the old space: one who left it earlier still holds a pose from there, and would find the body
//! on coming back. The poses are sent unreliably, so all of them go for `TOLD_S`, then one a second until `AGAIN_S` (a connection that
//! lost those two seconds). A player's first space is no change: nobody holds an older pose.

/// How long after a change of space all the leaver's poses go to every player.
pub const TOLD_S: f64 = 2.0;
/// Then one a second until this long after it.
pub const AGAIN_S: f64 = 30.0;

pub fn on() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var("SK_LEAVER_TOLD").map_or(true, |v| v.trim() != "0")) // (r1121, r1122, 12-29)
}

/// One player's last change of space.
#[derive(Clone, Default)]
pub struct Leaver {
    space: u32,
    /// when it left its last space, and when everybody was last told
    left: Option<(f64, f64)>,
}

impl Leaver {
    /// This player's pose is of `space` (0: not known, e.g. while it loads: no change). Does it go to players of other spaces too?
    pub fn pose(&mut self, space: u32, now: f64) -> bool {
        if space == 0 {
            return false;
        }
        if self.space != space {
            self.left = (self.space != 0).then_some((now, now));
            self.space = space;
        }
        let Some((at, told)) = self.left else { return false };
        if now - at >= AGAIN_S {
            self.left = None;
            return false;
        }
        let tell = now - at < TOLD_S || now - told >= 1.0;
        if tell {
            self.left = Some((at, now));
        }
        tell
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn those_left_behind_hear_of_it() {
        let mut l = Leaver::default();
        assert!(!l.pose(0x5DE24, 100.0) && !l.pose(0x5DE24, 105.0), "its first space: nobody holds an older pose");
        assert!(!l.pose(0, 106.0), "loading: not a place");
        assert!(l.pose(0x3C, 107.0), "the very first pose from the new space");
        assert!(l.pose(0x3C, 108.9), "and all of them for two seconds");
        let again = (0..45 * 40).filter(|k| l.pose(0x3C, 109.1 + *k as f64 / 45.0)).count();
        assert!((25..=28).contains(&again), "then one a second until 30 s after it: {again}");
        assert!(!l.pose(0x3C, 200.0));
        assert!(l.pose(0x5DE24, 201.0), "back through the door: told again");
    }
}
