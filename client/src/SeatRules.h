#pragma once
// Engine-free rules for players' seats and their bodies (client/test/seat_rules_test.cpp; tools/test/test_seat_rules.py).
//
// A player's body in another game sits only where its owner sits, in the same furniture ref (docs/design/avatar-interactions.md A15):
// the owner's game says its seat (the fact `shieldkin.seat sit "<pid> <form>"`, retracted by `stand "<pid>"`, server facts.rs), and
// every other game seats that player's body in that furniture and in no other. sit-chair (batch-1118-0937, 2ff807f8): in Freya's game
// Bjorn's body sat in her chair 0009DCFA (its own engine's doing, 0.7 s after her use press landed on the body), Freya's every use of
// the chair after that was granted and did nothing (the seat was taken in her game only), and the real Bjorn sat at 0009DCF8.

#include <cmath>
#include <cstdint>
#include <cstdio>
#include <cstdlib>
#include <optional>
#include <string>
#include <string_view>

namespace shieldkin::seats
{
	constexpr std::string_view kNs = "shieldkin.seat";

	// SIT_SLEEP_STATE values (CommonLib RE::SIT_SLEEP_STATE)
	enum : int
	{
		kNormal = 0,
		kWantToSit = 1,
		kWaitingForSitAnim = 2,
		kIsSitting = 3,
		kWantToStand = 4,
		kWantToSleep = 5,
		kWaitingForSleepAnim = 6,
		kIsSleeping = 7,
		kWantToWake = 8,
	};

	// The seat our own player reports: the furniture it is getting into or sits or lies in (its seat lease is granted by then:
	// Arbitration), not one it is getting out of, by the id every game shares (a load-order form; a runtime FF ref has a different id in
	// each game and is never reported: 0). Said from the start of the entry, not only once seated, so the body's entry starts with its
	// owner's (it once needed ~4 s from its order to its own entry, the sit package's next AI pass), and the owner's entry animation is ~2 s of that (batch-1118-1938/2029: bodies still walking
	// when a 4.4 s sit ended). An entry given up (sit state back to 0) is followed by the stand like any getting up.
	constexpr std::uint32_t OwnSeat(int a_sit, std::uint32_t a_furnServer)
	{
		if (a_furnServer == 0 || a_furnServer >= 0xFF000000u) {
			return 0;
		}
		const bool in = a_sit == kWantToSit || a_sit == kWaitingForSitAnim || a_sit == kIsSitting || a_sit == kWantToSleep || a_sit == kWaitingForSleepAnim ||
		                a_sit == kIsSleeping;
		return in ? a_furnServer : 0;
	}

	// The fact's wire form. The subject (the first token) is the owner's player id, so the server's fact ledger keeps one seat per player.
	inline std::string SitPayload(std::uint16_t a_pid, std::uint32_t a_form)
	{
		char b[32];
		std::snprintf(b, sizeof b, "%08X %08X", static_cast<unsigned>(a_pid), static_cast<unsigned>(a_form));
		return b;
	}
	inline std::string StandPayload(std::uint16_t a_pid)
	{
		char b[16];
		std::snprintf(b, sizeof b, "%08X", static_cast<unsigned>(a_pid));
		return b;
	}

	struct Told
	{
		std::uint16_t pid{ 0 };
		std::uint32_t form{ 0 };  // 0: standing
	};
	// A seat message as received: only a player's own word about its own seat counts (the server restamps the sender: another
	// game naming someone else's pid is refused, so a modified client cannot seat or unseat a mate's body), or, with a_serverSays, the
	// server's own (sender 0: a set piece's seat, server setpiece.rs, r1022).
	inline std::optional<Told> Parse(std::string_view a_name, std::string_view a_payload, std::uint16_t a_sender, bool a_serverSays = false)
	{
		const std::string p(a_payload);
		char*             end = nullptr;
		const auto        pid = std::strtoul(p.c_str(), &end, 16);
		if (end == p.c_str() || pid == 0 || pid > 0xFFFF || (pid != a_sender && !(a_serverSays && a_sender == 0))) {
			return std::nullopt;
		}
		if (a_name == "stand") {
			return Told{ static_cast<std::uint16_t>(pid), 0 };
		}
		if (a_name != "sit") {
			return std::nullopt;
		}
		char*      end2 = nullptr;
		const auto form = std::strtoul(end, &end2, 16);
		if (end2 == end || form == 0 || form >= 0xFF000000u) {
			return std::nullopt;
		}
		return Told{ static_cast<std::uint16_t>(pid), static_cast<std::uint32_t>(form) };
	}

	// ([Experimental] SetPieceP3, r1022) Our own player's seat as the server says it (Helgen's block). The script made our player AI-driven,
	// so its engine sits it there by the package the script gave it; this is the net for an engine that has not after kOwnWait.
	constexpr double kOwnWait = 6.0;   // seconds from the server's word (or the last try)
	constexpr double kOwnNear = 200.0;  // the script's own move puts the player beside the block (95 units): not from the line
	constexpr int    kOwnTries = 3;
	constexpr bool   SeatOwn(std::uint32_t a_want, std::uint32_t a_have, int a_sit, double a_since, double a_dist, int a_tries)
	{
		return a_want != 0 && a_have != a_want && a_sit == kNormal && a_since >= kOwnWait && a_dist <= kOwnNear && a_tries < kOwnTries;
	}

	// The set piece's fact (`shieldkin.piece`): performer "<quest> <player> <version>", over "<quest> <version>" (player 0).
	struct Piece
	{
		std::uint32_t quest{ 0 };
		std::uint16_t performer{ 0 };
		int           version{ 0 };
	};
	inline std::optional<Piece> ParsePiece(std::string_view a_name, std::string_view a_payload)
	{
		const std::string p(a_payload);
		unsigned          quest = 0, player = 0;
		int               ver = 0, end = 0;
		const bool        ok = a_name == "performer" ? std::sscanf(p.c_str(), "%8x %8x %d%n", &quest, &player, &ver, &end) == 3 && player != 0 && player <= 0xFFFF :
		                       a_name == "over"      ? std::sscanf(p.c_str(), "%8x %d%n", &quest, &ver, &end) == 2 :
		                                               false;
		if (!ok || quest == 0 || static_cast<std::size_t>(end) != p.size()) {
			return std::nullopt;
		}
		return Piece{ quest, static_cast<std::uint16_t>(player), ver };
	}

	// What a game does with another player's body about furniture, each check (a few times a second).
	enum class Act
	{
		kNone,   // as it should be (seated where its owner is, or standing with its owner)
		kLeave,  // in a furniture its owner is not in (the engine's own doing, or the owner got up): out of it, a puppet again
		kTake,   // its owner sits in a furniture loaded here and the body is not in it: give the body its sit order (kSitPackage)
		kWait,   // on its way into the owner's seat (ordered lately): give the engine its walk-on and sit animation
	};
	constexpr double kRetry = 2.0;     // a seat order not taken is given again after this
	constexpr double kTakeNear = 300;  // the body is sent into its owner's seat only from this near (the pose stream puts it there)
	constexpr double kOnTheWay = 8.0;  // a body still getting on (walk, entry animation) this long after its order: restrained again, ordered afresh

	// How a body gets into a seat. TESFurniture::Activate (+0x22BDB0, SE 17034) returns at once for any activator but the player
	// (decompiled 2026-11-18): `furniture->ActivateRef(body)` never seated a body (sit-chair batch-1118-1515: every try in all three games
	// "holding 00000000, sit state 0"). An NPC gets into furniture by its package's Sit procedure (docs/re/AI.md 15.1: the SitSleep exec
	// state reserves the marker, walks to the entry point and plays the entry). So the body's linked reference is set to the seat and it
	// runs this vanilla package: defaultSitLinkedRefNoConv (Skyrim.esm, template SitTarget 000A9277 on the linked ref, no conditions, no
	// conversations or hellos), unrestrained until it sits. Since 2026-11-18 only the fallback: the package waited ~4.4 s for the body's next
	// AI pass (sit-chair batch-1118-2336, from 6 units away too); the body is put in by the engine's own entry instead (Avatars.cpp
	// EnterFurniture, docs/re/FURNITURE.md), and this package is given only when that cannot start.
	constexpr std::uint32_t kSitPackage = 0x000ECEEB;

	// Where the body is put before its order: the seat's front, kEntryFront along the furniture's heading (forward = (sin z, cos z), the way a
	// seated actor faces), where a player stands to use it (the bots press use from the front: seat_orbit_due). The package then has the entry
	// animation left, not a walk: batch-1118-1938 sit-chair, the host's body was ordered 227 away (bodies trail their owners 50-230 units), still
	// walking (sit state 0) when the host stood 4.4 s later, never entered, and the host sat no more (its game had passed): body_seats failed in
	// the other two games. A body already this near (kEntryNear) is not moved.
	constexpr double kEntryFront = 55.0;
	constexpr double kEntryNear = 30.0;
	struct Point
	{
		double x{ 0 }, y{ 0 }, z{ 0 };
	};
	inline Point EntryPoint(Point a_furn, double a_angleZ)
	{
		return { a_furn.x + std::sin(a_angleZ) * kEntryFront, a_furn.y + std::cos(a_angleZ) * kEntryFront, a_furn.z };
	}
	inline bool MoveToEntry(Point a_body, Point a_entry, std::uint32_t a_have)
	{
		return a_have == 0 && std::hypot(a_body.x - a_entry.x, a_body.y - a_entry.y) > kEntryNear;
	}

	// a_want: the owner's told seat as a local form (0: standing or not loaded here); a_have: the furniture the body holds (0: none);
	// a_sinceTry: seconds since its last sit order (large: never); a_dist: the body's distance from the wanted furniture.
	constexpr Act BodyAct(std::uint32_t a_want, std::uint32_t a_have, int a_sit, double a_sinceTry, double a_dist)
	{
		if (a_have != 0 && a_have != a_want) {
			return Act::kLeave;
		}
		if (a_want == 0) {
			return Act::kNone;
		}
		if (a_have == a_want) {
			// holding it: seated, or still getting on; one held standing past the retry is ordered afresh
			const bool on = a_sit == kIsSitting || a_sit == kIsSleeping || a_sit == kWantToSit || a_sit == kWaitingForSitAnim || a_sit == kWantToSleep ||
			                a_sit == kWaitingForSleepAnim;
			const bool seated = a_sit == kIsSitting || a_sit == kIsSleeping;
			if (seated || (on && a_sinceTry < kOnTheWay) || a_sinceTry < kRetry * 3) {
				return Act::kNone;
			}
			return Act::kTake;  // (held standing, or "on the way" for good: restrained mid-walk it would hold the seat and never sit)
		}
		if (a_sinceTry < kRetry) {
			return Act::kWait;
		}
		return a_dist <= kTakeNear ? Act::kTake : Act::kWait;
	}

	// A body's seat order (the sit package, given for a_orderedFor) is withdrawn when its owner's seat is no longer that one (stood up, or
	// moved seats) before the body got there: otherwise it walks on into a seat nobody is in.
	constexpr bool Cancel(std::uint32_t a_want, std::uint32_t a_orderedFor, std::uint32_t a_have)
	{
		return a_orderedFor != 0 && a_orderedFor != a_want && a_have == 0;
	}

	// The body is restrained again (a puppet on DoNothing) once it really sits, or when its order has had kOnTheWay; not before: restrained
	// mid-walk it freezes short of the seat (Npcs.cpp, the 2026-11-03 Orgnar run).
	constexpr bool RestrainNow(bool a_seated, double a_sinceTry)
	{
		return a_seated || a_sinceTry >= kOnTheWay;
	}

	// How a body gets out of a seat its owner left. Its owner's game says "stand" when its exit starts (sit state 4: OwnSeat), so the body
	// plays the same exit, at the same time: the engine's get-up (Actor::InitiateGetUpPackage, VR vfunc 0xE0: what TESFurniture::Activate
	// does for a seated player, docs/re/FURNITURE.md), unrestrained and not placed by the stream until it is out. Only a body seated in its
	// own mirrored seat gets up so; a body in a seat its owner never chose (the engine's own doing) or still getting on is taken out at once,
	// and a get-up still not done after kGetUpCap is cut short (a body seated while its owner stands is a desync).
	enum class Exit
	{
		kGetUp,  // start the get-up
		kWait,   // getting up: leave it to the engine
		kQuick,  // out at once (StopInteractingQuick), a puppet again
	};
	constexpr double kGetUpCap = 3.0;
	constexpr Exit   LeaveHow(bool a_mirroredSeat, int a_sit, double a_sinceGetUp)
	{
		if (a_sinceGetUp >= 0.0) {
			return a_sinceGetUp < kGetUpCap ? Exit::kWait : Exit::kQuick;
		}
		return a_mirroredSeat && (a_sit == kIsSitting || a_sit == kIsSleeping) ? Exit::kGetUp : Exit::kQuick;
	}

	// Whether the stream drives (places) a body this frame: not while it holds its owner's seat or is being ordered into it (the engine
	// walks it on and plays the sit; setting its position every frame dragged a seated puppet off its seat, Npcs.cpp).
	constexpr bool Driven(std::uint32_t a_want, std::uint32_t a_have, double a_sinceTry)
	{
		return !(a_want != 0 && (a_have == a_want || a_sinceTry < kRetry * 2));
	}
}
