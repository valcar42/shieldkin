#pragma once
// (mq-run round 392, [Experimental] RideSeatFromServer) MQ101's cart ride with three players. The server drives the horses
// (server-rs/src/carts.rs); each game put its own cart at the horse (Npcs.cpp) and pinned its player to where that cart reference READ BACK
// (Quests.cpp HoldSeat). Four runs' logs: a game's cart last placed at (24946,-81838) while its player's root stayed at (22627,-94938), the
// road's start, to the end of the ride; the spread between the games had a median of 84-3240 units and a worst of 9454.
// The rule, engine-free so client/test/ride_seat_rules_test.cpp checks it: a seated player is where the SERVER's horse is, plus the cart's
// hitch in the horse's frame (`shieldkin.ride hitch`), plus the player's own seat in the cart's frame (`ShieldKin.SeatOffset`: the server
// gives every party slot a free spot of the bed beside the riders, story.rs `seat`; never a rider's seat). The cart reference is only drawn
// there: its read-back is never the seat's origin, and one that is not loaded or reads back kStray off its placed pose is placed again.
// The frames are carts.rs `local_to_world`'s: x right, y forward; forward is (sin a, cos a), right is (cos a, -sin a).
// (round 392, the client half of rideseats.rs) Every rider's seat is the server's word: state class 20 `ride` (one fact per player:
// subject kCharacter | session id, value the party slot while riding, the host is 1) and the table `shieldkin.ride seats`
// (`<slot> <cart> <x> <y> <z> <yaw>;...`). Under the switch a game's own seat is table[its fact's slot], the host's included (its
// engine's SetVehicle link and sitting idle stay; only the position is the server's), and every other player's body is placed at
// table[that player's slot] on the same server pose, not at its owner's streamed root.
#include <algorithm>
#include <array>
#include <charconv>
#include <cmath>
#include <cstdint>
#include <string_view>

namespace shieldkin::rideseat
{
	inline constexpr float kStray = 500.0f;  // units a cart's read-back may be off its placed pose before it is called strayed
	inline constexpr float kFar = 600.0f;    // units a riding player's root may be off the server's cart (the probe's limit)
	inline constexpr double kGrace = 5.0;    // s after a player is seated before kFar is judged (the seat order and the first pose arrive apart)
	inline constexpr double kBring = 5.0;    // s between two tries to bring a cart that is not loaded to its rider

	struct V3
	{
		float x{}, y{}, z{};
	};
	struct Pose
	{
		V3    at;
		float yaw{};  // radians
	};

	inline V3 ToWorld(const V3& a_origin, float a_yaw, const V3& a_local)
	{
		const float c = std::cos(a_yaw), s = std::sin(a_yaw);
		return { a_origin.x + a_local.x * c + a_local.y * s, a_origin.y - a_local.x * s + a_local.y * c, a_origin.z + a_local.z };
	}

	// The cart on its horse: the hitch is the cart's origin in the horse's frame, a_dyaw the cart's heading less the horse's.
	inline Pose Cart(const Pose& a_horse, const V3& a_hitch, float a_dyaw) { return { ToWorld(a_horse.at, a_horse.yaw, a_hitch), a_horse.yaw + a_dyaw }; }

	// A seat on the cart: the seat's spot in the cart's frame, its facing in degrees from the cart's heading.
	inline Pose Seat(const Pose& a_cart, const V3& a_seat, float a_faceDeg) { return { ToWorld(a_cart.at, a_cart.yaw, a_seat), a_cart.yaw + a_faceDeg * 3.14159265f / 180.0f }; }

	// The inverse of ToWorld: a world point in the frame at a_origin heading a_yaw.
	inline V3 ToLocal(const V3& a_origin, float a_yaw, const V3& a_world)
	{
		const float c = std::cos(a_yaw), s = std::sin(a_yaw);
		const float dx = a_world.x - a_origin.x, dy = a_world.y - a_origin.y;
		return { dx * c - dy * s, dx * s + dy * c, a_world.z - a_origin.z };
	}
	// A heading less a frame's, in degrees, in (-180, 180].
	inline float FaceDeg(float a_frameYaw, float a_yaw)
	{
		float d = std::fmod((a_yaw - a_frameYaw) * 180.0f / 3.14159265f, 360.0f);
		if (d > 180.0f) {
			d -= 360.0f;
		} else if (d <= -180.0f) {
			d += 360.0f;
		}
		return d;
	}
	// Where the ENGINE has a player in the cart's frame (the diagnosis: with the engine's own seat, `src engine`, this is the vanilla
	// seat's offset from the server's cart, the number slot 1's table row should hold; with `src server` it is what the engine left of
	// our last write: equal to the row when nothing fights it).
	inline Pose EngineSeat(const Pose& a_cart, const V3& a_root, float a_yaw) { return { ToLocal(a_cart.at, a_cart.yaw, a_root), FaceDeg(a_cart.yaw, a_yaw) }; }

	inline float Flat(const V3& a_a, const V3& a_b) { return std::hypot(a_a.x - a_b.x, a_a.y - a_b.y); }

	// The cart reference is not where it was placed: not loaded here, or its read-back is off the placed pose (something else wrote it).
	constexpr bool Strayed(bool a_loaded, float a_off) { return !a_loaded || a_off > kStray; }

	// ---- the seat facts and the seat table ---------------------------------------------------------------------------------------
	inline constexpr int           kSlots = 8;                    // rideseats.rs MAX_SLOTS
	inline constexpr std::uint32_t kCharacter = 0x40000000u;       // sk/net/StatePipe.h kCharacter (rideseats.rs `subject`)
	inline constexpr float         kLeft = 150.0f;                // units a seated body's owner's streamed root may be off the seat before the line says LEFT
	constexpr std::uint32_t Subject(std::uint16_t a_player) { return kCharacter | a_player; }
	// The party slot a `ride` fact's value names: 1..kSlots while riding, 0 otherwise (no fact reads -1: client StatePipe LedgerValue).
	constexpr int Slot(std::int32_t a_fact) { return a_fact >= 1 && a_fact <= kSlots ? static_cast<int>(a_fact) : 0; }

	struct SeatRow
	{
		bool          have{ false };
		std::uint32_t cart{ 0 };
		V3            at;             // in the cart's frame
		float         faceDeg{ 0.0f };  // from the cart's heading
	};
	using SeatTable = std::array<SeatRow, kSlots + 1>;  // [slot]; [0] unused

	namespace detail
	{
		inline std::string_view Word(std::string_view& a_s)
		{
			while (!a_s.empty() && a_s.front() == ' ') {
				a_s.remove_prefix(1);
			}
			const auto n = (std::min)(a_s.find(' '), a_s.size());
			const auto w = a_s.substr(0, n);
			a_s.remove_prefix(n);
			return w;
		}
		template <class T>
		inline bool Int(std::string_view a_w, T& a_out, int a_base)
		{
			const auto r = std::from_chars(a_w.data(), a_w.data() + a_w.size(), a_out, a_base);
			return !a_w.empty() && r.ec == std::errc{} && r.ptr == a_w.data() + a_w.size();
		}
		// (a plain decimal with an optional sign and fraction, the server's `{:.2}`; no exponent, no locale)
		inline bool Dec(std::string_view a_w, float& a_out)
		{
			bool neg = false, digit = false;
			if (!a_w.empty() && (a_w.front() == '-' || a_w.front() == '+')) {
				neg = a_w.front() == '-';
				a_w.remove_prefix(1);
			}
			double v = 0.0, scale = 0.0;
			for (const char ch : a_w) {
				if (ch == '.' && scale == 0.0) {
					scale = 1.0;
				} else if (ch >= '0' && ch <= '9') {
					digit = true;
					if (scale == 0.0) {
						v = v * 10.0 + (ch - '0');
					} else {
						scale *= 0.1;
						v += (ch - '0') * scale;
					}
				} else {
					return false;
				}
			}
			a_out = static_cast<float>(neg ? -v : v);
			return digit;
		}
	}

	// `shieldkin.ride seats`' payload into a table: the whole list each time (empty: the ride is over, no row). A row that does not
	// read (a slot outside 1..kSlots, a missing or bad number) is left out; the rows read are returned.
	inline int ParseSeats(std::string_view a_payload, SeatTable& a_out)
	{
		a_out = SeatTable{};
		int n = 0;
		while (!a_payload.empty()) {
			const auto end = (std::min)(a_payload.find(';'), a_payload.size());
			auto       item = a_payload.substr(0, end);
			a_payload.remove_prefix((std::min)(end + 1, a_payload.size()));
			int     slot = 0;
			SeatRow r;
			if (detail::Int(detail::Word(item), slot, 10) && detail::Int(detail::Word(item), r.cart, 16) && detail::Dec(detail::Word(item), r.at.x) &&
				detail::Dec(detail::Word(item), r.at.y) && detail::Dec(detail::Word(item), r.at.z) && detail::Dec(detail::Word(item), r.faceDeg) &&
				detail::Word(item).empty() && slot >= 1 && slot <= kSlots && !a_out[slot].have) {
				r.have = true;
				a_out[slot] = r;
				++n;
			}
		}
		return n;
	}
	// The row of a `ride` fact's value (nullptr: not riding, or the table has no such row yet).
	inline const SeatRow* RowOf(const SeatTable& a_t, std::int32_t a_fact)
	{
		const int s = Slot(a_fact);
		return s && a_t[s].have ? &a_t[s] : nullptr;
	}

	// Another player's body rides its seat (placed at the server's pose + its slot's row, not at its owner's streamed root): the switch,
	// the server's fact and row for it, and a pose of the server's for its cart. Anything missing: the body follows its owner's root.
	constexpr bool BodySeated(bool a_gate, bool a_row, bool a_serverPose) { return a_gate && a_row && a_serverPose; }
	// The line's LEFT: the body is held on its seat while its owner's own root is elsewhere (the owner's game does not hold it there,
	// or its story unseated it before the server's fact ended).
	constexpr bool Left(float a_rootOff) { return a_rootOff > kLeft; }

	// What a seated player's position comes from this frame.
	enum class Source
	{
		kNone,    // nothing holds the player (no seat, or nothing to read)
		kEngine,  // the engine's own SetVehicle (the first party slot gets no SeatOffset: the script's seat)
		kCart,    // the cart reference's read-back (the path before the switch)
		kServer,  // the server's horse pose, the hitch and the seat
	};
	// a_seat: the story gave this game a `ShieldKin.SeatOffset` (slots 2+). a_fact: the server's `ride` fact names this player a slot the
	// seat table has a row for (every slot, the host's too). With the switch the fact's row is the seat, the offset only without one.
	constexpr Source Pick(bool a_gate, bool a_vehicle, bool a_seat, bool a_fact, bool a_serverPose, bool a_cartLoaded)
	{
		if (!a_vehicle) {
			return Source::kNone;
		}
		if (a_gate && a_fact && a_serverPose) {
			return Source::kServer;
		}
		if (!a_seat) {
			return Source::kEngine;
		}
		if (a_gate && a_serverPose) {
			return Source::kServer;
		}
		return a_cartLoaded ? Source::kCart : Source::kNone;
	}
	// Whose word the seat's spot is under kServer: the fact's row, else the story's offset. ("engine": neither.)
	constexpr const char* By(bool a_gate, bool a_seat, bool a_fact) { return a_gate && a_fact ? "fact" : a_seat ? "offset" : "engine"; }
	// The held player's FACING is written only for a seat with the story's offset (slots 2+, as before). Slot 1's row has a measured
	// spot but a guessed facing (story.rs `ride_seat`): the host keeps its engine seat's facing until the `eng` column has measured it.
	constexpr bool FaceHeld(bool a_seat) { return a_seat; }
	constexpr const char* Name(Source a_s)
	{
		return a_s == Source::kServer ? "server" : a_s == Source::kCart ? "cart" : a_s == Source::kEngine ? "engine" : "none";
	}

	// The probe's verdict for one second of one game: a riding player further than kFar from the server's cart, after the grace.
	constexpr bool Far(bool a_serverPose, double a_seatedFor, float a_off) { return a_serverPose && a_seatedFor >= kGrace && a_off > kFar; }

	// ---- (r860) MQ101's opening with a cart of one's own (server owncarts.rs, docs/design/mq101-own-carts.md section 3) ----
	// Each game is streamed its own copy of the conversation cart (the same forms, on its own road) until the fold at Helgen's gate; the
	// fact `shieldkin.ride own` is "1" while the players ride apart and "" at the fold and when the ride ends.
	constexpr bool OwnOn(std::string_view a_payload) { return a_payload == "1"; }

	// ([Experimental] CartKeyframed) A cart named by `shieldkin.ride hitch` is a server puppet: keyframed (nothing pushes or tips it), its
	// pitch and roll 0 (the server has none), its place and heading the server's. Once per 3D: again after the cart's 3D is reloaded
	// (a_same3D false); when the ride ends (not hitched) its own motion type is put back on the 3D it was taken from, else forgotten (a
	// new 3D is the engine's own already).
	enum class CartMotion
	{
		kNone,     // nothing to do
		kSet,      // keyframe it (keep its motion type to put back)
		kRestore,  // put its own motion type back, then forget it
		kForget,   // forget it (its keyframed 3D is gone)
	};
	constexpr CartMotion CartStep(bool a_gate, bool a_hitched, bool a_loaded, bool a_same3D, bool a_keyed)
	{
		if (a_hitched) {
			return a_gate && a_loaded && !(a_keyed && a_same3D) ? CartMotion::kSet : CartMotion::kNone;
		}
		if (!a_keyed) {
			return CartMotion::kNone;
		}
		return a_loaded && a_same3D ? CartMotion::kRestore : CartMotion::kForget;
	}
	// The cart's pitch and roll this frame: 0 under the switch (a keyframed puppet), else what it has (as before).
	constexpr float CartTilt(bool a_gate, float a_now) { return a_gate ? 0.0f : a_now; }

	// ([Experimental] RideOwnBring) A cart or rider of the ride that is not loaded here is brought to the player (MoveTo) when the
	// server's place for it is within kBringNear of the player (as before); while the players ride apart, within kBringOwn: wider, but
	// inside the loaded grid round the player (uGridsToLoad 5: 2 cells, 8192, to the loaded edge), so once placed it stays loaded.
	inline constexpr float kBringNear = 2048.0f;
	inline constexpr float kBringOwn = 6144.0f;
	constexpr bool Bring(bool a_gate, bool a_own, float a_dist) { return a_dist < kBringNear || (a_gate && a_own && a_dist < kBringOwn); }

	// ([Experimental] RideOwnHide) Every other player's body is hidden (its 3D culled) while the players ride apart.
	constexpr bool HideOthers(bool a_gate, bool a_own) { return a_gate && a_own; }

	// ([Experimental] RideOwnFirstSeat) The first seat of one's own road can be thousands of units from the new game's spawn. A seat
	// further than kFarSeat from the player is reached under a fade: to black (kFadeOut), then the move (the cells load round the seat;
	// the cart and riders are brought), then back from black once the cart is drawn at the seat or after kFadeMax. Not again for
	// kJumpAgain after one (a seat the engine will not take does not flash the screen every few seconds). No headset assumption: the
	// fade is the engine's (FadeOutGame; VR's FadeOutGameRemain to hold black).
	inline constexpr float  kFarSeat = 4096.0f;
	inline constexpr double kFadeOut = 0.6;
	inline constexpr double kFadeMax = 6.0;
	inline constexpr double kJumpAgain = 30.0;
	enum class Jump
	{
		kHold,     // no jump: hold the seat as usual
		kFadeOut,  // start the fade to black; do not move yet
		kWait,     // going black: do not move yet
		kMove,     // black: hold the seat (the move), stay black
		kFadeIn,   // hold the seat, fade back in: the jump is over
	};
	// ([Experimental] RideSeatJumpOnce, r1121) Where that distance is measured from. The engine's own vehicle link puts our root back at the
	// ride's start every frame before our write (d475j, 29 Dec: read (22617,-94852,14042) from the first second to the last while the seat
	// went 15,000 units on), so once we hold the seat the place read says nothing of where the player is seen: every game went black
	// again each kJumpAgain, 6 times a ride. Held: from where we last put it, so only a seat that itself leaps kFarSeat is a jump.
	constexpr V3 JumpFrom(bool a_gate, bool a_held, V3 a_wrote, V3 a_read) { return a_gate && a_held ? a_wrote : a_read; }
	// a_active: a jump under way, a_since: s since its fade began, a_sinceLast: s since the last jump ended, a_off: the seat's distance
	// from the player now (flat), a_cartHere: the cart is loaded and drawn at the seat.
	constexpr Jump FirstSeat(bool a_gate, bool a_active, double a_since, double a_sinceLast, float a_off, bool a_cartHere)
	{
		if (!a_active) {
			return a_gate && a_off > kFarSeat && a_sinceLast >= kJumpAgain ? Jump::kFadeOut : Jump::kHold;
		}
		if (a_since < kFadeOut) {
			return Jump::kWait;
		}
		return a_cartHere || a_since >= kFadeMax ? Jump::kFadeIn : Jump::kMove;
	}
}

