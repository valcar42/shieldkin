#pragma once

namespace shieldkin::movediagguard
{
	// ([Experimental] MoveDiagGuard, r686; EngineGuards.h SafeCat) the engine's unused diagnostic text after a failed movement-configuration
	// match (FUN_14115CB80) is cut to its 260-byte buffers instead of failing strcat_s: Freya's crash at SkyrimVR.exe+115D6EF at a Blood
	// Dragon's 3D load (docs/re/crash-dragon-movement-diag.md). Redirects that function's 12 strcat_s calls when the gate is on and every
	// one of them is checked to be this build's; otherwise leaves the code alone.
	void Install();
}
