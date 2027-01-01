#pragma once

#include "sk/net/Protocol.h"

#include <array>

namespace shieldkin::gestures
{
	// Hand gestures, detected from how you actually hold the controller (no buttons to "toggle"):
	//   Middle finger: index curled on the trigger, middle finger lifted off the grip, the other
	//   fingers still holding the handle; hand raised, palm facing your own face (so the back of the
	//   hand faces whoever it's aimed at). Other players see it (finger curls ride every pose).
	//   Held for more than 1 s, aimed at an NPC within 2 m, it provokes them like a damageless
	//   slap: in a session the server is asked and runs their fight (r1015); alone, this engine does.
	// Tunables: gesture.palmAxis (0 x, 1 y, 2 z of the wand node), gesture.palmSign (right hand;
	// left is mirrored), gesture.holdSeconds, gesture.range (units). While the finger pose is held,
	// a "gesture-cal" log line shows every axis' alignment for calibration.

	// Input (game thread): trigger and grip state per hand.
	void OnButton(const RE::ButtonEvent* a_event);

	// Per frame (game thread): pose detection, hold timers, provocation.
	void Update(float a_delta);

	// Dev: provoke whoever is in front of the headset within gesture.range (tests the reaction path).
	void OffendAhead();
	// Dev (r1015): the gesture at the NPC the server knows by this id, wherever our hand is.
	void OffendId(std::uint32_t a_serverId);

	// Network thread: the server's answer to a provocation of ours (`shieldkin.coop provoked <id> <1|0>`). (r1015)
	void OnModEvent(const sk::net::ModEvent& a_event);

	// Current finger curls to send: L thumb..pinky, R thumb..pinky (0 open .. 255 curled).
	std::array<std::uint8_t, 10> Fingers();
}
