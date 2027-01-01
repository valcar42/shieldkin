#pragma once

// The world's own time as a game sees it while the party votes: the wall clock warped by every vote hold, exactly as the server warps
// its own (server-rs/src/pause.rs `Warp`, `Pauser::open`/`close`). Engine-free; tested by net/tests/interp_test.cpp (case 8).
//
// Why: the server stamps its sim NPCs' batches with the world's time (simhost.rs: `encode_npc_batch(world_time x 45)`), held under the
// vote pause `all` and at the factor under `slow`. A replica's SnapshotBuffer renders on the clock it is given; given the wall clock it
// ran past the newest snapshot during the hold and extrapolated the NPC's last walk (up to kMaxExtrapolate), so a walking NPC moved during
// every hold (party-talk, batch-1122-0251/86cea94c: Delphine on her sandbox, 81 units in the host's and Bjorn's games), and after it the
// buffer stayed the hold's length ahead of the newest snapshot (extrapolate, hold, extrapolate) until its 1% clock ease caught up.
// Given this clock, the replica stands still while the world is held, moves at the factor while it is slowed, and goes on after it from
// where it stood, on every screen.
//
// A game starts a hold when the server's `pause <id> all` or `slow <id> ...` arrives and ends it at that id's `resume`: the server
// stops (or slows) its world when it sends the first and goes on when it sends the second, so the hold here lasts what it lasted there
// (the messages' latencies cancel). Holds overlap as the server's do: the world goes on when the last one ends. A hold whose resume
// never comes is let go after kBackstopSecs (past the server's own backstop, pause.rs MAX_HOLD 120 s).

#include <algorithm>
#include <cstdint>
#include <map>

namespace sk::net
{
	// pause.rs Warp: from atWall (where it was atWorld) the rate goes linearly from r0 to r1 over d seconds, then stays at r1. Exact.
	struct Warp
	{
		double atWall{ 0.0 };
		double atWorld{ 0.0 };
		double r0{ 1.0 };
		double r1{ 1.0 };
		double d{ 0.0 };

		[[nodiscard]] double World(double a_wall) const
		{
			const double x = (std::max)(0.0, a_wall - atWall);
			if (d <= 0.0) {
				return atWorld + r1 * x;
			}
			if (x < d) {
				return atWorld + r0 * x + (r1 - r0) * x * x / (2.0 * d);
			}
			return atWorld + (r0 + r1) * d / 2.0 + r1 * (x - d);
		}

		[[nodiscard]] double Rate(double a_wall) const
		{
			const double x = (std::max)(0.0, a_wall - atWall);
			if (d <= 0.0 || x >= d) {
				return r1;
			}
			return r0 + (r1 - r0) * x / d;
		}

		// From a_wall on, ramp from the rate now to a_to over a_d seconds.
		void Ramp(double a_wall, double a_to, double a_d)
		{
			const double w = (std::max)(a_wall, atWall);
			*this = Warp{ w, World(w), Rate(w), a_to, (std::max)(0.0, a_d) };
		}
	};

	class WorldClock
	{
	public:
		static constexpr double kBackstopSecs = 135.0;

		// The server's `pause <id> all` (a_factor 0, a_rampIn 0) or `slow <id> <factor> <in> <out>`: the world holds from a_wall. A
		// repeat of a standing id (a rejoin's replay) changes nothing; a second id while one stands keeps the first one's rate (pause.rs).
		void Hold(std::uint32_t a_id, double a_wall, double a_factor, double a_rampIn, double a_rampOut)
		{
			Backstop(a_wall);
			if (_holds.contains(a_id)) {
				return;
			}
			if (_holds.empty()) {
				_warp.Ramp(a_wall, std::clamp(a_factor, 0.0, 1.0), a_rampIn);
				_rampOut = a_rampOut;
			}
			_holds.emplace(a_id, a_wall);
		}

		// That id's `resume`: when it was the last hold, the world goes back to full speed (over the slow hold's ramp out).
		void Release(std::uint32_t a_id, double a_wall)
		{
			Backstop(a_wall);
			if (_holds.erase(a_id) && _holds.empty()) {
				_warp.Ramp(a_wall, 1.0, _rampOut);
			}
		}

		// The world's seconds at a_wall (non-decreasing for a non-decreasing a_wall): the replicas' clock.
		[[nodiscard]] double Now(double a_wall)
		{
			Backstop(a_wall);
			return _warp.World(a_wall);
		}

		[[nodiscard]] bool Held() const { return !_holds.empty(); }
		[[nodiscard]] double Lost(double a_wall) const { return a_wall - _warp.World(a_wall); }

	private:
		void Backstop(double a_wall)
		{
			if (_holds.empty()) {
				return;
			}
			double first = a_wall;
			for (const auto& [id, at] : _holds) {
				first = (std::min)(first, at);
			}
			if (a_wall - first > kBackstopSecs) {
				_holds.clear();
				_warp.Ramp(first + kBackstopSecs, 1.0, _rampOut);
			}
		}

		Warp                              _warp{};
		double                            _rampOut{ 0.0 };
		std::map<std::uint32_t, double>   _holds;  // id -> the wall second it began
	};
}
