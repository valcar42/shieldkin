#pragma once
// MQ101's keep: a player who came in by the side the party did not choose is put where the chosen side's door brings one in
// (client/src/Quests.cpp, the side doors). Engine-free so client/test/side_door_rules_test.cpp checks it.
#include <array>
#include <cmath>
#include <cstdint>

namespace shieldkin::sidedoor
{
	// Where player `a_id` is put, from the door's arrival marker (x, y, z, its heading: 0 north, clockwise; forward is (sin, cos)).
	// The marker faces into the way on (the engine walks one in along it), so each player is 0, 80 or 160 FORWARD of it by their id
	// (m6v: three on one spot stacked their bodies), never behind it: mq-run round 29's Freya, 220 behind the west passage's marker,
	// landed past its floor, fell to z -5042 and came up on the floor below, 2500 short of Hadvar. A little above the marker, so the
	// body is never placed inside the floor.
	inline std::array<float, 3> ArrivalSpot(float a_x, float a_y, float a_z, float a_heading, std::uint16_t a_id)
	{
		const float ahead = 80.0f * static_cast<float>((a_id + 2) % 3);
		return { a_x + ahead * std::sin(a_heading), a_y + ahead * std::cos(a_heading), a_z + 8.0f };
	}
}
