// The ledger-following rule (sk/net/StageRule.h): a game's quest stage ends where the server's ledger is, whether its
// save is behind the ledger, ahead of it, or has run the ledger's stage already. Asserts stay on in Release builds.
#undef NDEBUG
#include "sk/net/StageRule.h"

#include <cassert>
#include <cstdio>

using namespace sk::net::stage;

int main()
{
	// (r960) A quest runs: enabled, neither starting nor stopping. The client's report used "not stopping, nothing to promote" before, which
	// a stopped quest (not enabled) satisfies: MQ101 1000 from m8ck-cave was reported running in every game.
	assert(Running(true, false, false));
	assert(!Running(false, false, false));  // stopped: the old test said running
	assert(!Running(true, true, false) && !Running(false, false, true));
	{
		SaveQuest q;
		q.running = false;
		q.EngineSetStage(10);  // (the engine's SetStage starts a stopped quest)
		assert(q.running && q.current == 10);
	}

	// The rule itself.
	assert(Decide(30, true, 30) == Act::kNone);
	assert(Decide(5, false, 30) == Act::kSet);
	assert(Decide(30, true, 10) == Act::kMark);

	// A quest that keeps falling back after it was brought to the ledger's stage (Bjorn's 02012F92: 0 again after each 200, every 3.5 s):
	// followed kFollowEpisodes times, then left.
	{
		SaveQuest save;
		save.done.insert(200);
		int fallbacks = 0, follows = 0;
		bool reached = false;
		for (int cycle = 0; cycle < 50; ++cycle) {
			if (reached) {
				save.current = 0;  // (its own engine put it back)
				reached = false;
				++fallbacks;
			}
			if (!KeepFollowing(fallbacks)) {
				continue;
			}
			if (save.Follow(200) != Act::kNone) {
				++follows;
			}
			reached = save.current == 200;
			assert(reached);
		}
		assert(follows == kFollowEpisodes);  // (the first, then one after each of the first two fall-backs)
		assert(KeepFollowing(0) && !KeepFollowing(kFollowEpisodes));
	}

	// (r1063) What a game says of the stage it shows (batch-1226-0417, MQ105): its own engine's 90 went as its report; nothing more while it
	// stands there, one word when it is the ledger's 82 again, and none after. One no report told is said once. At the ledger's: silent.
	{
		std::optional<std::uint16_t> last = 90;
		assert(!SaysShown(last, 90, 82));
		assert(SaysShown(last, 82, 82));
		last.reset();
		assert(!SaysShown(last, 82, 82));
		assert(SaysShown(last, 90, 82) && SaysShown(std::uint16_t{ 85 }, 90, 82));
	}

	// The engine's SetStage (SkyrimVR.exe 0x1403803D0): the current stage never goes down. A lower stage not yet done runs
	// (done flag) and GetStage stays; a done one does nothing.
	{
		SaveQuest save;
		for (std::uint16_t s : { 3, 5, 10, 15, 20, 30 }) {
			save.EngineSetStage(s);
		}
		assert(!save.EngineSetStage(10) && save.current == 30);
		assert(save.EngineSetStage(25) && save.current == 30 && save.done.contains(25));
	}

	// MQ102A / MQ102 at Riverwood (gym batch-1120-1115): the party at 60 (Alvor's talk), a player leaving Riverwood runs
	// MQ102PlayerScript.OnLocationChange: SetStage(55) on MQ102A, SetStage(50) on MQ102. Every game ran them and read 60.
	// The server's ledger says 55 then 60 again (main.rs restate_current): a game following it stays at 60, nothing marked.
	{
		SaveQuest save;
		for (std::uint16_t s : { 35, 40, 52, 60 }) {
			save.EngineSetStage(s);
		}
		assert(save.Follow(55) == Act::kSet && save.done.contains(55));  // the server's 55: run here
		save.current = 60;                                                // (the engine kept 60)
		assert(save.Follow(60) == Act::kNone && save.current == 60);      // the ledger's restated 60: already there
	}

	// A save AHEAD of the ledger (its own played past): the marker follows the ledger, nothing re-run.
	{
		SaveQuest save;
		save.EngineSetStage(130);
		assert(save.Follow(50) == Act::kSet && save.current == 50 && save.done.contains(50));
		assert(save.Follow(130) == Act::kMark && save.current == 130);
	}

	// A save behind the ledger: the stage runs (journal, done flag), as before.
	{
		SaveQuest save;
		save.EngineSetStage(10);
		assert(save.Follow(20) == Act::kSet && save.current == 20 && save.done.contains(20));
		assert(save.Follow(20) == Act::kNone);
	}

	// (r1085) A game past the server (build 472: MS13 40 set here, the server at 0) is put back at its word; one behind it settles as before.
	{
		static_assert(PutBackNow(true, 40, 0) && !PutBackNow(false, 40, 0));
		static_assert(!PutBackNow(true, 40, 50) && !PutBackNow(true, 40, 40));
		SaveQuest save;
		save.EngineSetStage(40);
		assert(save.Follow(0) == Act::kSet && save.current == 0);
		// the server's own 40 or 50 later still lands
		assert(save.Follow(40) == Act::kMark && save.current == 40);
		assert(save.Follow(50) == Act::kSet && save.current == 50);
	}

	// Any ledger history, any save: after following the ledger's latest stage the game is at it.
	for (std::uint16_t ledger = 0; ledger < 12; ++ledger) {
		for (unsigned mask = 0; mask < (1u << 6); ++mask) {
			SaveQuest save;
			for (std::uint16_t s = 0; s < 6; ++s) {
				if (mask & (1u << s)) {
					save.EngineSetStage(s * 2);
				}
			}
			save.Follow(ledger);
			assert(save.current == ledger);
			assert(save.Follow(ledger) == Act::kNone);
		}
	}

	std::printf("stagerule: all passed\n");
	return 0;
}
