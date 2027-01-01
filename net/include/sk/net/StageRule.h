// How a game follows the server's quest ledger (docs/design/shared-story.md "Every game follows the ledger").
// Pure rules, no engine: the client (Quests.cpp) and the netbot's model of a save (tools/netbot) share them.
//
// Skyrim's SetStage never lowers the current stage (a lower stage runs if not yet done; GetStage keeps the higher one),
// and on a stage that's already done it does nothing. The server's model and ledger follow that rule (the ledger's last
// line per quest is the engine's current stage). So a game whose save is AHEAD of the ledger (its own played past, a
// ledger reached in another order) stays where it was, forever: every SetStage the server sends is skipped. The ledger is the authority, so the game moves its current-stage marker
// to the ledger's stage instead: no fragment runs (it ran, on the server and in this save's past), no journal entry is
// added, nothing is undone. The done flags of stages past it stay set: Skyrim can't un-run a stage, so a lowered
// quest keeps its GetStageDone history and only its current stage (GetStage, what topic and package conditions
// mostly read) follows the ledger.
#pragma once

#include <cstdint>
#include <optional>
#include <set>

namespace sk::net::stage
{
	// (r960, 12-22) Whether a quest runs, from the engine's own three facts: enabled, and neither still starting nor stopping. A game's world
	// report lists the quests this is true of, at stage 0 too. The report used CommonLib's TESQuest::IsRunning() before ("not stopping,
	// nothing to promote"), which is true of a stopped quest: every quest that had stopped stayed in each game's report at its last stage
	// (MQ101 at 1000 from m8ck-cave, whose saves have it stopped), a divergence that could not clear, and a quest running at stage 0 was left out.
	constexpr bool Running(bool a_enabled, bool a_starting, bool a_stopping)
	{
		return a_enabled && !a_starting && !a_stopping;
	}

	enum class Act : std::uint8_t
	{
		kNone,  // the game is at the ledger's stage
		kSet,   // SetStage: the stage hasn't run here, so the engine runs it (journal, done flag)
		kMark,  // the stage ran here already: SetStage would be skipped, so the current-stage marker is moved to it
	};

	// What a game does about the ledger's stage `a_want` of a quest it runs at `a_current`, `a_doneHere` saying whether
	// its save has already run `a_want`.
	constexpr Act Decide(std::uint16_t a_current, bool a_doneHere, std::uint16_t a_want)
	{
		if (a_current == a_want) {
			return Act::kNone;
		}
		return a_doneHere ? Act::kMark : Act::kSet;
	}

	// A quest this game keeps putting back after it reached the ledger's stage (its own engine restarts the quest or re-inits its stage:
	// Bjorn's 02012F92 at 0 again after each move to the ledger's 200, a SetStage refused and a mark 2 s later, every 3.5 s for a whole
	// leg; mq-run round 139) is followed until it has fallen back this many times from that ledger stage, then left where its engine has
	// it, logged once: the marker is not the stage's fragment, and re-marking a quest that does not keep it only churns its conditions.
	// A quest that never reached the stage here (behind, loading) is not counted.
	constexpr int kFollowEpisodes = 3;
	constexpr bool KeepFollowing(int a_fallbacks)
	{
		return a_fallbacks < kFollowEpisodes;
	}

	// (r1063, 12-26) Whether this game says which stage a quest stands at here (`shieldkin.stage shows`, server stageshown.rs): one that is not the
	// ledger's, once per value (a_last: the last said, by this word or by our engine's own report), and once more when it is the ledger's again.
	constexpr bool SaysShown(std::optional<std::uint16_t> a_last, std::uint16_t a_current, std::uint16_t a_ledger)
	{
		return a_current == a_ledger ? a_last.has_value() : a_last != a_current;
	}

	// (r1085, 12-27, [Experimental] StagePutBackNow) The server says a stage below the one this game shows: its own engine went past the story (or its
	// save did), and the server's word is the answer. Put back without the 1.5 s settle, SetStage's refusal taken after 0.3 s, not 2 s.
	constexpr bool PutBackNow(bool a_gate, std::uint16_t a_current, std::uint16_t a_ledger)
	{
		return a_gate && a_current > a_ledger;
	}

	// One quest in a save, as the engine keeps it: the current stage and every stage that has run. The netbot plays a
	// game's save with it; the unit tests check the rule against the engine's own SetStage behaviour.
	struct SaveQuest
	{
		std::uint16_t           current = 0;
		std::set<std::uint16_t> done;
		bool                    running = true;  // (the engine's enabled bit; the netbot's Quest.Stop clears it, a SetStage starts it again)

		// The engine's SetStage (SkyrimVR.exe 0x1403803D0): the current stage becomes the higher of the two, then the stage
		// runs unless it ran already. A lower stage runs and GetStage stays where it was (docs/re/AI.md 23).
		bool EngineSetStage(std::uint16_t a_stage)
		{
			running = true;
			current = current > a_stage ? current : a_stage;
			return done.insert(a_stage).second;
		}

		// Following the ledger (Decide): returns what was done.
		Act Follow(std::uint16_t a_want)
		{
			const auto act = Decide(current, done.contains(a_want), a_want);
			if (act == Act::kSet) {
				EngineSetStage(a_want);
				if (current != a_want) {
					current = a_want;  // (a lower stage ran but the engine kept the higher one: the next try marks it, Quests.cpp)
				}
			} else if (act == Act::kMark) {
				current = a_want;
			}
			return act;
		}
	};
}
