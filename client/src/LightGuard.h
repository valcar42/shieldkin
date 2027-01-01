#pragma once

namespace shieldkin::lightguard
{
	// ([Experimental] EnableFadeLightGuard, mq-run round 139; EngineGuards.h LightFinishRunsAsIs) the end of a script Enable's fade-in never
	// writes through the null NiLight of an ExtraLight an actor kept after putting away its torch: the crash at SkyrimVR.exe+02318D3 on a
	// Riften Guard (docs/re/crash-enable-guard.md). Installs one call hook (+0x9CBABA) when the gate is on.
	void Install();
}
