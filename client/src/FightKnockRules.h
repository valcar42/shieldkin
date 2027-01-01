#pragma once

#include "KnockHoldRules.h"

#include <cmath>
#include <cstdint>
#include <cstdlib>
#include <string>

// (r979) The server's knock-down of a foe it fights (`shieldkin.fight knock <form> <push> <x> <y> <z> <secs>`, server-rs fights.rs
// `shouted`: Unrelenting Force's third word). Outside the sim's region no ragdoll is streamed, so there is no pose to draw: the engine's own
// knock-down is asked for with a token force (he falls where the server has him, the same place on every screen; the push's distance is
// not shown), held down for the server's seconds, then told to get up. Tested by client/test/fight_knock_test.cpp. Engine-free.

namespace shieldkin::brawl::knock
{
	struct FightKnockWord
	{
		std::uint32_t form{ 0 };  // the server's load order
		float         push{ 0.0f };
		double        secs{ 0.0 };
	};

	// false: malformed (nothing is done). The seconds are bounded: a bad number never leaves an actor on the ground
	inline bool ParseFightKnock(const std::string& a_payload, FightKnockWord& a_out)
	{
		const char* p = a_payload.c_str();
		char*       end = nullptr;
		a_out.form = static_cast<std::uint32_t>(std::strtoul(p, &end, 16));
		if (end == p || a_out.form == 0) {
			return false;
		}
		float v[5]{};
		for (float& x : v) {
			p = end;
			x = std::strtof(p, &end);
			if (end == p || !std::isfinite(x)) {
				return false;
			}
		}
		a_out.push = v[0], a_out.secs = v[4];
		return a_out.push > 0.0f && a_out.secs > 0.0 && a_out.secs <= 15.0;
	}

	// Who is knocked down here: a server-run NPC in a game whose engine hook lifts its restraint for the call (VR). A player's body never is
	// (avatar-interactions.md C8), nor our own player; another game shows the stagger every game is told beside this word
	inline bool TakesFightKnock(bool a_hooked, bool a_serverRun, bool a_playersBody, bool a_player)
	{
		return a_hooked && a_serverRun && !a_playersBody && !a_player;
	}

	enum class FightStep
	{
		kAsk,      // ask the engine for the knock-down now
		kHold,     // asked or down: told "not still"
		kRelease,  // the server's seconds are over: told "still" until he is up
		kDone
	};
	constexpr double kFightAskWithin = 1.0;  // a copy that loads later than this after the word is shown standing: the fall is over
	constexpr double kFightUp = 6.0;         // the longest his get-up may keep the puppet off him

	// a_since: since the word came; a_secs: its seconds; a_ks: the engine's knock state; a_sinceAsk: since the last ask (< 0 never); a_reask: ReaskAfter
	inline FightStep StepFightKnock(double a_since, double a_secs, bool a_dead, int a_ks, double a_sinceAsk, double a_reask = kReask)
	{
		if (a_dead || a_since > a_secs + kFightUp) {
			return FightStep::kDone;
		}
		const bool down = Down(a_ks) || LeadIn(a_ks);
		if (a_since < a_secs) {
			if (down || (a_sinceAsk >= 0.0 && a_sinceAsk < a_reask)) {
				return FightStep::kHold;
			}
			return a_since <= kFightAskWithin ? FightStep::kAsk : (a_sinceAsk < 0.0 || a_ks == kNormal) ? FightStep::kDone : FightStep::kHold;
		}
		return a_sinceAsk < 0.0 || a_ks == kNormal ? FightStep::kDone : FightStep::kRelease;
	}
}
