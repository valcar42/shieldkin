#pragma once

// The engine-free rules of the ragdoll layer (docs/design/brawl.md): which actors may have a ragdoll put in the world by us
// (the budget, with hysteresis and rate limits), the frame governor that shrinks the budget when the game's frame rate falls,
// the self-check counters and the stats line, and the impulse event's wire form. No game types here: tested in
// client/test/BrawlTests.cpp.

#include <algorithm>
#include <array>
#include <cmath>
#include <cstdint>
#include <cstdio>
#include <cstring>
#include <optional>
#include <string>
#include <vector>

namespace ShieldKin::brawl
{
	struct Settings
	{
		int   maxActive{ 8 };        // most actors with a ragdoll put in the world by us
		int   minActive{ 2 };        // the governor never goes below this
		int   maxAddsPerFrame{ 1 };  // adds are rate-limited (an engine add with its pose snap is our most expensive call); removals never are
		float startDistance{ 1500.0f };  // game units: a candidate must be this close to be added
		float endDistance{ 2000.0f };    // an active actor stays until it is further than this (hysteresis)
		float holdSecs{ 1.0f };          // an active actor is not swapped out for a better one before this
		float swapMargin{ 0.7f };        // a candidate replaces the worst active one only if its score is below worst x margin
		float targetFps{ 0.0f };         // 0: take the measured rate after warmupSecs as the target
		float warmupSecs{ 30.0f };
		float ownBudgetMs{ 0.3f };
	};

	// One actor that could be active this frame (already checked valid by the game side: loaded, in our world, has a ragdoll).
	struct Candidate
	{
		std::uint32_t key{};         // the actor's handle (stable while the actor lives; a recycled handle is a new key)
		float         distance{};    // to the nearest real player in this game, game units
		bool          inCombat{};    // in combat with a player
		bool          touched{};     // hit, touched or grabbed in the last few seconds
		bool          inView{};      // in front of the HMD
	};

	// Lower is better.
	[[nodiscard]] constexpr float Score(const Candidate& a_c) noexcept
	{
		float s = a_c.distance;
		if (a_c.inCombat) {
			s *= 0.5f;
		}
		if (a_c.touched) {
			s *= 0.5f;
		}
		if (a_c.inView) {
			s *= 0.7f;
		}
		return s;
	}

	struct Active
	{
		std::uint32_t key{};
		float         activeSecs{};  // how long it has been active
	};

	struct Plan
	{
		std::vector<std::uint32_t> add;
		std::vector<std::uint32_t> remove;
	};

	// The budget. `a_active` are the actors we have active now that are still valid (invalid ones were already forgotten by the
	// caller, without an engine call); `a_candidates` every valid actor this frame, active or not. `a_max` is the governor's
	// current budget. Removals come first in the plan and are unlimited; adds are at most maxAddsPerFrame.
	[[nodiscard]] inline Plan Select(const std::vector<Candidate>& a_candidates, const std::vector<Active>& a_active, const Settings& a_s, int a_max)
	{
		Plan plan;
		a_max = (std::max)(0, a_max);
		auto find = [&](std::uint32_t k) -> const Candidate* {
			for (const auto& c : a_candidates) {
				if (c.key == k) {
					return &c;
				}
			}
			return nullptr;
		};

		// Keep the active ones still wanted (within endDistance), best first.
		struct Kept
		{
			std::uint32_t key;
			float         score;
			float         secs;
		};
		std::vector<Kept> kept;
		for (const auto& a : a_active) {
			const auto* c = find(a.key);
			if (!c || c->distance > a_s.endDistance) {
				plan.remove.push_back(a.key);  // gone from the candidates (the caller validated it this frame) or too far
				continue;
			}
			kept.push_back({ a.key, Score(*c), a.activeSecs });
		}
		std::sort(kept.begin(), kept.end(), [](const Kept& x, const Kept& y) { return x.score < y.score || (x.score == y.score && x.key < y.key); });
		while (static_cast<int>(kept.size()) > a_max) {  // the budget shrank: drop the worst
			plan.remove.push_back(kept.back().key);
			kept.pop_back();
		}

		// Candidates not active, within startDistance, best first.
		std::vector<std::pair<float, std::uint32_t>> fresh;
		for (const auto& c : a_candidates) {
			if (c.distance > a_s.startDistance) {
				continue;
			}
			const bool isActive = std::any_of(a_active.begin(), a_active.end(), [&](const Active& a) { return a.key == c.key; });
			if (!isActive) {
				fresh.emplace_back(Score(c), c.key);
			}
		}
		std::sort(fresh.begin(), fresh.end());

		int adds = 0;
		for (const auto& [score, key] : fresh) {
			if (adds >= a_s.maxAddsPerFrame) {
				break;
			}
			if (static_cast<int>(kept.size()) < a_max) {
				kept.push_back({ key, score, 0.0f });
				plan.add.push_back(key);
				++adds;
				continue;
			}
			// Full: swap with the worst kept one if clearly better and the worst has been held long enough.
			auto worst = std::max_element(kept.begin(), kept.end(), [](const Kept& x, const Kept& y) { return x.score < y.score; });
			if (worst == kept.end() || worst->secs < a_s.holdSecs || !(score < worst->score * a_s.swapMargin)) {
				break;  // fresh is sorted: no later candidate does better
			}
			plan.remove.push_back(worst->key);
			*worst = { key, score, 0.0f };
			plan.add.push_back(key);
			++adds;
		}
		return plan;
	}

	// The frame governor: the effective budget falls by one after lowSecs under 95% of the target rate and rises by one after
	// highSecs at or over it.
	class Governor
	{
	public:
		static constexpr float kLowSecs = 2.0f;
		static constexpr float kHighSecs = 10.0f;

		explicit Governor(const Settings& a_s) :
			_eff(a_s.maxActive) {}

		// a_fps: the game's measured rate (0 = unknown, ignored); a_dt: seconds since the last call.
		void Update(float a_fps, float a_dt, const Settings& a_s)
		{
			_age += a_dt;
			if (a_fps <= 0.0f) {
				return;
			}
			if (_target <= 0.0f) {
				if (a_s.targetFps > 0.0f) {
					_target = a_s.targetFps;
				} else if (_age >= a_s.warmupSecs) {
					_target = a_fps;
				} else {
					return;
				}
			}
			if (a_fps < _target * 0.95f) {
				_high = 0.0f;
				_low += a_dt;
				if (_low >= kLowSecs) {
					_low = 0.0f;
					_eff = (std::max)(a_s.minActive, _eff - 1);
				}
			} else {
				_low = 0.0f;
				_high += a_dt;
				if (_high >= kHighSecs) {
					_high = 0.0f;
					_eff = (std::min)(a_s.maxActive, _eff + 1);
				}
			}
			_eff = std::clamp(_eff, (std::min)(a_s.minActive, a_s.maxActive), a_s.maxActive);
		}

		void Reset(const Settings& a_s) { _eff = a_s.maxActive; }
		void Force(int a_eff) { _eff = a_eff; }
		[[nodiscard]] int   Effective() const noexcept { return _eff; }
		[[nodiscard]] float Target() const noexcept { return _target; }

	private:
		int   _eff;
		float _target{ 0.0f };
		float _age{ 0.0f };
		float _low{ 0.0f };
		float _high{ 0.0f };
	};

	// Our own time per frame: a window of the last 512 frames for p99 and max.
	class FrameTimes
	{
	public:
		void Add(std::uint32_t a_us)
		{
			_buf[_n % _buf.size()] = a_us;
			++_n;
			_max = (std::max)(_max, a_us);
		}
		[[nodiscard]] std::uint32_t P99() const
		{
			const std::size_t n = (std::min<std::size_t>)(_n, _buf.size());
			if (n == 0) {
				return 0;
			}
			std::array<std::uint32_t, 512> tmp{};
			std::copy_n(_buf.begin(), n, tmp.begin());
			const std::size_t idx = (std::min)(n - 1, (n * 99) / 100);
			std::nth_element(tmp.begin(), tmp.begin() + static_cast<std::ptrdiff_t>(idx), tmp.begin() + static_cast<std::ptrdiff_t>(n));
			return tmp[idx];
		}
		[[nodiscard]] std::uint32_t Max() const noexcept { return _max; }

	private:
		std::array<std::uint32_t, 512> _buf{};
		std::size_t                    _n{ 0 };
		std::uint32_t                  _max{ 0 };
	};

	// Totals since start (the stress harness diffs them). See docs/design/brawl.md "Teardown ordering self-check".
	struct Stats
	{
		std::uint64_t epoch{};           // world bumps
		std::uint64_t adds{};            // engine adds that put a ragdoll in the world
		std::uint64_t addFails{};        // engine add returned false
		std::uint64_t removes{};         // engine removes we made
		std::uint64_t lost{};            // entries forgotten without an engine call (world bump, invalid, unloaded)
		std::uint64_t lateLost{};        // of those: still active a frame after the actor stopped resolving
		std::uint64_t released{};        // handed to the engine (death, knockdown: the engine owns the ragdoll from then)
		std::uint64_t pre{};             // candidates whose ragdoll was already in the world when found (the engine's)
		std::uint64_t stale{};           // MUST be 0: an engine call on an entry that failed validation
		std::uint64_t orphan{};          // MUST be 0: one of our objects in a world that is no longer current
		std::uint64_t addWhileLoading{};  // MUST be 0
		std::uint64_t offThread{};       // MUST be 0
		std::uint64_t skippedFrames{};   // selection passes skipped after an over-budget frame
		std::uint64_t preDetach{};       // removed by us in the engine's DetachHavok, before its teardown (the L3 hook)
		std::uint64_t detachOffThread{};  // of those: the engine detached off the main thread (we still remove: the engine is doing the same)
		std::uint64_t snaps{};           // keyframed bodies snapped back to the animated pose (the engine's pose snap)
		std::uint64_t yields{};          // taken out because the behaviour turned a ragdoll controller on (P0a keeps live ragdolls keyframed)
		std::uint64_t readopted{};       // parked entries seen again in the current world
		std::uint64_t parked{};          // gauge: entries out of the current world, waiting for DetachHavok or to come back
		std::uint64_t drivenFrames{};    // driveToPose calls on our ragdolls given our gains (the drive hook)
		std::uint64_t contacts{};        // weapon contacts with our ragdoll bodies (the VR melee contact listeners)
		std::uint64_t hits{};            // engine hits on our active ragdolls with the hand near the body
		std::uint64_t impulses{};        // of those, applied to a body that was dynamic (driven by the rigid-body controller)
		std::uint64_t launches{};        // MUST be 0: an active actor launched (a body or the root over the limits); taken out at once
		float         maxBodyV{};        // fastest ragdoll body of an active actor since the last stats line, m/s
		float         maxRootUp{};
		float         maxPoseErr{};      // farthest ragdoll body from its bone (checked when a body is over 15 m/s), game units       // fastest upward root speed of an active actor since the last stats line, m/s
	};

	// A launch: what the user saw as "people flying to the sky" (brawl-S1-c). A ragdoll body faster than any swing or fall makes
	// it, or the actor's root rising faster than any jump. Havok metres per second.
	struct LaunchLimits
	{
		float bodyV{ 25.0f };   // a sprint is ~8, a hard swing's limb ~15, a long fall's terminal speed lands under this in a room
		float rootUp{ 8.0f };   // a jump is ~4 upward
	};

	[[nodiscard]] constexpr bool IsLaunch(float a_maxBodyV, float a_rootUp, const LaunchLimits& a_l = {}) noexcept
	{
		return a_maxBodyV > a_l.bodyV || a_rootUp > a_l.rootUp;
	}

	[[nodiscard]] inline std::string FormatStats(const Stats& a_s, int a_active, int a_max, int a_cand, std::uint32_t a_p99us, std::uint32_t a_maxUs, float a_fps)
	{
		char buf[768];
		std::snprintf(buf, sizeof(buf),
			"brawl: stats epoch=%llu active=%d/%d cand=%d adds=%llu addFails=%llu removes=%llu lost=%llu lateLost=%llu released=%llu "
			"pre=%llu stale=%llu orphan=%llu addWhileLoading=%llu offThread=%llu skipped=%llu preDetach=%llu detachOffThread=%llu snaps=%llu yields=%llu readopted=%llu parked=%llu driven=%llu contacts=%llu hits=%llu impulses=%llu launches=%llu maxBodyV=%.1f maxRootUp=%.1f maxPoseErr=%.0f ownP99us=%u ownMaxUs=%u fps=%.1f",
			static_cast<unsigned long long>(a_s.epoch), a_active, a_max, a_cand, static_cast<unsigned long long>(a_s.adds),
			static_cast<unsigned long long>(a_s.addFails), static_cast<unsigned long long>(a_s.removes), static_cast<unsigned long long>(a_s.lost),
			static_cast<unsigned long long>(a_s.lateLost), static_cast<unsigned long long>(a_s.released), static_cast<unsigned long long>(a_s.pre),
			static_cast<unsigned long long>(a_s.stale), static_cast<unsigned long long>(a_s.orphan), static_cast<unsigned long long>(a_s.addWhileLoading),
			static_cast<unsigned long long>(a_s.offThread), static_cast<unsigned long long>(a_s.skippedFrames),
			static_cast<unsigned long long>(a_s.preDetach), static_cast<unsigned long long>(a_s.detachOffThread), static_cast<unsigned long long>(a_s.snaps),
			static_cast<unsigned long long>(a_s.yields), static_cast<unsigned long long>(a_s.readopted), static_cast<unsigned long long>(a_s.parked),
			static_cast<unsigned long long>(a_s.drivenFrames), static_cast<unsigned long long>(a_s.contacts), static_cast<unsigned long long>(a_s.hits), static_cast<unsigned long long>(a_s.impulses), static_cast<unsigned long long>(a_s.launches), static_cast<double>(a_s.maxBodyV), static_cast<double>(a_s.maxRootUp), static_cast<double>(a_s.maxPoseErr), a_p99us, a_maxUs, static_cast<double>(a_fps));
		return buf;
	}

	// An impulse event (P0b/P1: replicated through the co-op hit path). 16 bytes on the wire, little-endian.
	enum class ImpulseKind : std::uint8_t
	{
		kHit = 0,
		kShove = 1,
		kGrabStart = 2,
		kGrabEnd = 3,
		kKnockdown = 4,
		kDeath = 5,
	};

	struct Impulse
	{
		std::uint32_t target{};      // NetId or FormID
		std::uint16_t attacker{};    // player id
		std::uint8_t  bone{};        // ragdoll body index
		ImpulseKind   kind{};
		float         impulse[3]{};  // N*s, world; quantised to 1/64, clamped to +-512
		float         point[3]{};    // metres from the bone body's centre; quantised to cm, clamped to +-1.27 m
	};

	inline constexpr std::size_t kImpulseBytes = 16;

	[[nodiscard]] inline std::array<std::uint8_t, kImpulseBytes> Encode(const Impulse& a_i)
	{
		std::array<std::uint8_t, kImpulseBytes> b{};
		auto put16 = [&](std::size_t o, std::int32_t v) {
			const auto u = static_cast<std::uint16_t>(static_cast<std::int16_t>(v));
			b[o] = static_cast<std::uint8_t>(u & 0xFF);
			b[o + 1] = static_cast<std::uint8_t>(u >> 8);
		};
		for (int k = 0; k < 4; ++k) {
			b[k] = static_cast<std::uint8_t>((a_i.target >> (8 * k)) & 0xFF);
		}
		b[4] = static_cast<std::uint8_t>(a_i.attacker & 0xFF);
		b[5] = static_cast<std::uint8_t>(a_i.attacker >> 8);
		b[6] = a_i.bone;
		b[7] = static_cast<std::uint8_t>(a_i.kind);
		for (int k = 0; k < 3; ++k) {
			put16(8 + 2 * static_cast<std::size_t>(k), static_cast<std::int32_t>(std::lround(std::clamp(a_i.impulse[k], -511.98f, 511.98f) * 64.0f)));
		}
		// The point: 3 x i8 centimetres would need 3 bytes; we have 2 left: pack x,y as i8 cm and drop z (the bone body's
		// local z is along the bone, where the impulse's point matters least). Kept simple until P1 needs better.
		b[14] = static_cast<std::uint8_t>(static_cast<std::int8_t>(std::lround(std::clamp(a_i.point[0], -1.27f, 1.27f) * 100.0f)));
		b[15] = static_cast<std::uint8_t>(static_cast<std::int8_t>(std::lround(std::clamp(a_i.point[1], -1.27f, 1.27f) * 100.0f)));
		return b;
	}

	[[nodiscard]] inline std::optional<Impulse> Decode(const std::uint8_t* a_b, std::size_t a_n)
	{
		if (!a_b || a_n < kImpulseBytes || a_b[7] > static_cast<std::uint8_t>(ImpulseKind::kDeath)) {
			return std::nullopt;
		}
		Impulse i;
		i.target = static_cast<std::uint32_t>(a_b[0]) | (static_cast<std::uint32_t>(a_b[1]) << 8) | (static_cast<std::uint32_t>(a_b[2]) << 16) |
		           (static_cast<std::uint32_t>(a_b[3]) << 24);
		i.attacker = static_cast<std::uint16_t>(a_b[4] | (a_b[5] << 8));
		i.bone = a_b[6];
		i.kind = static_cast<ImpulseKind>(a_b[7]);
		for (int k = 0; k < 3; ++k) {
			const auto o = 8 + 2 * static_cast<std::size_t>(k);
			const auto v = static_cast<std::int16_t>(static_cast<std::uint16_t>(a_b[o] | (a_b[o + 1] << 8)));
			i.impulse[k] = static_cast<float>(v) / 64.0f;
		}
		i.point[0] = static_cast<float>(static_cast<std::int8_t>(a_b[14])) / 100.0f;
		i.point[1] = static_cast<float>(static_cast<std::int8_t>(a_b[15])) / 100.0f;
		i.point[2] = 0.0f;
		return i;
	}
}
