#pragma once

#include <array>

namespace shieldkin::hands
{
	// Remote VR players' arms: two-bone IK (upper arm + forearm, twist bones follow) so each hand
	// reaches its remote controller, elbows down/back/out. Applied from the replica task each frame,
	// after the engine's animation pass. (Character::UpdateAnimation, vtable 0x7D, is never called
	// for NPCs on VR - their graphs update elsewhere - so a vtable hook there does nothing.)

	// Game thread: world-space hand targets for a replica body (remote VR player). Cleared bodies
	// keep their engine animation.
	void SetTargets(RE::FormID a_body, const RE::NiPoint3& a_left, const RE::NiPoint3& a_right, const std::array<std::uint8_t, 10>& a_fingers);
	void Clear(RE::FormID a_body);

	// Hooks BSFadeNode's scene-graph world updates; for tracked replica roots the arm IK runs right
	// after the engine's pass (bones animated, world computed, before render). Tunable hands.mode:
	// 0 off, 1 from the per-frame task (races the animation: taffy wrists), 2 after the world update.
	void Install();
	void Track(RE::Actor* a_body);  // (re)register a body's current 3D root

	// Solve a body's arms now.
	void ApplyNow(RE::Actor* a_body);
}
