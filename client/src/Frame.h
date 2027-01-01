#pragma once

#include <functional>

namespace shieldkin::frame
{
	// Hooks PlayerCharacter::Update (VR vtable slot 0xAF, checked in SkyrimVR.exe 1.4.15): runs once
	// per game frame on the main thread. Replicas are driven from here so every rendered frame gets
	// exactly one, time-correct move (a free-running task gave some frames two moves and some none).
	void Install(std::function<void(float)> a_onFrame);

	// Frames per second over the last report window (diagnostics).
	float Rate();
}
