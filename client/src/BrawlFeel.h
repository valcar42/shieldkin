#pragma once

#include <string>

namespace shieldkin::brawl::feel
{
	// The feel logger (docs/design/brawl.md, "Feel parity"): per frame, the ragdoll bodies and animated target bones of the
	// actors near the player, the player's hands, the actors' states and the frame time, written as "FeelLog v1" (the spec is
	// in tools/linux/feel_score.py's docstring). It only reads engine state, so it runs the same with PLANCK loaded, with ours
	// and with neither. Dev builds, [BRAWL] FeelLog=1; a run is framed by "!feel start <scenario> <layer>" ... "!feel stop".

	// Per frame, game thread.
	void Update();

	// A contact BRAWL resolved this frame (a 'C' record when a run is being logged): the struck body, the source (2 left hand,
	// 3 right hand, 4 weapon, 6 thrown, 7 static), the point (game units), the direction and the impulse (N*s, 0 if none applied).
	void Contact(std::uint32_t a_actor, std::uint8_t a_index, std::uint8_t a_source, const RE::NiPoint3& a_point, const RE::NiPoint3& a_dir, float a_impulse);

	// "!feel start <scenario> <layer>", "!feel mark <text>", "!feel stop"; true if it was one.
	bool Command(const std::string& a_cmd);
}
