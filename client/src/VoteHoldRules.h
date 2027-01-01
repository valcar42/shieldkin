#pragma once

// The slow vote hold's rules, the games' side (server-rs/src/pause.rs `slow`; docs/design/unpaused-menus.md "The vote hold"). Engine-free:
// any C++20 compiler tests it (client/test/vote_hold_test.cpp, run by tools/test/test_console_queue.py). Vote.cpp applies it.
//
// The server says `shieldkin.vote slow "<id> <factor> <in s> <out s> <tick>"` when the party's vote opens and `resume "<id> <secs> <tick>"`
// when it is decided. Between them this game's world (and its player's locomotion) runs at the factor through the engine's global time
// multiplier, ramped linearly in and out over the server's times, the screen dims slightly with it, activate and attack are not offered,
// and the vote's box does not pause the game. Head and hand tracking are the headset's and stay real time.

#include <algorithm>
#include <charconv>
#include <cstdint>
#include <optional>
#include <string_view>

namespace shieldkin::voteslow
{
	// A game whose resume never came (a lost connection with no reconnect) lets its hold go after this long: past the server's own
	// backstop (pause.rs MAX_HOLD, 120 s), so it never ends a hold the server still has.
	inline constexpr float kBackstopSecs = 135.0f;

	struct Slow
	{
		std::uint32_t id{};
		float         factor{ 1.0f };
		float         rampIn{};
		float         rampOut{};
		std::uint64_t tick{};
	};

	// `slow` "<id> <factor> <in s> <out s> <tick>" (the tick is optional for an older server); none when malformed. The numbers are
	// clamped as the server clamps them (pause.rs SlowCfg::clamped).
	inline std::optional<Slow> ParseSlow(std::string_view a_p)
	{
		Slow  s;
		float vals[3]{};
		auto  word = [&](std::string_view& a_rest) {
            while (!a_rest.empty() && a_rest.front() == ' ') {
                a_rest.remove_prefix(1);
            }
            const auto sp = a_rest.find(' ');
            const auto w = a_rest.substr(0, sp);
            a_rest = sp == std::string_view::npos ? std::string_view{} : a_rest.substr(sp);
            return w;
		};
		auto rest = a_p;
		const auto id = word(rest);
		if (std::from_chars(id.data(), id.data() + id.size(), s.id).ec != std::errc{} || s.id == 0) {
			return std::nullopt;
		}
		for (auto& v : vals) {
			const auto w = word(rest);
			if (w.empty() || std::from_chars(w.data(), w.data() + w.size(), v).ec != std::errc{}) {
				return std::nullopt;
			}
		}
		const auto t = word(rest);
		if (!t.empty()) {
			std::from_chars(t.data(), t.data() + t.size(), s.tick);
		}
		s.factor = std::clamp(vals[0], 0.02f, 1.0f);
		s.rampIn = std::clamp(vals[1], 0.0f, 5.0f);
		s.rampOut = std::clamp(vals[2], 0.0f, 5.0f);
		return s;
	}

	// The rate a_t seconds into a linear ramp from a_from to a_to over a_d seconds (the server's Warp::rate).
	inline float Ramp(float a_from, float a_to, float a_d, float a_t)
	{
		if (a_d <= 0.0f || a_t >= a_d) {
			return a_to;
		}
		return a_from + (a_to - a_from) * (std::max)(0.0f, a_t) / a_d;
	}

	// The dim's strength at a rate: none at full speed, a_strength ([Vote] HoldDim) at the factor, linear between (it fades with the ramps).
	inline float Dim(float a_rate, float a_factor, float a_strength)
	{
		if (a_strength <= 0.0f || a_factor >= 1.0f) {
			return 0.0f;
		}
		return a_strength * std::clamp((1.0f - a_rate) / (1.0f - a_factor), 0.0f, 1.0f);
	}

	// The hold's vignette ([Vote] HoldVignette; docs/re/TIMEMULT.md "The comfort vignette"): Skyrim VR's own comfort-mode pass darkens
	// each eye's image beyond a radius in the eye's normalized screen space, radius = kNoVignette + (size - kNoVignette) x strength (its
	// shader's input at 0x14132C613: kNoVignette = sqrt 2, the eye's corner, is none at all). The hold draws it at strength 1 with the
	// size set to VignetteRadius(a_strength): a_strength 0 is none, 1 the engine's own lightest comfort tunnel (fComfortModeVignetteSizeMin
	// 0.75) but never inside kMinVignetteRadius: 1.0 is the middle of each eye's edges, so only the corners darken and the field of view
	// is never narrowed (the comfort tunnel the brief rules out).
	inline constexpr float kNoVignette = 1.41421356f;
	inline constexpr float kLightestComfortSize = 0.75f;
	inline constexpr float kMinVignetteRadius = 1.0f;

	inline float VignetteRadius(float a_strength)
	{
		if (!(a_strength > 0.0f)) {
			return kNoVignette;
		}
		const float r = kNoVignette + (kLightestComfortSize - kNoVignette) * (std::min)(a_strength, 1.0f);
		return (std::max)(r, kMinVignetteRadius);
	}

	// What the comfort pass draws while the hold's vignette is on: the narrower of the engine's own (the player's comfort mode while
	// moving: its size x its strength) and ours, as (size, strength) for the pass; ours only when it is the narrower.
	struct VignettePass
	{
		float size;
		float strength;
		bool  ours;
	};
	inline VignettePass Vignette(float a_engineSize, float a_engineStrength, float a_ourRadius)
	{
		const float engine = kNoVignette + (a_engineSize - kNoVignette) * std::clamp(a_engineStrength, 0.0f, 1.0f);
		if (a_ourRadius < engine - 1e-4f) {
			return { a_ourRadius, 1.0f, true };
		}
		return { a_engineSize, a_engineStrength, false };
	}

	// Does a message box made now keep pausing the game for the vote? A hard pause (`pause`, or a slow hold this game shows as one with
	// [Experimental] VoteSlow off) does; an open ballot does unless a slow hold is on here (the server sends `slow` before the ballot).
	inline bool BoxPauses(bool a_hardPause, bool a_ballotOpen, bool a_slowHoldHere)
	{
		return a_hardPause || (a_ballotOpen && !a_slowHoldHere);
	}

	// The hard pause's guard (gate batch-1123-0903 / 1117, party-talk: `NPCs moved 1 of 2 (max 4-6 units)`): the vote's boxes pause the
	// game, but between two of them (our ballot answered and closed, the waiting box not up yet: 20-45 ms) and between the pause's arrival
	// and its box, the engine runs a frame or two, and an NPC its engine moves (a puppet's sandbox) moves in it. While a hard pause is on
	// here the engine's time runs at this rate under the boxes, so such a frame moves nothing; a slow hold drives the multiplier itself.
	// (The slow hold's floor, ParseSlow's 0.02: the engine's multiplier is never 0.)
	inline constexpr float kHardPauseRate = 0.02f;
	inline float HardPauseRate(bool a_hardPause, bool a_slowHoldHere)
	{
		return a_hardPause && !a_slowHoldHere ? kHardPauseRate : 1.0f;
	}

	// The hard pause's places are measured from the first whole replica pass on the held clock (Vote.cpp SettlePause): two passes after
	// the arrival (the one under way at the arrival may have sampled the clock before it stopped), or 0.5 s whatever the passes (a box
	// up before any pass ran: nothing has been drawn since, so the places taken then are the held ones).
	inline constexpr float kHoldSettleSecs = 0.5f;
	constexpr bool HoldInEffect(unsigned long long a_passesSince, float a_secsSince) { return a_passesSince >= 2 || a_secsSince >= kHoldSettleSecs; }

	// While a slow hold is on here our player is not offered what changes shared state (the server refuses it too): activate and attack.
	// Moving, looking, sneaking, the menus and the vote's box go on.
	inline bool Offered(bool a_slowHoldHere, bool a_isActivateOrAttack)
	{
		return !(a_slowHoldHere && a_isActivateOrAttack);
	}
}
