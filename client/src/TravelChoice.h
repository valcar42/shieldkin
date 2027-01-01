#pragma once

// Party travel: WHICH trip a game proposes for a wish (Travel.cpp `Choose` gathers the game's facts and sends what this answers).
// Pure: std only, no engine types, no logging, so client/test/travel_choice_test.cpp runs it on any machine
// (tools/test/test_travel_choice.py).

#include <cmath>
#include <cstdint>
#include <limits>
#include <vector>

namespace shieldkin::travel
{
	inline constexpr float kStopRange = 3500.0f;        // a carriage is boarded this near its capital's marker (the server allows 4000)
	inline constexpr float kGain = 8000.0f;             // a trip must leave the walk at least this much shorter
	inline constexpr float kViaWalk = 40000.0f;         // (round 275) a carriage-city trip only when its carriage's drop is this far a walk
	inline constexpr float kWalkToStopGain = 20000.0f;  // a walk to a stop is suggested when stop + ride beats the walk by this
	inline constexpr float kMapOverCart = 2000.0f;      // a map trip is preferred to a carriage that ends no more than this nearer

	// The hold capitals the carriages go to (Skyrim.esm ids; the server holds the same table, server-rs/src/travel.rs CAPITALS, and
	// trusts only the ids): the capital's map marker, where the carriage drops its riders (Tamriel), and whether one leaves from there.
	struct Capital
	{
		std::uint32_t marker;
		float         x, y, z;
		bool          stop;
	};
	inline constexpr Capital kCapitals[] = {
		{ 0x162CE, 17412.5f, -11381.7f, -4735.9f, true },   // Whiterun (drop 00108D8D)
		{ 0x4D0F4, -73699.7f, 99757.7f, -10873.4f, true },  // Solitude (000B09FF)
		{ 0x1C390, 172723.1f, -91017.9f, 11103.4f, true },  // Riften (000B0A00)
		{ 0x1C38A, -170421.0f, 5679.7f, -4064.7f, true },   // Markarth (000B09FE)
		{ 0x38436, 135070.2f, 25509.2f, -12561.4f, true },  // Windhelm (000B0EF6)
		{ 0x1773A, 30808.0f, 106138.0f, -13921.0f, false },  // Dawnstar
		{ 0x17760, -30296.0f, -86284.0f, -3107.0f, false },  // Falkreath
		{ 0x177B0, -38640.0f, 66734.0f, -13244.0f, false },  // Morthal
		{ 0x177EF, 109208.0f, 102864.0f, -9013.0f, false },  // Winterhold
	};

	namespace choice
	{
		inline constexpr float kFar = (std::numeric_limits<float>::max)();

		inline float Dist2(float a_x, float a_y, float b_x, float b_y) { return std::sqrt((a_x - b_x) * (a_x - b_x) + (a_y - b_y) * (a_y - b_y)); }

		// One of the game's map markers (every one it knows, whatever its worldspace: a capital's "can travel to" is read from them).
		struct Marker
		{
			std::uint32_t id{};       // the server's id
			float         x{}, y{};
			bool          travel{};   // the map lets the player travel to it
			bool          inWorld{};  // it is in the goal's worldspace (Tamriel's frame for the five cities)
		};

		struct Input
		{
			float               px{}, py{};  // the player
			bool                here{};      // the player is outdoors in the goal's worldspace
			bool                tamriel{};   // that worldspace is Tamriel (the carriages run there)
			float               gx{}, gy{};  // the goal
			std::vector<Marker> markers;
			bool                viaFarOnly{ true };  // (the gate ViaFarOnly, round 275)
		};

		enum class Kind
		{
			None,        // no trip helps
			Map,         // fast travel to markers[map]
			Cart,        // standing at `from`'s stop: its carriage to `to`
			WalkToStop,  // walk to `from`'s stop, then its carriage to `to` (nothing is asked)
			Via,         // fast travel to the carriage city `from`, then its carriage to `to`
		};

		struct Choice
		{
			Kind           kind{ Kind::None };
			int            map{ -1 };  // (Map) the index in Input::markers
			const Capital* from{};     // (Cart, WalkToStop) the stop; (Via) the carriage city
			const Capital* to{};       // the carriage's destination
			// what the log line prints
			float cur{ kFar };    // the walk from here
			float rMap{ kFar };   // the nearest travel marker to the goal: its distance from the goal
			float rCart{ kFar };  // the carriage's drop nearest the goal (not the stop's own)
			float rVia{ kFar };   // the same from the best carriage city
			float stopD{ kFar };  // the nearest stop the party can use: its distance from here
		};

		inline bool CanTravel(const Input& a_in, std::uint32_t a_id)
		{
			for (const auto& m : a_in.markers) {
				if (m.id == a_id && m.travel) {
					return true;
				}
			}
			return false;
		}

		inline Choice Choose(const Input& a_in)
		{
			Choice         o;
			const float    px = a_in.px, py = a_in.py, gx = a_in.gx, gy = a_in.gy;
			const Capital* bestCart = nullptr;
			const Capital* stop = nullptr;
			o.cur = a_in.here ? Dist2(px, py, gx, gy) : kFar;
			for (int i = 0; i < static_cast<int>(a_in.markers.size()); ++i) {
				const auto& m = a_in.markers[i];
				if (!m.inWorld) {
					continue;
				}
				const float r = Dist2(m.x, m.y, gx, gy);
				if (m.travel && r < o.rMap) {
					o.rMap = r, o.map = i;
				}
			}
			const bool carts = a_in.here && a_in.tamriel;  // (the carriages run in Tamriel)
			if (carts) {
				for (const auto& c : kCapitals) {
					const float d = Dist2(c.x, c.y, px, py);
					if (c.stop && CanTravel(a_in, c.marker) && d < o.stopD) {
						o.stopD = d, stop = &c;
					}
				}
				for (const auto& c : kCapitals) {
					const float r = Dist2(c.x, c.y, gx, gy);
					if (&c != stop && r < o.rCart) {  // (any of the nine, as the drivers offer them)
						o.rCart = r, bestCart = &c;
					}
				}
			}
			// a map trip to a carriage city the party can travel to, then its carriage (far from any stop: Haafingar to Riften by
			// Whiterun's carriage when Whiterun is discovered)
			const Capital* via = nullptr;
			const Capital* viaTo = nullptr;  // (the carriage's destination: its drop nearest the goal)
			if (carts) {
				for (const auto& c : kCapitals) {
					if (!c.stop || !CanTravel(a_in, c.marker)) {
						continue;
					}
					for (const auto& d : kCapitals) {
						const float r = Dist2(d.x, d.y, gx, gy);
						if (&d != &c && r < o.rVia) {
							o.rVia = r, via = &c, viaTo = &d;
						}
					}
				}
			}
			const bool atStop = stop && o.stopD <= kStopRange;
			const bool mapHelps = o.map >= 0 && o.rMap < o.cur - kGain;
			const bool cartHelps = atStop && bestCart && o.rCart < o.cur - kGain;
			// (mq-run round 275, batch-1203-0647 leg 08) never a flight to another city's carriage when its ride ends a short walk from here:
			// at Riften Military Camp, 12045 from Riften's drop, Bjorn's game asked trip 8 back to Whiterun (150,000 away) "then a carriage"
			const bool viaFar = !a_in.viaFarOnly || (viaTo && Dist2(viaTo->x, viaTo->y, px, py) >= kViaWalk);
			const bool viaHelps = !atStop && via && viaFar && o.rVia < o.cur - kGain && o.rVia + kGain < (mapHelps ? o.rMap : o.cur) && !(stop && o.stopD < kGain && stop == via);
			// (round 412) chosen by OUTCOME, not by the order the plans are looked at: each plan that helps is scored by the walk left when
			// it is complete, and the least wins (a tie: the earlier below). Before, a map trip was taken before the walk to a stop was
			// looked at: on Whiterun's gate landing, 4449 from its carriage (beyond kStopRange), the game flew back to Solitude Military
			// Camp (58996 from Ustengrav's door) instead of walking to the carriage that ends 26482 from it; at the camp it flew to
			// Whiterun for that carriage: 164 trips (batch-1207-0256 leg 5c).
			//   Via         the ride's end (it helps only when that beats the map trip by kGain: so it wins whenever it helps)
			//   Map         its marker, less kMapOverCart (a map trip about as good as a ride is taken instead)
			//   Cart        the ride's end
			//   WalkToStop  the walk to the stop PLUS the ride's end: the walk is this plan's cost
			const bool walkHelps = !atStop && stop && bestCart && o.stopD + o.rCart < o.cur - kWalkToStopGain;
			float      best = kFar;
			const auto take = [&](bool a_helps, float a_left, Kind a_kind, const Capital* a_from, const Capital* a_to) {
				if (a_helps && a_left < best) {
					best = a_left, o.kind = a_kind, o.from = a_from, o.to = a_to;
				}
			};
			take(viaHelps, o.rVia, Kind::Via, via, viaTo);
			take(mapHelps, o.rMap - kMapOverCart, Kind::Map, nullptr, nullptr);
			take(cartHelps, o.rCart, Kind::Cart, stop, bestCart);
			take(walkHelps, o.stopD + o.rCart, Kind::WalkToStop, stop, bestCart);
			return o;
		}
	}
}
