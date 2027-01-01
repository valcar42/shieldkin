#pragma once

// Shared world state (docs/design/shared-world.md): what one game's player (or an NPC whose AI runs in the world host's
// game) changes in the world that every game should show the same, and the party's travel through load doors. Carried
// as ModEvents (ns kWorldNs), relayed by the server to everyone; the server keeps the latest state of each reference
// (late joiners and a re-opened campaign get it) and settles which of two load-door trips at once the party takes.
// Payloads are a line of text, form ids in hex in the server's numbering:
//   SetOpen "<form> <0|1>"              a two-state activator (default2StateActivator: gates, bridges); client Quests.cpp
//   Door    "<form> <open> <locked>[ n]" a hinged door or a container: open 0 shut / 1 open / 2 not a door; locked 0/1; a trailing
//                                       "n": an NPC opened or shut it, not a player (server --door-facts: a
//                                       player's use of a door beats an NPC's for 20 s; the NPC's game is sent the player's state)
//   Rotor   "<form> <position>"         a puzzle pillar or claw-door ring (its script state "position0<n>"), or a gate or bar
//                                       toggled by activation (NorPortcullisSCRIPT, doorBar: 1 down, 2 up)
//   Solved  "<form>"                    a claw door's keyhole opened (HallofStoriesKeyholeScript "done")
//   Follow  "<door> <arrival door>"     our player went through that load door: the party follows to where it leads
//   Rejoin  "<door> <arrival door>"     server -> a game that came back under a name already in the campaign (a relaunch
//                                       on an older save): the party's last load door trip, to follow once ([Party] RejoinTravel)

#include <cstdint>
#include <cstdio>
#include <optional>
#include <string>
#include <string_view>

namespace sk::net::world
{
	inline constexpr std::string_view kWorldNs = "shieldkin.world";
	inline constexpr std::string_view kSetOpen = "SetOpen";
	inline constexpr std::string_view kDoor = "Door";
	inline constexpr std::string_view kRotor = "Rotor";
	inline constexpr std::string_view kSolved = "Solved";
	inline constexpr std::string_view kFollow = "Follow";
	inline constexpr std::string_view kRejoin = "Rejoin";

	// A reference's state, as one of the names above has it (b unused by SetOpen, Rotor and Solved).
	struct State
	{
		std::uint32_t form{};
		int           a{};  // SetOpen: open; Door: open (0, 1, 2); Rotor: position; Solved: 1
		int           b{};  // Door: locked
		bool          npc{};  // Door: an NPC did it (not carried by FromPayload's equality; see ToPayload / NpcFromPayload)
	};

	inline bool IsState(std::string_view a_name) { return a_name == kSetOpen || a_name == kDoor || a_name == kRotor || a_name == kSolved; }

	inline std::string ToPayload(std::string_view a_name, const State& a_s)
	{
		char buf[64];
		if (a_name == kDoor) {
			std::snprintf(buf, sizeof(buf), a_s.npc ? "%08X %d %d n" : "%08X %d %d", a_s.form, a_s.a, a_s.b);
		} else if (a_name == kSolved) {
			std::snprintf(buf, sizeof(buf), "%08X", a_s.form);
		} else {
			std::snprintf(buf, sizeof(buf), "%08X %d", a_s.form, a_s.a);
		}
		return buf;
	}

	inline std::optional<State> FromPayload(std::string_view a_name, std::string_view a_payload)
	{
		const std::string s(a_payload);
		unsigned          form = 0;
		State             st;
		if (a_name == kDoor) {
			if (std::sscanf(s.c_str(), "%x %d %d", &form, &st.a, &st.b) != 3 || st.a < 0 || st.a > 2 || st.b < 0 || st.b > 1) {
				return std::nullopt;
			}
		} else if (a_name == kSolved) {
			if (std::sscanf(s.c_str(), "%x", &form) != 1) {
				return std::nullopt;
			}
			st.a = 1;
		} else if (a_name == kSetOpen || a_name == kRotor) {
			if (std::sscanf(s.c_str(), "%x %d", &form, &st.a) != 2 || (a_name == kSetOpen && (st.a < 0 || st.a > 1)) || (a_name == kRotor && (st.a < 1 || st.a > 9))) {
				return std::nullopt;
			}
		} else {
			return std::nullopt;
		}
		st.form = form;
		if (a_name == kDoor) {
			unsigned f2 = 0;
			int      a2 = 0, b2 = 0;
			char     tag[4] = {};
			st.npc = std::sscanf(s.c_str(), "%x %d %d %3s", &f2, &a2, &b2, tag) == 4 && tag[0] == 'n' && tag[1] == 0;
		}
		return form ? std::optional<State>(st) : std::nullopt;
	}

	// A trip through a load door: the door gone through and the door it brings one out by (the arrival's own door,
	// which says where: its cell, or its worldspace outside).
	struct Follow
	{
		std::uint32_t door{};
		std::uint32_t arrival{};
	};

	inline std::string ToPayload(const Follow& a_f)
	{
		char buf[32];
		std::snprintf(buf, sizeof(buf), "%08X %08X", a_f.door, a_f.arrival);
		return buf;
	}

	inline std::optional<Follow> FollowFromPayload(std::string_view a_payload)
	{
		const std::string s(a_payload);
		unsigned          door = 0, arrival = 0;
		if (std::sscanf(s.c_str(), "%x %x", &door, &arrival) != 2 || !door || !arrival) {
			return std::nullopt;
		}
		return Follow{ door, arrival };
	}

	// Where a follower is put: a step further into the room from the door's arrival spot per party slot (slot 0 is
	// where the one who went through stands), alternating a little to either side so bodies don't stack. The spot is
	// relative to the arrival, in its own frame (x right, y forward).
	struct Offset
	{
		float right{}, forward{};
	};
	inline Offset FollowerOffset(int a_slot)
	{
		if (a_slot <= 0) {
			return {};
		}
		return { (a_slot % 2 ? 40.0f : -40.0f), 70.0f * static_cast<float>(a_slot) };
	}

	// Who a trip pulls: a player who was at the departure side of the door when the party went through it (the same space, within
	// `[Party] FollowRange` units of the door; 0 = anyone, anywhere: the old behaviour). A player on the road to High Hrothgar is not
	// pulled 45 km back through Whiterun's gate (m9h, twice).
	inline constexpr float kDefaultFollowRange = 4096.0f;
	inline bool WithinFollowRange(bool a_sameSpace, float a_distance, float a_range)
	{
		return a_range <= 0.0f || (a_sameSpace && a_distance <= a_range);
	}

	// What holds a follower where they are: they're moved once none of these is so.
	struct Busy
	{
		bool menu{};      // a menu that pauses or holds the player (dialogue, container, lockpicking, books, inventory)
		bool combat{};
		bool held{};      // the story holds them (controls off: a scene, a cart, furniture), or they're down
		bool loading{};   // a load in progress, or no 3D yet
		bool playing{};   // a bot's trained brain is playing a stretch (its pilot's busy file): pulled mid-jump, the
		                  // brain plays on in the wrong place until its time runs out (m6z: host and Freya, 3 min each)
	};
	inline bool Free(const Busy& a_b) { return !a_b.menu && !a_b.combat && !a_b.held && !a_b.loading && !a_b.playing; }
	inline std::string_view Why(const Busy& a_b)
	{
		return a_b.loading ? "loading" : a_b.menu ? "in a menu" : a_b.combat ? "in combat" : a_b.held ? "held (controls off, seated, mounted or down)" :
		       a_b.playing ? "on a trained stretch" : "free";
	}
}
