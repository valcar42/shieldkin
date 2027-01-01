#pragma once
// (r1033, class AL; [Experimental] NewServerNewWorld) What this game keeps of the server's Spawn messages (Spawns.cpp), engine-free:
// client/test/spawn_book_test.cpp runs a server's restart, a save's load and a taken-away character through it.
//
// The cause (build 465, gym465/launch1): the book had no server in it. A gym scene restarts the server; the game joins the new one and loads its
// save; the load parked every spawn it had a body of, whichever server had sent it, and placed them all again. Bjorn's log: FD000046 of the
// server of 10:09 was placed again at 10:10:28, 10:11:43 and 10:13:48, under servers that never had such a number. Each was nobody's.

#include "ServerMadeRules.h"

#include <algorithm>
#include <cstddef>
#include <cstdint>
#include <deque>
#include <map>
#include <set>

namespace shieldkin::spawns
{
	// (r1060, class BT; [Experimental] SpawnsNeedServer) Whether a waiting record is given a body now: not while no server is there. Quick build 469a,
	// nav-helgen-keep: the server was restarted, the host's game loaded its save at 05:39:37 with no server there, and the six wolves and bandits the
	// party had killed under the server BEFORE were placed again, alive, and stood until the new one's welcome (05:39:57). A resumed session places what
	// waits; a new one has forgotten it (NewServer).
	constexpr bool PlacesNow(bool a_gate, bool a_link) { return !a_gate || a_link; }

	// (r1079, [Experimental] SpawnsCellReload) A body made here is a created reference of its cell. When the cell unloads, the engine lets the object go
	// (its form id reads 0) and keeps it in the cell's data; when the cell is loaded again it builds a NEW object under the old form id. The book knew
	// bodies by their object alone. Build 471, sc-combat-wolves-leave: the party went 27,000 units off and came back; the eight characters of FD000055,
	// 60..66 were nobody's to every game (`foe: removed 'Bandit Outlaw' FF000867 here`), and the dead objects kept them from being placed again:
	// `enable FD000055 .. it showed nobody` for 44 s in three games.
	struct Lost
	{
		std::uint32_t form{};  // this game's form id of the body
		std::uint32_t base{};
	};
	// (r1100, [Experimental] SpawnsLostAll) `lost` has one body for a character: the last let go. One that walks in and out of the loaded cells is let go
	// again and again, each time another body in another cell, and the engine builds each again when its cell loads. d475b (28 Dec), the host's game:
	// 000847DD's FF000C12 was let go at 09:15:34 and FF000C36 made at 09:15:37; FF000C12 was built again at 09:16:28 and put away, only because FF000C36
	// had not been let go in between. Had it been, nobody knew FF000C12: a second one, nobody's. So the earlier ones are kept too, and only ever put away.
	struct Earlier
	{
		std::uint32_t id{};
		Lost          was;
	};
	inline constexpr std::size_t kEarlier = 256;  // (each is looked up every frame; past it the lowest form id is forgotten)
	enum class Rebuilt
	{
		kTake,  // it is the server's character's body again
		kAway,  // the server's character has another body by now, or is gone: this one goes
	};

	// (r1079, [Experimental] SpawnsMadeOrWait) A record leaves `pending` when its body is made, not when it was tried. Dev build 473a,
	// sc-combat-wolves-leave: Bjorn's and Freya's games got the engine's nothing back for FD000057..59 in the frame their cells came in
	// (15:04:34.513 `placed 3 replicated actors (2 parked, 7 live)`: seven before, seven after) and never tried again: nobody there for 45 s.
	struct Refused
	{
		int    times{};
		double again{};  // not before this (seconds)
	};
	inline constexpr double kMakeAgain = 0.25;

	// (r1091, [Experimental] SpawnsAtPresent) Where the server says a character is now (npcs::ServerPlace). A record used to keep the place of the
	// Spawn message, moved only while the character's present place was loaded here (Spawns.cpp Streamed). Build 473, region-ext-mq104-irileth-walk,
	// Bjorn's game: FD000077 walked out of the loaded grid, the engine let its body go, and in the same frame a new one was made at the FIRST place,
	// still loaded, 2,410 units behind the character. Its stream could not be written (PlaceRule: the cell it is in is not loaded), so it stood there.
	struct Present
	{
		std::uint32_t space{};
		float         x{}, y{}, z{};
		double        at{ -1.0 };  // when it was said (seconds, the clock of `told`)
	};

	template <class Spawn>
	struct Book
	{
		std::map<std::uint32_t, Spawn> pending;  // received, not yet placed (kept until it can stand here)
		std::map<std::uint32_t, Spawn> placed;   // a replica placed here: what it was placed from (placed again after a load)
		std::deque<std::uint32_t>      retire;   // bodies to take away
		std::map<std::uint32_t, Lost>  lost;     // (r1079) bodies the engine let go with their cell: it may build each again
		std::map<std::uint32_t, Earlier> earlier;  // (r1100) by form id: those of a character let go before its last one
		std::map<std::uint32_t, Refused> refused;  // (r1079) waiting ones the engine made no body of when asked
		std::map<std::uint32_t, double>  told;     // (r1091) when each record came

		// (r1091) Each frame before anything is let go or made: every record, waiting or behind a body, is at the server's present place, so whatever
		// makes a body of it later (its cell gone, a save's load, a refusal, a long wait) makes it there, or waits until that is loaded.
		void Follow(bool a_gate, const std::map<std::uint32_t, Present>& a_present)
		{
			if (!a_gate) {
				return;
			}
			for (auto* records : { &pending, &placed }) {
				for (auto& [id, s] : *records) {
					const auto p = a_present.find(id);
					const auto t = told.find(id);
					if (p != a_present.end() && p->second.space != 0 && servermade::PlaceIsNewer(p->second.at, t == told.end() ? -1.0 : t->second)) {
						s.space = p->second.space;
						s.pos = { p->second.x, p->second.y, p->second.z };
					}
				}
			}
		}

		bool Retiring(std::uint32_t a_id) const { return std::find(retire.begin(), retire.end(), a_id) != retire.end(); }

		// A server that does not know our session is another run of it, or has forgotten us: everything it has is told again after its welcome.
		// So what the old one told is over: nothing of it waits, and each body (a_bodies: every networked actor here) goes. `placed` keeps a body's
		// record until it is taken away: it is the server's character to its last frame, never this game's own.
		template <class Bodies>
		void NewServer(bool a_gate, const Bodies& a_bodies)
		{
			if (!a_gate) {
				return;
			}
			pending.clear();
			refused.clear();
			told.clear();
			earlier.clear();
			lost.clear();  // (one built again later is asked of the new server, as any actor it did not name)
			for (const auto& kv : a_bodies) {
				if (!Retiring(kv.first)) {
					retire.push_back(kv.first);
				}
			}
		}

		// A save loads: every body here goes with the old world and is placed again after it, once, from the same record. Not one already on its way
		// out (the server took it away, or it was an earlier server's), and never over a newer record of the same number. a_mine: ours, not the
		// server's.
		void SaveLoads(bool a_gate, const std::set<std::uint32_t>& a_mine)
		{
			for (const auto& [id, spawn] : placed) {
				if (a_mine.contains(id) || (a_gate && (Retiring(id) || pending.contains(id)))) {
					continue;
				}
				pending[id] = spawn;
			}
			placed.clear();
			retire.clear();
			refused.clear();
			earlier.clear();
			lost.clear();  // (the load has its own created references)
		}

		bool MayTry(std::uint32_t a_id, double a_now) const
		{
			const auto it = refused.find(a_id);
			return it == refused.end() || a_now >= it->second.again;
		}
		// The engine was asked for a body. True: the record is done with (made; or the gate is off: tried once, as before). False: it waits on.
		bool Tried(bool a_gate, std::uint32_t a_id, bool a_made, double a_now)
		{
			if (a_made || !a_gate) {
				refused.erase(a_id);
				return true;
			}
			auto& r = refused[a_id];
			++r.times;
			r.again = a_now + kMakeAgain;
			return false;
		}

		// The engine let this body go with its cell: it waits, as one not placed yet. The caller drops its object.
		// a_all (r1100, SpawnsLostAll): the one let go before it is still known.
		void LetGo(std::uint32_t a_id, std::uint32_t a_form, bool a_all = true)
		{
			const auto it = placed.find(a_id);
			if (it == placed.end()) {
				return;
			}
			if (const auto was = lost.find(a_id); a_all && was != lost.end() && was->second.form != a_form) {
				if (earlier.size() >= kEarlier) {
					earlier.erase(earlier.begin());
				}
				earlier[was->second.form] = Earlier{ a_id, was->second };
			}
			earlier.erase(a_form);  // (the engine's number for this one now)
			lost[a_id] = Lost{ a_form, it->second.base };
			if (!Retiring(a_id)) {
				pending.try_emplace(a_id, it->second);  // (never over a newer record)
			}
			placed.erase(it);
		}

		// The engine built it again. a_body: the character has a body here now. a_here (r1091): its record's place is one a body is made at; if
		// not, this body goes and the record waits on.
		Rebuilt BuiltAgain(std::uint32_t a_id, bool a_body, bool a_here = true)
		{
			const auto was = lost.find(a_id);
			const auto it = pending.find(a_id);
			const bool take = was != lost.end() && !a_body && a_here && it != pending.end() && it->second.base == was->second.base && !Retiring(a_id);
			if (take) {
				placed[a_id] = it->second;
				pending.erase(it);
			}
			lost.erase(a_id);
			return take ? Rebuilt::kTake : Rebuilt::kAway;
		}
	};
}
