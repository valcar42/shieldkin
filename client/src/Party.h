#pragma once

#include "sk/net/Protocol.h"

#include <string>
#include <string_view>

namespace shieldkin::party
{
	// Party calls (docs/design/party-calls.md; sk/net/PartyCall.h): "Wait!", "Follow me!", "MEDIC!" ... from one
	// player to the others, as a ModEvent the server relays to everyone. Off unless [Party] Calls=1 in ShieldKin.ini.
	// The HUD shows each call heard ("Bjorn: Wait!") and each one made; the eyes file lists the ones heard lately
	// (tools/linux/brain_play.py hears them there). Sending is a dev command for now ("!call <name> [target hex]",
	// what brain_play writes for its brain's call); a VR radial menu or voice can come later.

	bool Enabled();

	// Game thread: say a call (by its name in sk::net::party::kCalls), from where the player stands and faces. The
	// target: a form id (0: none; "target" with none takes the crosshair's actor; help, medic and down the player).
	bool Say(std::string_view a_call, std::uint32_t a_target = 0);

	// Network thread: a ModEvent came in (anything not a party call is ignored).
	void OnModEvent(const sk::net::ModEvent& a_event);

	// Per frame (game thread): the HUD notices of the calls heard.
	void Update();

	// The calls heard in the last 30 s, newest first, as JSON for the eyes file:
	// [{"from":"Bjorn","id":3,"call":"wait","pos":[x,y,z],"heading":h,"target":"0001ABCD","age":1.2}, ...]
	std::string HeardJson();
}
