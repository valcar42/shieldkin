#pragma once
// Ragdoll round 40 (docs/design/ragdoll.md "Round 40"; gate [Experimental] GymCapture, a capture run's only): the picture's own
// clock for the review videos. x11grab stamps each window's first frame with the wall clock and that stamp wanders by +-0.5 s
// between windows (round 39: the host "trailing by 0.15-0.25 s" was the stamp, not a desync), so cross-screen timing could not be
// judged from the composites. Each game dims its picture for kLenMs at every whole kPeriodMs of the PC's wall clock (the three games
// run on one PC: one clock); tools/linux/gym/composite.py finds the dips in each window's frames and puts its start on them
// (MARK_PERIOD_S, MARK_LEN_S there: keep them equal). Engine-free; client/test/sync_mark_test.cpp.
#include <cstdint>

namespace shieldkin::syncmark
{
	constexpr std::int64_t kPeriodMs = 15000;
	constexpr std::int64_t kLenMs = 120;
	constexpr float        kStrength = 1.0f;  // the desaturate modifier's full strength: brightness 0.6 (a 40% dip in the picture)

	// The mark's number when the wall clock (ms since the epoch) is inside a mark, else -1.
	inline std::int64_t MarkAt(std::int64_t a_epochMs)
	{
		if (a_epochMs < 0) {
			return -1;
		}
		return a_epochMs % kPeriodMs < kLenMs ? a_epochMs / kPeriodMs : -1;
	}

	// What to do this frame: 1 start the dim, -1 stop it, 0 nothing. `a_on` whether our dim is up; `a_busy` another dim of the same
	// modifier is up (the vote's slow hold): no mark then, and ours is stopped.
	inline int Step(std::int64_t a_epochMs, bool a_on, bool a_busy)
	{
		const bool want = !a_busy && MarkAt(a_epochMs) >= 0;
		return want == a_on ? 0 : (want ? 1 : -1);
	}
}
