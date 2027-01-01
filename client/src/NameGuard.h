#pragma once

namespace shieldkin::nameguard
{
	// ([Experimental] NameBaseGuard, mq-run round 69; EngineGuards.h) the display name's fall-back through a reference's ExtraLeveledCreature
	// never calls into a freed form: the host's crash at SkyrimVR.exe+02A771C. Installs one call hook (+0x2A770C) when the gate is on.
	void Install();
}
