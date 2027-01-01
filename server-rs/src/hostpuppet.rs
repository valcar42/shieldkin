//! Every story command is the server's to send, to every game alike.
//!
//! (mq-run round 331, r497, r966; r984: the end of it) The world host's own engine used to run the quest stage fragments (QF_), so the
//! server left the host out when it sent a stage's commands, and a handshake decided per game: the server's caps say `host_puppet`, the
//! game answers `shieldkin.delivery puppet` with `qf 1` (it drops the QF_ fragments of the server's quests) or `qf 0` (it runs them).
//! Every game since r760 drops them. Now nothing is asked of the answer: a game is sent every command, the host as a guest, at once
//! and whatever it says (`qf 0`, `ran`, or nothing at all). What is left here is the caps' word, which the client's drop still waits for
//! (client Quests.cpp `OnCaps`), and the log line of what a game said. Gone with it: SK_HOST_PUPPET, SK_SERVER_STARTS,
//! SK_FRAGMENT_PROVENANCE, the held commands.

/// The namespace and names of the game's words (client Quests.cpp `OnCaps`, Story.cpp's stage report).
pub const WORD_NS: &str = "shieldkin.delivery";
pub const WORD: &str = "puppet";
pub const RAN: &str = "ran";

/// The word in the caps (outbox.rs `caps`) that says the server sends every story command.
pub const CAP: &str = "host_puppet";

/// The caps a game is sent after its Welcome: `base` and the word.
pub fn caps(base: &str) -> String {
    format!("{base} {CAP}")
}

/// What a game said, for the log. (tools/linux/gym/scenes/host-puppet-helgen-release.toml reads the `qf 1` line.)
pub fn word_line(from: u16, name: &str, payload: &str) -> String {
    match (name, payload.split_whitespace().take(2).collect::<Vec<_>>().as_slice()) {
        (WORD, ["qf", "1"]) => format!("host puppet: #{from} answers `{payload}`: a puppet as the world host (it drops the server's quests' stage fragments; sent every command)"),
        (WORD, ["qf", "0"]) => format!("host puppet: #{from} answers `{payload}`: it says it runs the stage fragments itself: not heard, it is sent every command like every game"),
        (RAN, _) => format!("host puppet: #{from} says its engine ran `{payload}`: not heard, the server's record decides"),
        _ => format!("host puppet: #{from} said `{payload}`: not an answer (ignored)"),
    }
}

/// Is a story command not for game `id`? `owner`: the one game a command is routed to; `only`: an errand skipped for one player.
/// Who the world host is, is not asked.
pub fn not_for(id: u16, owner: Option<u16>, only: Option<u16>) -> bool {
    owner.or(only).is_some_and(|o| o != id)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_command_is_for_every_game_but_a_routed_or_a_single_players_one() {
        for id in [1, 2, 3] {
            assert!(!not_for(id, None, None), "#{id}");
            assert_eq!(not_for(id, Some(2), None), id != 2);
            assert_eq!(not_for(id, None, Some(3)), id != 3);
            assert_eq!(not_for(id, Some(2), Some(3)), id != 2, "the route comes first");
        }
    }

    #[test]
    fn the_caps_always_carry_the_word() {
        assert_eq!(caps("facts resume time"), "facts resume time host_puppet");
        assert!(caps("facts resume time").contains("resume"), "an old game reads `resume` by substring");
    }

    #[test]
    fn no_word_of_a_games_is_taken() {
        assert!(word_line(1, WORD, "qf 1").contains("answers `qf 1`: a puppet as the world host"));
        for (n, p) in [(WORD, "qf 0"), (RAN, "0003372B 0")] {
            assert!(word_line(1, n, p).contains("not heard"), "{n} {p}");
        }
        assert!(word_line(1, WORD, "").contains("ignored"));
    }
}
