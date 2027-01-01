// The world clock's rate controller (sk/net/ClockSlew.h): a game whose engine runs its clock a few percent fast or slow
// still ends in step with the party's (inside Clock.cpp's 4 game-second deadband), and stays there through the server's
// re-anchoring pushes. The old pull-only controller is shown failing the same case (the gym's world-clock, batch-1109-2325).
#include <sk/net/ClockSlew.h>

#include <cassert>
#include <cmath>
#include <cstdio>

namespace
{
	constexpr double kDeadband = 4.0;  // Clock.cpp kDeadbandSecs

	struct Run
	{
		double lastErr{};
		double worstAfter{};  // the largest |err| after `settle` seconds
		double firstIn{ -1 }; // the first time |err| was inside the deadband and stayed there to the end
	};

	// One game following the party's clock for `secs` real seconds at 10 Hz (Clock.cpp's tick). `rate`: how fast this engine
	// really runs its clock for a given timescale (1.08: 8% fast). The party's clock is re-told every 5 s with a stamp up to
	// `jitter` real seconds stale (the network, the frame it lands on): the target jumps a little at each push.
	Run Follow(double a_rate, double a_err0, double a_secs, bool a_trim, double a_jitter = 0.03, double a_settle = 90.0)
	{
		const double scale = 20.0, dt = 0.1;
		sk::net::clockslew::Slew s;
		double party = 1000.0, ours = party - a_err0, target = party, set = scale;
		Run r;
		bool in = false;
		for (int i = 0; i * dt < a_secs; ++i) {
			const double t = i * dt;
			party += scale * dt;
			target += scale * dt;
			if (i % 50 == 0) {
				target = party - scale * a_jitter * ((i / 50) % 3);  // (a stamp 0, 1 or 2 jitters old)
			}
			ours += a_rate * set * dt;
			const double err = target - ours;
			const bool pull = std::abs(err) > kDeadband;
			set = a_trim ? s.Step(err, scale, dt) : (pull ? scale + err / sk::net::clockslew::kSlewSecs : scale);
			const double real = party - ours;
			if (t >= a_settle) {
				r.worstAfter = std::fmax(r.worstAfter, std::abs(real));
			}
			if (std::abs(real) <= kDeadband) {
				if (!in) {
					r.firstIn = t, in = true;
				}
			} else {
				in = false, r.firstIn = -1;
			}
			r.lastErr = real;
		}
		return r;
	}
}

int main()
{
	int n = 0;
	// 1. the gym's case: an engine 2.2% fast, the pull alone sits ~9 game seconds ahead for good (state "slewing", never "synced")
	{
		const auto old = Follow(1.022, 0.0, 240.0, false);
		assert(old.lastErr < -kDeadband && old.firstIn < 0);
		const auto now = Follow(1.022, 0.0, 240.0, true);
		assert(now.firstIn >= 0 && now.firstIn < 90.0 && now.worstAfter <= kDeadband);
		std::printf("  the gym's 2.2%% fast engine: pull-only %.1f s (never in step), with the trim in step from %.0f s\n", old.lastErr, now.firstIn);
		++n;
	}
	// 2. every engine rate from 8% slow to 10% fast, from a desync either way (Freya's 8 h console jump is a snap; what is left is a slew)
	int bad = 0;
	double slowest = 0.0;
	for (double rate : { 0.92, 0.96, 0.99, 1.0, 1.01, 1.04, 1.08, 1.10 }) {
		for (double err0 : { -60.0, -9.0, 0.0, 30.0, 110.0 }) {
			const auto r = Follow(rate, err0, 400.0, true, 0.03, 150.0);
			if (!(r.firstIn >= 0 && r.firstIn < 150.0 && r.worstAfter <= kDeadband)) {
				std::printf("FAIL rate %.2f err0 %.0f: in step from %.1f, worst after settling %.1f, last %.1f\n", rate, err0, r.firstIn, r.worstAfter, r.lastErr);
				++bad;
			}
			slowest = std::fmax(slowest, r.firstIn);
			++n;
		}
	}
	std::printf("  engines 8%% slow to 10%% fast, desyncs -60..+110 game s: every one in step, the slowest from %.0f s\n", slowest);
	if (bad) {
		return 1;
	}
	// 2b. the trim is kept across loads (the same engine): a later difference on a learned trim is in step within the pull's own time
	{
		sk::net::clockslew::Slew s;
		const double scale = 20.0, dt = 0.1, rate = 1.06;
		double party = 0.0, ours = 0.0, set = scale, firstIn = -1.0;
		for (int i = 0; i < 6000; ++i) {
			if (i == 3000) {
				ours = party - 40.0;  // (a load's own small difference, after the trim was learned)
			}
			party += scale * dt;
			ours += rate * set * dt;
			set = s.Step(party - ours, scale, dt);
			if (i > 3000 && firstIn < 0 && std::abs(party - ours) <= kDeadband) {
				firstIn = (i - 3000) * dt;
			}
		}
		assert(firstIn >= 0 && firstIn < 60.0 && std::abs(s.trim - (1.0 / rate - 1.0)) < 0.005);
		std::printf("  a learned trim (%.3f for a 6%% fast engine): a later 40 s difference in step after %.0f s\n", s.trim, firstIn);
		++n;
	}
	// 3. the trim is bounded, and a huge difference (a snap's business) teaches it nothing
	{
		sk::net::clockslew::Slew s;
		for (int i = 0; i < 1000; ++i) {
			s.Step(3000.0, 20.0, 0.1);
		}
		assert(s.trim == 0.0);
		for (int i = 0; i < 100000; ++i) {
			s.Step(100.0, 20.0, 0.1);
		}
		assert(std::abs(s.trim - sk::net::clockslew::kTrimMax) < 1e-9);
		const double w = s.Step(0.0, 20.0, 5.0);  // (a 5 s gap: at most kMaxStep integrated; no difference: no pull)
		assert(std::abs(w - 20.0 * (1.0 + sk::net::clockslew::kTrimMax)) < 1e-6);
		++n;
	}
	std::printf("clockslew: %d cases passed\n", n);
	return 0;
}
