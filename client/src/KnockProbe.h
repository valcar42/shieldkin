#pragma once

#include <string>

// Ragdoll stage 4's in-game probe (docs/design/ragdoll.md, docs/re/RAGDOLL.md 2): where a living actor goes to ragdoll from
// Unrelenting Force. Gate [Experimental] KnockProbe (default 0; the probe scene turns it on). Dev only, read-only on the game:
// - every call of AIProcess::KnockExplosion (+0x686920, the only way a living actor goes to ragdoll in the code read so far) is
//   logged with its actor, location, magnitude and the return addresses above it (module offsets): the shout's path, if it
//   takes this one;
// - every loaded actor's knock state is logged on change (whether it went down at all, by whatever path);
// - "!knockprobe <spell hex>": our player casts that spell (VoiceUnrelentingForce1/2/3: 00013E09 / 00013F39 / 00013F3A) at the
//   nearest loaded actor that is not a server puppet here, the engine's own cast (MagicCaster::CastSpellImmediate).
namespace shieldkin::knockprobe
{
	void Install();                          // after data load
	void Update();                           // per frame, game thread
	bool Command(const std::string& a_cmd);  // "!knockprobe ..."; true if it was one
}
