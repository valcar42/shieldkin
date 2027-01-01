#pragma once

namespace shieldkin::pathguard
{
	// ([Experimental] RiderPathGuard, mq-run round 77; EngineGuards.h PathAskable) the movement path arbiter never asks an empty path whether
	// it is usable: Bjorn's first-launch crash at SkyrimVR.exe+1116B82 (Helgen's arriving riders, docs/re/crash-rider-path-and-job-graph.md).
	// Installs one call hook (+0x111DBEC) when the gate is on.
	void Install();
}
