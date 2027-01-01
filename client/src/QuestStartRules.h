#pragma once
// A quest the server runs that this game's engine will not start (client/src/Quests.cpp RetryStarts, `[Experimental] QuestStartRelax`).
// Setting a stage of a quest that is not running starts it, and the engine refuses the start when a non-optional alias can't fill here.
// mq-run round 81, leg 0 (batch-1128-1516/05383820): Bjorn's game never started MQ101DragonAttack 000D0593 in 30 minutes: its unique
// archers' aliases (146, 147, 154) had no reference at stage 5, and from stage 103 on the server's own fragment had disabled the forced
// TowerCollision 0010757D (alias 159, no AllowDisabled), so its start could never succeed again. The server decided the quest runs; the
// game's mirror must follow it, not its own fill rules. After kRelaxAfterTries refused sets, the blocking aliases are made optional in
// this game only (the engine then starts the quest with them empty), and their flags are put back once it runs. Engine-free so
// client/test/quest_start_rules_test.cpp checks it.

namespace shieldkin::queststart
{
	constexpr int kRelaxAfterTries = 2;  // (the first set plus one retry, 3 s apart: a fill that only needed a moment had it)

	// Whether to make this quest's blocking aliases optional now: the gate is on, the server runs the story (its stage is what we set),
	// the engine has refused the start kRelaxAfterTries times, something blocks it, and it was not relaxed already.
	constexpr bool RelaxNow(bool a_gate, bool a_serverRuns, int a_tries, int a_blockers, bool a_relaxed)
	{
		return a_gate && a_serverRuns && a_tries >= kRelaxAfterTries && a_blockers > 0 && !a_relaxed;
	}

	// The alias flags to put back once the quest runs here (or the entry is dropped): the optional bit is cleared only where we set it.
	constexpr unsigned Restored(unsigned a_flags, unsigned a_optionalBit, bool a_weSetIt)
	{
		return a_weSetIt ? (a_flags & ~a_optionalBit) : a_flags;
	}
}
