#pragma once
// A blow on another player's body is never an assault (docs/design/avatar-interactions.md: bodies are players, not NPCs; no crime witness).
// Engine-free so client/test/assault_rules_test.cpp runs it headless.
//
// What the engine does (SkyrimVR.exe 1.4.15, docs/re/AI.md 19.4-19.5): a hit's victim's turn `Character::sub_140628...` 0x140631470
// (SE 37672) reports the blow as an assault through the alarm core `Character::sub_1405DE870` 0x1405E6EC0 (SE 36430): a crime of type 3 in the
// victim's crime faction, which a guard witness replaces with its own (a body's base is a copy of the farmer 00106A61: crime faction
// 000522B6, which does not ignore assault; Whiterun's guards made it CrimeFactionWhiterun's 40, batch-1123-1435 stall-mq104-70-kill), and the
// Story Manager's "Assault" event (WIAssaultRemember). The refused hit (Harm.cpp, HandleHit's callers) is not enough: the victim's turn has
// two more callers, the main thread's task queue (0x1405CF480 task 0x62) and GrabActorEffect's update (0x14054D680), and the alarm core
// is reached from SendAssaultAlarm 0x1405E6E60 too (the Papyrus native among its callers). These are all the calls of each (Ghidra refs).
#include <array>
#include <cstddef>
#include <cstdint>

namespace shieldkin::assault
{
	// the image offsets (from 0x140000000) of the two functions and of every call to them
	inline constexpr std::uintptr_t                kVictimTurn = 0x631470;
	inline constexpr std::array<std::uintptr_t, 3> kVictimTurnSites{ 0x6300D2, 0x5D136D, 0x54D824 };  // HandleHit, the task queue, GrabActorEffect
	inline constexpr std::uintptr_t                kAlarm = 0x5E6EC0;
	inline constexpr std::array<std::uintptr_t, 5> kAlarmSites{ 0x6318A5, 0x63193E, 0x6319B5, 0x631AAC, 0x5E6EA6 };  // the victim's turn x4, SendAssaultAlarm

	// Whether the engine's victim's turn / assault alarm runs for this pair. A player's body is the person, whose own game is the only
	// place a reaction to them belongs: a body struck by anyone (our player, an NPC, another body) is never a victim here, and a body is
	// never an assailant here (its blows are the real player's, decided in that player's game and by the server).
	constexpr bool Runs(bool a_victimIsBody, bool a_attackerIsBody)
	{
		return !a_victimIsBody && !a_attackerIsBody;
	}

	// ([Experimental] NoUndrawnAssault) Whether our own player's hit on an NPC is a body bump, not a blow: at HandleHit (site 0 only), on an
	// NPC not already hostile to it, ALL of: nothing drawn (no weapon, no fists, no spell in hand: a punch and a cast both need the hands
	// drawn), no attack under way, no weapon in the hit (the victim's turn's weapon argument null: a swing, a bow, a thrown weapon carry
	// one), no shout of ours (voice recovery 0: a shout has its recovery from the moment it is cast), and the two of them in contact
	// (within kBumpReach, feet to feet: their bodies' capsules touching while one walks into the other). Then its victim's turn (and the
	// alarm it raises) does not run. Everything else is a blow as the engine has it: a punch, a spell, a shout, a weapon, and an object
	// thrown or knocked into the NPC from further than kBumpReach.
	// The data (mq-run leg 1, c25b3591 batch-1126-0853, the host walking up to the seated Alvor to talk): `weapon arg null, aggression 1,
	// drawn false, right 00000000, left 00000000, attack state 0, 21 apart`; the leg's earlier strikes came at 19-48 apart (round 43).
	// A gap, said plainly: an object our player knocks or drops onto an NPC it is touching is let off too (nothing in the hit names it).
	inline constexpr float kBumpReach = 64.0f;

	struct Hit
	{
		std::size_t site = 0;
		bool        attackerIsPlayer = false;
		bool        drawn = false;
		int         attackState = 0;
		bool        victimHostile = false;
		bool        weaponArg = false;   // the victim's turn's weapon argument is set
		bool        shouting = false;    // our voice recovery is running (a shout cast within its recovery)
		float       distance = 1.0e9f;   // feet to feet
	};

	constexpr bool AccidentalBlow(const Hit& h)
	{
		return h.site == 0 && h.attackerIsPlayer && !h.drawn && h.attackState == 0 && !h.victimHostile && !h.weaponArg && !h.shouting &&
		       h.distance <= kBumpReach;
	}

	// Whether the 5 bytes at `a_at` are a call (E8) or a tail jump (E9) whose rel32 lands on `a_fn`: the hookable forms of a site. 0 if not,
	// else the opcode (E9 is hooked as a jump to the thunk). SendAssaultAlarm's site +0x5E6EA6 was "does not reach" in every run with the old
	// E8-only test (round 33, batch-1124-1455 assault-body-guard: an assault with no victim's-turn call).
	constexpr std::uint8_t HookOp(const std::uint8_t* a_code, std::uintptr_t a_at, std::uintptr_t a_fn)
	{
		if (a_code[0] != 0xE8 && a_code[0] != 0xE9) {
			return 0;
		}
		const auto rel = static_cast<std::int32_t>(static_cast<std::uint32_t>(a_code[1]) | (static_cast<std::uint32_t>(a_code[2]) << 8) |
												   (static_cast<std::uint32_t>(a_code[3]) << 16) | (static_cast<std::uint32_t>(a_code[4]) << 24));
		return a_at + 5 + static_cast<std::intptr_t>(rel) == a_fn ? a_code[0] : 0;
	}

	// The set of body form ids the hooks read: written by the game thread each frame, read on any thread (a Papyrus SendAssaultAlarm runs on
	// a VM thread). Fixed slots, no allocation, compared only.
	template <class Atomic, std::size_t N>
	bool Contains(const std::array<Atomic, N>& a_slots, std::uint32_t a_form)
	{
		if (a_form == 0) {
			return false;
		}
		for (const auto& s : a_slots) {
			const auto v = s.load();
			if (v == 0) {
				return false;  // (filled from the front)
			}
			if (v == a_form) {
				return true;
			}
		}
		return false;
	}
}
