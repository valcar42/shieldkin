#pragma once
// The world clock's rate controller (docs/design/world-clock.md; client/src/Clock.cpp), engine-free so it runs headless
// (net/tests/clockslew_test.cpp). A game follows the server's clock by setting its own timescale: the party's, plus a
// proportional pull (a difference is closed in about kSlewSecs real seconds), plus a learned trim.
//
// Why the trim: a game's engine does not advance its clock at exactly the timescale it is given (its frame pacing, its float
// game-days counter). With the pull alone, a game whose engine runs a fraction f fast settles where the pull just cancels
// it: err = -kSlewSecs * scale * f / (1 + f), never inside the deadband. The gym measured it (world-clock, batch-1109-0614,
// 1348 and 2325): all three games "slewing" for the whole scene at -8.7 to -33 game seconds (f = 2% to 8%), so the scene's
// clock_synced never held. The trim integrates the remaining difference into a rate correction (a fraction of the party's
// timescale) and drives the steady error to zero whatever this engine's own rate is.
#include <algorithm>
#include <cmath>

namespace sk::net::clockslew
{
	constexpr double kSlewSecs = 20.0;     // a difference is closed in about this many real seconds (the pull)
	constexpr double kTrimSecs = 30.0;     // the trim's integration time: with the pull, damped (zeta ~0.6)
	constexpr double kTrimBand = 45.0;     // game seconds: the most of a difference the trim learns from at once (a 10% engine's pull-only offset is 40; more is the pull's: no windup)
	constexpr double kTrimIgnore = 600.0;  // game seconds: a difference this large is a jump (a snap is coming), not a rate: the trim learns nothing from it
	constexpr double kTrimMax = 0.15;      // the most an engine's own rate is believed to be off (15%)
	constexpr double kMaxStep = 0.5;       // real seconds: a longer gap (a pause, a load) is not integrated

	struct Slew
	{
		double trim{};  // the learned correction: this game's engine runs (1 + trim) slower than it is told (negative: faster)

		// The timescale to set, given the difference now (`err`: game seconds the party's clock is ahead of ours; negative: we
		// are ahead), the party's timescale and the real seconds since the last step. The pull stays on inside the deadband too:
		// the trim alone is an undamped loop (it would swing through the deadband for good).
		double Step(double a_err, double a_scale, double a_dt)
		{
			const double dt = std::clamp(a_dt, 0.0, kMaxStep);
			if (std::abs(a_err) <= kTrimIgnore && a_scale > 0.0) {
				const double e = std::clamp(a_err, -kTrimBand, kTrimBand);
				trim = std::clamp(trim + e / (kSlewSecs * a_scale) * dt / kTrimSecs, -kTrimMax, kTrimMax);
			}
			const double base = a_scale * (1.0 + trim);
			const double want = base + a_err / kSlewSecs;
			return std::clamp(want, (std::max)(1.0, a_scale * 0.25), a_scale * 3.0);
		}
	};
}
