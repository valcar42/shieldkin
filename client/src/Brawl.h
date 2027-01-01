#pragma once

#include <string>

namespace shieldkin::brawl
{
	// BRAWL (Body Response And Weighted Limbs), our own active-ragdoll layer (docs/design/brawl.md). P0a: the lifecycle core. Up to [BRAWL] MaxActive actors near
	// our player get their ragdoll put in the world with the engine's own calls (the path of Papyrus ForceAddRagdollToWorld),
	// and taken out again with the engine's own remove, only after the actor is checked valid in this frame and world. No
	// engine pointer is kept across frames and no reference is ever taken on an engine Havok object; on a world change
	// everything is forgotten without an engine call (the engine's own teardown removes ragdolls, as it does for corpses).
	// Off unless [Experimental] Brawl=1; never runs while PLANCK (activeragdoll.dll) is loaded.

	// After data load: the menu sink (the Loading Menu opening is our earliest sign of a world change).
	void Install();

	// Per frame, game thread (Frame.cpp's PlayerCharacter::Update hook).
	void Update(float a_delta);

	// Per frame, game thread, whatever the gate: the launch watch ([BRAWL] Watch=1), the same test on every nearby actor under
	// any layer (ours, PLANCK, none), for the stress comparison.
	void Watch(float a_delta);

	// Dev: "!brawl" (stats now), "!brawl max <n>", "!brawl off|on", "!brawl probe"; true if it was one.
	bool Command(const std::string& a_cmd);
}
