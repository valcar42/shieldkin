#pragma once
// GENERATED from tools/linux/use_facts.json by tools/test/test_use_facts_table.py --write; do not edit by hand.
// (mq-run round 292) The activators whose script acts only for the local player: one player's use changes only that player's
// game, so the party shares it as the `use` fact (StatePipe.h Cls::kUse; the server's copy: statepipe.rs use_table).
#include <algorithm>
#include <array>
#include <cstdint>

namespace sk::net::usefacts
{
	inline constexpr std::array<std::uint32_t, 1> kTable{ {
		0x000511A4,  // dunKarthspirePlatePuzzleLeverSCRIPT
	} };

	inline constexpr bool InTable(std::uint32_t a_form)
	{
		return std::find(kTable.begin(), kTable.end(), a_form) != kTable.end();
	}
}
