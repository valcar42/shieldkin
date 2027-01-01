#pragma once
// (r1023, class AB step C; [Experimental] CastInDigest; docs/re/WIRE.md) What this game's desync digest says of a character a quest of the
// server's created (its id FDxxxxxx is no form here). Engine-free: client/test/cast_digest_rules_test.cpp.
//
// The cause: the digest found each subject by its form, so such a character was never in it: MQ101's Headsman was on no screen of build 460b and
// every desync line read SYNCED. With the gate it is the body this game shows for it (npcs::CastBody), and having none is an answer (`x`).
//
// (r1056; [Experimental] SpawnsInDigest) The same for the server's own spawns (NetIds, FExxxxxx): 467's stall-mq105-80-push, the phantom FE000001 lay
// dead in all three games 0.07 s after the server's word, and each answered `-` for it: "attached there, and never compared" to the scene's end.

#include "ServerMadeRules.h"

#include <cstdint>
#include <string>

namespace shieldkin::castdigest
{
	// Whether the subject is looked up as a body and not as a form. a_cast: CastInDigest; a_spawns: SpawnsInDigest.
	constexpr bool ByBody(bool a_cast, bool a_spawns, std::uint32_t a_subject)
	{
		return (a_cast && servermade::StoryMade(a_subject)) || (a_spawns && servermade::NetId(a_subject));
	}

	enum class Sees : std::uint8_t
	{
		kNobody,     // no body, or one in no cell: this screen shows nobody
		kElsewhere,  // a body in a cell we have not attached, or whose 3D a class needs and is not built: nothing to say yet
		kHere,       // its value is the engine's, in the cell its body is in
	};
	// a_needs3d: the class reads the loaded body (death); enable is shown while the cell is attached (a disabled one has no 3D).
	constexpr Sees Of(bool a_body, bool a_inCell, bool a_attached, bool a_needs3d, bool a_has3d)
	{
		return !a_body || !a_inCell ? Sees::kNobody : a_attached && (!a_needs3d || a_has3d) ? Sees::kHere : Sees::kElsewhere;
	}

	// The shown half of a `dv` entry (server-rs/src/desync.rs parse_dv). a_here: shown, in the cell that was asked about. Nobody: only for a
	// character the server made; a placed thing that is not here may only be unloaded, as before.
	inline std::string Word(bool a_byBody, Sees a_sees, bool a_here, std::int32_t a_value)
	{
		return a_byBody && a_sees == Sees::kNobody ? "x" : a_here ? std::to_string(a_value) : "-";
	}
}
