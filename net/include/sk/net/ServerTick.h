#pragma once

// (round 447) The games follow the server's one clock (server-rs/src/tickclock.rs: a 54 Hz tick counter only the server's main loop
// advances; every rule's time, game time included, is a function of it). Pure logic, no engine: host-tested by
// net/tests/server_tick_test.cpp (tools/test/test_server_tick.py).
//
// The estimator. A kTimeSync answer from a new server carries the tick it had run when it answered (bytes 18..26; an old server's
// answer has no tick: then nothing here is fed and the game behaves as before). The server's tick t covers the stretch from when it
// ran to when tick t + 1 runs, so a sample's server reading is (t + 0.5) / 54 seconds. Each sample (local send t0, that reading,
// local receive t1) goes into a timeline::ClockSync, the same NTP-style filter the pose timeline uses: of the last 16 samples the
// median offset of the quarter with the lowest round trip (a queueing spike makes a sample slow, never fast), followed while the
// window fills, then slewed at most 5 ms a second, stepped when 250 ms off; ServerNow never runs backwards within one server's life.
// A server restart (or another server) shows as a sample whose offset is more than kResetSecs from the estimate (a sample's own
// error is at most its round trip / 2 <= 1 s, ClockSync drops slower ones): the estimator starts afresh on it, since keeping the
// old window would hold the clock at the old server's tick for good.
//
// Game time from the tick. The server's world clock (server-rs/src/clock.rs) says `days` held at tick T; while it runs, its
// reading at tick t is days + (t - T) / 54 * scale / 86400 (`WorldClock::reading` at `ServerClock::unix()` = epoch + t / 54). A game
// computes the same function of its estimate of the server's tick, so every game shows the same time of day for the same server
// tick, whenever it joined and whatever its latency, instead of counting from when the message arrived.

#include "sk/net/Timeline.h"

#include <cmath>
#include <cstdint>

namespace sk::net::servertick
{
	inline constexpr double kHz = 54.0;           // server-rs tickclock::TICK_HZ
	inline constexpr double kResetSecs = 2.0;     // a sample this far from the estimate is another server's life

	// The seconds of server tick `a_tick` (tickclock::secs).
	inline double Secs(double a_tick) { return a_tick / kHz; }

	// The server's world-clock reading (game days passed) at server time `a_serverSecs`, given that it read `a_days` at tick `a_tick`
	// with timescale `a_scale` (clock.rs `reading` while the clock runs).
	inline double DaysAt(double a_days, std::uint64_t a_tick, double a_scale, double a_serverSecs)
	{
		return a_days + (a_serverSecs - Secs(static_cast<double>(a_tick))) * a_scale / 86400.0;
	}

	// The party's clock now, as a game follows it: by the server's tick when the message said its tick and this game has an estimate
	// of the server's (`a_follow`: the [Experimental] ServerTick gate), else by the time since the message arrived (as before the
	// one clock: an old server, the gate off, or no sync answer yet).
	inline double TargetDays(double a_days, double a_scale, bool a_hasTick, std::uint64_t a_tick, bool a_follow, bool a_synced, double a_serverSecs,
		double a_secsSinceArrival)
	{
		if (a_hasTick && a_follow && a_synced) {
			return DaysAt(a_days, a_tick, a_scale, a_serverSecs);
		}
		return a_days + a_secsSinceArrival * a_scale / 86400.0;
	}

	class TickClock
	{
	public:
		// One answer: t0 when this game sent the ping, t1 when the answer came (local seconds), `a_tick` the server's tick in it.
		void AddSample(double a_t0, std::uint64_t a_tick, double a_t1)
		{
			const double ts = Secs(static_cast<double>(a_tick) + 0.5);
			const double rtt = a_t1 - a_t0;
			if (!(rtt >= 0.0) || rtt > timeline::kMaxRtt) {
				return;
			}
			a_t0 *= _scale;  // (r645: the filter runs on this game's clock at the server's pace; x 1 is exact)
			a_t1 *= _scale;
			if (_sync.Synced() && std::fabs((ts - (a_t0 + a_t1) * 0.5) - _sync.Target()) > kResetSecs) {
				_sync.Reset();  // the server restarted (or this is another one): its clock starts afresh
				++_resets;
			}
			_sync.AddSample(a_t0, ts, a_t1);
		}

		// The server's time now (seconds of its ticks), by this game's clock `a_local`; 0 before the first answer. Monotonic within a
		// server's life.
		double ServerSeconds(double a_local) { return _sync.ServerNow(a_local * _scale); }

		// (r645) The server's time scale (`shieldkin.speed scale`, a gym FAST RUN: its seconds run N a real second). The filter assumes the
		// two clocks run at one rate (it slews 5 ms a second and resets past kResetSecs), so it runs on this game's clock times N; a new
		// scale starts it afresh. 1 (the default) is today's estimator, unchanged.
		void SetScale(double a_scale)
		{
			const double n = (a_scale >= 1.0 && a_scale <= 8.0) ? a_scale : 1.0;
			if (n != _scale) {
				_scale = n;
				Reset();
			}
		}
		[[nodiscard]] double Scale() const { return _scale; }

		// The server's tick now (whole ticks).
		std::uint64_t ServerTick(double a_local)
		{
			const double s = ServerSeconds(a_local);
			return s <= 0.0 ? 0 : static_cast<std::uint64_t>(s * kHz);
		}

		// A new session: forget the old server's timeline.
		void Reset()
		{
			_sync.Reset();
			++_resets;
		}

		[[nodiscard]] bool        Synced() const { return _sync.Synced(); }
		[[nodiscard]] std::size_t Resets() const { return _resets; }
		[[nodiscard]] std::size_t Samples() const { return _sync.Samples(); }
		// How often to ping: fast until the window is full, then once a second (ClockSync's).
		[[nodiscard]] double PingInterval() const { return _sync.PingInterval(); }

	private:
		timeline::ClockSync _sync;
		std::size_t         _resets{ 0 };
		double              _scale{ 1.0 };
	};
}
