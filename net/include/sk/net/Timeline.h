#pragma once

// One timeline for the session (docs/design/delivery.md "The timeline"). The server's clock is the reference: seconds since
// it started, counted in 45 Hz ticks (the pose rate, sk::net::kPoseHz). Every game estimates the offset of its own steady
// clock from the server's with NTP-style pings (kTimeSync, ~1 Hz) and stamps what it sends with server ticks, so a pose, an
// NPC snapshot, an event and a fact from any game can be put in one order: (tick, sender, seq).
//
// Estimation, the usual way:
//   - a sample is (t0 local send, ts server stamp, t1 local receive); rtt = t1 - t0, offset = ts - (t0 + t1) / 2. Its error is
//     at most rtt / 2 (the asymmetry), so the lowest-rtt samples are the best: keep the last kWindow, take the median offset of
//     the quarter with the lowest rtt (a queueing spike makes a sample slow, never fast).
//   - while the window fills (the first kWindow pings, sent at 5 Hz) the offset follows the estimate; after that it is slewed toward
//     it at kSlew seconds per second (no visible jump), and stepped only when it is off by more than kStep.
//   - drift (the two crystals disagree by ~10-100 ppm, ~0.1 ms a second at worst) is absorbed by the continuous slewing.
//   - ServerNow() is monotonic: a step backwards holds the clock until it catches up instead of going back.

#include <algorithm>
#include <array>
#include <cmath>
#include <cstdint>
#include <vector>

namespace sk::net::timeline
{
	inline constexpr double kHz = 45.0;        // ticks per second (the pose rate)
	inline constexpr std::size_t kWindow = 16;  // samples kept
	inline constexpr double kSlew = 0.005;     // offset corrected at most 5 ms per second ...
	inline constexpr double kStep = 0.250;     // ... unless it is off by more than this: then it jumps
	inline constexpr double kMaxRtt = 2.0;     // a sample slower than this says nothing useful

	inline std::uint32_t ToTick(double a_seconds) { return a_seconds <= 0.0 ? 0u : static_cast<std::uint32_t>(a_seconds * kHz); }
	inline double ToSeconds(std::uint32_t a_tick) { return a_tick / kHz; }

	class ClockSync
	{
	public:
		// One ping's answer: t0 when sent and t1 when the answer came (local seconds), ts the server's time in it.
		void AddSample(double a_t0, double a_ts, double a_t1)
		{
			const double rtt = a_t1 - a_t0;
			if (!(rtt >= 0.0) || rtt > kMaxRtt) {
				return;
			}
			_samples[_next % kWindow] = { a_ts - (a_t0 + a_t1) * 0.5, rtt };
			++_next;
			_target = Estimate();
			if (!_synced || std::fabs(_target - _offset) > kStep) {
				_offset = _target;
				++_steps;
			} else if (_next <= kWindow) {
				_offset = _target;  // warming up (the first kWindow pings, ~3 s at 5 Hz): follow the estimate as it improves (monotonic still)
			}
			_synced = true;
		}

		// The server's time now, by this game's clock (seconds since the server started). Monotonic.
		double ServerNow(double a_local)
		{
			if (!_synced) {
				return 0.0;
			}
			if (_haveLast) {
				const double dt = (std::max)(0.0, a_local - _lastLocal);
				_offset += std::clamp(_target - _offset, -kSlew * dt, kSlew * dt);
			}
			_lastLocal = a_local;
			_haveLast = true;
			const double t = a_local + _offset;
			_lastOut = (std::max)(_lastOut, t);
			return _lastOut;
		}

		std::uint32_t Tick(double a_local) { return ToTick(ServerNow(a_local)); }

		// A new session (another server, or the same one restarted): its timeline starts afresh.
		void Reset() { *this = ClockSync{}; }

		[[nodiscard]] bool   Synced() const { return _synced; }
		[[nodiscard]] double Offset() const { return _offset; }
		[[nodiscard]] double Target() const { return _target; }
		[[nodiscard]] double BestRtt() const
		{
			double best = kMaxRtt;
			for (std::size_t i = 0; i < (std::min)(_next, kWindow); ++i) {
				best = (std::min)(best, _samples[i].rtt);
			}
			return best;
		}
		[[nodiscard]] std::size_t Steps() const { return _steps; }
		[[nodiscard]] std::size_t Samples() const { return _next; }
		// How often to ping: fast until the window is full (a good estimate in ~3 s), then once a second (drift).
		[[nodiscard]] double PingInterval() const { return _next < kWindow ? 0.2 : 1.0; }

	private:
		struct Sample
		{
			double offset{}, rtt{};
		};

		double Estimate() const
		{
			const std::size_t n = (std::min)(_next, kWindow);
			std::vector<Sample> s(_samples.begin(), _samples.begin() + static_cast<std::ptrdiff_t>(n));
			std::sort(s.begin(), s.end(), [](const Sample& a, const Sample& b) { return a.rtt < b.rtt; });
			s.resize((std::max<std::size_t>)(1, n / 4));
			std::sort(s.begin(), s.end(), [](const Sample& a, const Sample& b) { return a.offset < b.offset; });
			return s[s.size() / 2].offset;
		}

		std::array<Sample, kWindow> _samples{};
		std::size_t                 _next{ 0 }, _steps{ 0 };
		double                      _offset{ 0.0 }, _target{ 0.0 }, _lastLocal{ 0.0 }, _lastOut{ 0.0 };
		bool                        _synced{ false }, _haveLast{ false };
	};

	// A per-sender sequence number for what a game sends (events and facts): with the tick it makes a total order.
	struct Stamp
	{
		std::uint32_t tick{};  // server tick it happened at (0: not stamped, an old sender or the gate off)
		std::uint32_t seq{};   // the sender's own counter, from 1
	};

	// (tick, sender, seq): the order every game applies stamped messages in.
	inline bool Before(const Stamp& a_a, std::uint16_t a_senderA, const Stamp& a_b, std::uint16_t a_senderB)
	{
		if (a_a.tick != a_b.tick) {
			return a_a.tick < a_b.tick;
		}
		if (a_senderA != a_senderB) {
			return a_senderA < a_senderB;
		}
		return a_a.seq < a_b.seq;
	}
}
