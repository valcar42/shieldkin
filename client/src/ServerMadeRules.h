#pragma once
// (r1010, class Z; [Experimental] PuppetServerMade; docs/re/AI.md 37) A character the server made at run time (a conjured familiar, a fight's
// wolf) is a puppet from its placement. Engine-free: client/test/server_made_rules_test.cpp.
//
// The cause: the server names such a character by its NetId (FExxxxxx), and the client's lists of replicas and of server-driven NPCs are keyed
// by it. This game's copy has a form id of its own (FFxxxxxx). The mind guards (Npcs.cpp MindOf) asked the lists for the copy's own form id, so
// for these characters they never answered: this game's engine ran the AI process update, picked packages and wrote its slots for the copy's
// whole life; the client only parked DoNothing again each time it saw a package.

#include <cstdint>
#include <cstdlib>
#include <string>

namespace shieldkin::servermade
{
	constexpr bool Runtime(std::uint32_t a_form) { return a_form >= 0xFF000000u; }

	// The id the server's lists have an actor under. a_net: its NetId here (0: not a networked copy).
	constexpr std::uint32_t ListId(bool a_gate, std::uint32_t a_form, std::uint32_t a_net) { return a_gate && Runtime(a_form) && a_net != 0 ? a_net : a_form; }

	// Whether an actor is the server's for the mind guards. a_listed: the lists have ListId. a_placed: this client placed it from a Spawn
	// message (or is placing it now): never this game's to run, whether or not the lists have named it yet. Out of a session: the lists only.
	constexpr bool ServerNpc(bool a_gate, bool a_session, bool a_listed, bool a_placed) { return a_listed || (a_gate && a_session && a_placed); }

	// (r1011, class Z2) THE rule, for every caller that asks whether an actor here is the server's (Npcs.cpp IsReplica / IsServerDriven of an
	// actor, MindOf): one of the lists has its own form id or, for a copy, its NetId; or it was placed here from a Spawn message. a_listed:
	// (id) -> bool, the list asked. Nobody asks a list for a raw local form id: tools/test/test_server_made_lookups.py.
	template <class Listed>
	constexpr bool IsServers(bool a_gate, bool a_session, std::uint32_t a_form, std::uint32_t a_net, bool a_placed, Listed a_listed)
	{
		return ServerNpc(a_gate, a_session, a_listed(ListId(a_gate, a_form, a_net)), a_placed);
	}

	// (r1011, [Experimental] ServerMadeShown) The way back: whether the actor the server names by this id is looked up among the spawns (a
	// NetId, FExxxxxx: no form here has that number) and not among the forms. 0: as a form, so never found, and what the server said of it
	// (a look, a fight's target, a knock-down, its blow) was dropped.
	constexpr bool NetId(std::uint32_t a_wire) { return a_wire >= 0xFE000000u && a_wire < 0xFF000000u; }
	constexpr bool BySpawn(bool a_gate, std::uint32_t a_wire) { return a_gate && NetId(a_wire); }

	// (r1014, class AB; [Experimental] AdoptAliasHolder) A character a quest of the server created (MQ101's Headsman, the Western Watchtower's
	// guards) has the server's own run-time id, FDxxxxxx, which is no form here. The server names it `FORM@QUEST.ALIAS` in `shieldkin.npc server`
	// (main.rs puppets_tokens): the actor this game's own engine holds in that alias is its body on this screen, driven from the server's stream.
	// The `@` part was never read: the server ran the character, no screen showed it, and this game's own copy stood unnamed beside its place.
	constexpr bool StoryMade(std::uint32_t a_wire) { return a_wire >= 0xFD000000u && a_wire < 0xFE000000u; }
	// An id only the spawns know a body for: never looked up as a form (spawns::Body; tools/test/test_server_made_lookups.py).
	constexpr bool Made(std::uint32_t a_wire) { return StoryMade(a_wire) || NetId(a_wire); }

	// (r1018, class AD) Whether an id is looked up among the spawns, for a word whose path has a switch of its own (EquipServerMade,
	// RegionServerMade); off, as a form (spawns::ActorVia).
	constexpr bool ViaSpawns(bool a_gate, std::uint32_t a_wire) { return a_gate && Made(a_wire); }

	struct AliasName
	{
		std::uint32_t quest{};  // the server's id of it
		std::int32_t  alias{ -1 };
		bool          operator==(const AliasName&) const = default;
	};
	// `FORM@QUEST.ALIAS` (hex, hex, decimal): the alias it names; alias -1: none.
	inline AliasName NameIn(const std::string& a_token)
	{
		const auto at = a_token.find('@');
		const auto dot = at == std::string::npos ? at : a_token.find('.', at);
		if (dot == std::string::npos || dot == at + 1 || dot + 1 >= a_token.size() || a_token[dot + 1] < '0' || a_token[dot + 1] > '9') {
			return {};
		}
		const auto quest = static_cast<std::uint32_t>(std::strtoul(a_token.c_str() + at + 1, nullptr, 16));
		return quest ? AliasName{ quest, static_cast<std::int32_t>(std::strtol(a_token.c_str() + dot + 1, nullptr, 10)) } : AliasName{};
	}

	// THE one rule for which body here is such a character's. a_held: the server holds the alias with a spawn of its own (ShieldKin.ServerHolds):
	// that NetId's copy is the body and the alias's own actor is put away, never both.
	enum class BodyIs
	{
		kNone,     // no body on this screen (said, and the gym's bar fails)
		kSpawned,  // the server's spawn
		kHolder,   // adopted: the run-time actor this game's own engine holds in the alias
	};
	constexpr BodyIs BodyOf(bool a_gate, bool a_held, bool a_holder, bool a_holderRuntime)
	{
		if (!a_gate) {
			return BodyIs::kNone;
		}
		return a_held ? BodyIs::kSpawned : a_holder && a_holderRuntime ? BodyIs::kHolder : BodyIs::kNone;
	}

	// (r1024, class AB step D; [Experimental] StoryMadeSpawns) What the screen has of it: a held alias's body is the server's spawn, and until that spawn
	// stands here there is none (said as any other missing one; a hold alone used to pass for a body). a_spawnHere: the spawn is placed here.
	constexpr BodyIs Shown(BodyIs a_body, bool a_spawnHere) { return a_body == BodyIs::kSpawned && !a_spawnHere ? BodyIs::kNone : a_body; }

	// (r1126, [Experimental] HoldEndsAdoption) A hold puts this game's own copy away: from that moment the copy is nobody's body. AdoptHolders dropped
	// it at its next look only, up to 0.25 s later, and it answers before the server's spawn under the same number (Spawns.cpp Lookup): the digest
	// between the two read the put-away copy, `enable` 0 against the server's 1, and stood on it until the next one (leg 05c, 29 Dec: 4.57 s).
	// a_adopted: server id -> body (any pointer). True when a_put was one: taken out.
	template <class Map, class Ref>
	bool PutAwayEndsAdoption(bool a_gate, Map& a_adopted, const Ref* a_put)
	{
		if (!a_gate || !a_put) {
			return false;
		}
		for (auto it = a_adopted.begin(); it != a_adopted.end(); ++it) {
			if (it->second && &*it->second == a_put) {
				a_adopted.erase(it);
				return true;
			}
		}
		return false;
	}

	// Whether a Spawn message is taken: one under a story number needs the gate (off: as before r1024, no such spawn was ever placed).
	constexpr bool TakesSpawn(bool a_gate, std::uint32_t a_wire) { return a_gate || !StoryMade(a_wire); }

	// Whether a Spawn under an id that has a body here is another character (a restarted server numbers its characters anew): the old body goes and
	// the new one is placed. The same record: the same character, or one of its kind the stream moves to its place. Told again: nothing.
	constexpr bool Renumbered(std::uint32_t a_wire, std::uint32_t a_placedBase, std::uint32_t a_toldBase) { return StoryMade(a_wire) && a_placedBase != 0 && a_placedBase != a_toldBase; }

	// (step A2) The adopted body is the server's whether or not it is disabled here, and whether it is ENABLED is the server's word. The server
	// tells no enable of a created character (its fragments' Enable names an id no game has: story.rs route_of drops it, storyfacts.rs makes no
	// fact). Its word is its list: it lists one while it stands, never one the story has disabled (norun.rs SK_DISABLED_NO_DRIVER). So one listed
	// and streamed where we would see it is enabled here.
	struct Standing
	{
		bool   listed{};       // in the server's list now
		bool   inSight{};      // streamed now, in our space and the loaded cells around us (Shows)
		bool   disabled{};     // disabled here
		bool   dead{};
		bool   ourSwap{};      // disabled by this client for a moment, to change its kind (LeveledPick)
		bool   ledgerOff{};    // the server's ledger has it disabled (`enable` 0 for its id): stays off (r1002, ActorDisableHold)
		double tried{ 1e9 };   // seconds since we last enabled it
	};
	inline constexpr double kEnableAgain = 5.0;  // (this game's engine disabled it again: enabled again, no oftener than this)
	constexpr bool EnablesBody(bool a_gate, BodyIs a_body, const Standing& a_s)
	{
		return a_gate && a_body == BodyIs::kHolder && a_s.listed && a_s.inSight && a_s.disabled && !a_s.dead && !a_s.ourSwap && !a_s.ledgerOff && a_s.tried >= kEnableAgain;
	}

	// The server's list no longer has it: a corpse keeps its name (its death, its loot), and so does a live one for a moment (the list and the
	// word of its death come in either order). a_left: seconds since it left the list.
	inline constexpr double kNameLingers = 10.0;
	constexpr bool KeepsName(bool a_listed, bool a_dead, double a_left) { return a_listed || a_dead || a_left < kNameLingers; }

	// (r1033, class AL; [Experimental] SpawnOneReach) THE one reach: where a character the server made has a body on this screen. The engine shows a
	// created actor where its cell is loaded: the 5 by 5 cells of the grid (docs/re/AI.md 25.5), the whole of an interior. "Would our player see it"
	// (the bar's NO BODY) and "can it be given a body here" (Spawns.cpp) are this one question, so they can never disagree.
	//
	// Before there were two: a body was placed within 6,000 units, and one missing was said within 12,288. Between them a character never got a body
	// and was always reported (465: the host at (13545, -53666), the encounter at (13133, -61422), 7,767 away, its cell loaded).
	inline constexpr float kPlacedReach = 6000.0f;  // how far from our player PlaceObjectAtMe at them, then SetPosition, has been seen to work
	inline constexpr float kShownReach = 12288.0f;  // (off: the old bar's reach, 3 cells)
	inline constexpr float kCellSize = 4096.0f;
	constexpr std::int32_t CellOf(float a_v)
	{
		const auto cut = static_cast<std::int32_t>(a_v / kCellSize);
		return a_v < 0.0f && static_cast<float>(cut) * kCellSize != a_v ? cut - 1 : cut;
	}
	struct Reach
	{
		bool  oneReach{ true };  // SpawnOneReach
		bool  byCell{};          // [Experimental] SpawnsByCell: the body is made in its own cell, so anywhere the grid has loaded
		bool  ourSpace{};
		bool  loaded{};          // the cell of its place is attached in this game (Spawns.cpp LoadedCellAt)
		float dx{}, dy{};        // from our player
		constexpr bool Within(float a_r) const { return dx * dx + dy * dy <= a_r * a_r; }
	};
	// (r1079, [Experimental] SpawnsCellsWorld) Whether a place's space is ours. Our player can stand with no parent cell for the whole of a stay
	// (dev473b: 43 s in Bjorn's and Freya's games after a setpos across the map): its space then reads 0, and any place counted as ours. What is
	// loaded round it answers instead: the worldspace of the cell loaded at the place (0: none loaded). a_space 0: not told, ours.
	constexpr bool OurSpace(bool a_gate, std::uint32_t a_space, std::uint32_t a_mySpace, std::uint32_t a_cellSpace)
	{
		if (a_mySpace == 0 && a_gate) {
			return a_space == 0 || a_space == a_cellSpace;
		}
		return a_space == a_mySpace || a_space == 0 || a_mySpace == 0;
	}
	// (r1091, [Experimental] SpawnsAtPresent) Whether the last place the server said of a character is newer than its Spawn record, so the record is
	// moved there. Both are seconds of one clock, < 0: never said. A record told after that word (told again, or the number is used anew) stands.
	constexpr bool PlaceIsNewer(double a_placeAt, double a_toldAt) { return a_placeAt >= 0.0 && a_placeAt >= a_toldAt; }
	// Without SpawnsByCell it is the engine's reach cut at the known distance: a DIFFERENCE FROM SINGLE PLAYER (one farther off in a loaded cell is not
	// shown, and Unshown says so in the log).
	constexpr bool OneReach(const Reach& a_r) { return a_r.ourSpace && a_r.loaded && (a_r.byCell || a_r.Within(kPlacedReach)); }
	constexpr bool Places(const Reach& a_r) { return a_r.oneReach ? OneReach(a_r) : a_r.ourSpace && a_r.Within(kPlacedReach); }
	constexpr bool Shows(const Reach& a_r) { return a_r.oneReach ? OneReach(a_r) : a_r.ourSpace && a_r.Within(kShownReach); }
	// Single player would show it and this game does not: the gap, said, never silent.
	constexpr bool Unshown(const Reach& a_r) { return a_r.oneReach && a_r.ourSpace && a_r.loaded && !OneReach(a_r); }

	// Said once: a character of the server's, streamed where our player would see it for this long, has no body here. a_since: seconds; < 0: not
	// where we would (Shows): the stream is of a whole space, and one across the map is on no screen anyway.
	inline constexpr double kNoBodyAfter = 5.0;
	constexpr bool SaysNoBody(bool a_gate, bool a_listed, BodyIs a_body, double a_since, bool a_said)
	{
		return a_gate && a_listed && !a_said && a_body == BodyIs::kNone && a_since >= kNoBodyAfter;
	}

	// (r1015, class AC) What our player does to a character is told to the server by an id every game knows: a form of the load order or a
	// NetId. A run-time copy with no NetId (0xFF......) is nobody the server can name.
	constexpr bool Nameable(std::uint32_t a_wire) { return a_wire != 0 && !Runtime(a_wire); }

	// The id an act of ours on an actor is told with (a talk, a press, a gift, a loot key), 0: none, so it is not told. a_gate: the act's own
	// key; a_listId: npcs::ListId, as the server numbers it. A placed one is named whatever the key.
	constexpr std::uint32_t ActId(bool a_gate, std::uint32_t a_form, std::uint32_t a_listId) { return (a_gate || !Runtime(a_form)) && Nameable(a_listId) ? a_listId : 0u; }

	// (Sim.cpp ActorOf) Whether a subject of the region sim's stream is a player: 0x8000 over a 16-bit connection id. The top bit alone is also
	// every NetId's (FE......) and that of a plugin loaded at 0x80 or later.
	constexpr bool SimPlayer(std::uint32_t a_subject) { return (a_subject >> 16) == 0x8000u; }

	// (r1015, [Experimental] ProvokeTold; Gestures.cpp) The offending gesture at an NPC. In a session no engine starts a fight for it: the
	// server is asked (kAsk) and its fight is shown. Another player's body is nobody to provoke. Out of a session, or with the gate off:
	// this game's own engine, as before (off in a session: one game's fight on one screen, the fault).
	enum class Provoked { kOwnEngine, kAsk, kNobody };
	constexpr Provoked OnProvoke(bool a_gate, bool a_session, bool a_playersBody, std::uint32_t a_wire)
	{
		if (!a_session || !a_gate) return Provoked::kOwnEngine;
		return !a_playersBody && Nameable(a_wire) ? Provoked::kAsk : Provoked::kNobody;
	}

	// A copy placed and not yet taken by the puppet path (no 3D yet, so not restrained: life state 0): held all the same.
	constexpr bool HeldFresh(bool a_gate, bool a_session, bool a_fresh) { return a_gate && a_session && a_fresh; }

	// (Npcs.cpp HoldUnspoken) Whether an actor loaded here is left to the puppet path. A fresh copy is not: it is restrained in its first loaded
	// frame, stream or no stream. A listed one is: held again and again as "not named", its server's fight was asked to stop every 0.25 s.
	constexpr bool LeftToPuppetPath(bool a_gate, bool a_listed, bool a_fresh) { return a_listed && !(a_gate && a_fresh); }

	// (coordinator, 25 Dec 2026; dev/c467a, batch-1225-1358: vote-slow-hold and melee-orgnar failed on "3 characters of Bjorn's OWN GAME, never
	// named by the server") The paths that restrain a replica of the server's (Npcs.cpp). Only the stream's own pass (kStream) ended a placed
	// copy's freshness (spawns::Taken). A name in a list that comes while the copy's 3D is up restrains it too (kList, "restrain at once"), and
	// in a burst of lists (a scene's start: 13 to 20 lists in 3 s) it did so first: the stream's pass then found it restrained and never took
	// it, so the copy stayed fresh for good, HoldUnspoken held it again and again as not named, and after 5 s said "the server has not named
	// it" of a character the server named and streamed the whole time (17 of 17 such lines in the three games' logs were copies placed in a
	// burst; none of the 20 placed in a quiet moment). [Experimental] FreshTakenByAnyHold: whichever path restrains the copy first takes it.
	// 0: the stream's pass alone, as before.
	enum class HeldBy { kStream, kList, kAwayStill, kPutBack };
	constexpr bool TakesFresh(bool a_gate, HeldBy a_by) { return a_gate || a_by == HeldBy::kStream; }

	// (the same) What HoldUnspoken says of an actor it has held 5 s. kNotNamed: the lists do not have it, the old line and the fault it names.
	// kNamedNoStream: the lists have it and it is still fresh, so no path has restrained it since its 3D came up: no stream of it was applied
	// here and no list came. A fault of its own (this screen shows the server's character standing where it was placed), with its own line:
	// never "the server has not named it". Off: one line for both, as before.
	enum class HeldSays { kNotNamed, kNamedNoStream };
	constexpr HeldSays SaysOfHeld(bool a_gate, bool a_listed) { return a_gate && a_listed ? HeldSays::kNamedNoStream : HeldSays::kNotNamed; }
}
