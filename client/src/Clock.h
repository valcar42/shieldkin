#pragma once

#include "sk/net/Protocol.h"

#include <string>

namespace shieldkin::clock
{
	// The world clock (docs/design/world-clock.md; server-rs/src/clock.rs). Off unless [Experimental] WorldClock=1 and the
	// server was started with --world-clock.
	//
	// The server owns one clock: game days passed (the fraction is the time of day) and the timescale. This game
	//   - sends its reading and place every 5 s (`state`) and is answered with the party's clock (`time`);
	//   - follows it: a small difference is slewed (the game's own timescale is nudged for a few seconds, so the sun moves a little
	//     faster or slower, nothing jumps); a large one is snapped (the date, hour and days passed are set) where that is not
	//     jarring: behind a loading screen or a fade, or in an interior; outdoors after 20 s of waiting for one;
	//   - applies the weather the server gives for the exterior worldspace it is in (Sky::SetWeather with the override), and lets
	//     go of it when the server stops giving one (the world host, or whoever is first there, decides it);
	//   - turns Wait and Sleep into a party action: the Sleep/Wait menu is closed and a box asks how long; the server asks the
	//     others (one refusal vetoes, silence is yes) and, if they are together, moves everyone's clock once, behind a fade;
	//   - tells the server of a fast travel (the game already advanced its own clock), which moves the party's clock once, and
	//     brings a game that was near the traveller to where they went, if it is in the same worldspace.
	//
	// A timescale changed by a console command or a mod is put back, except in the world host's game, where it is the party's new
	// timescale (told to the server, which accepts 1..100).

	void Install();         // event sinks (game thread, after data load)
	void Update();          // per frame (game thread)
	void OnGameLoaded();    // a save was loaded or a new game started: a difference is snapped at once, behind the load

	// Network thread: a ModEvent came in (anything not in shieldkin.clock is ignored).
	void OnModEvent(const sk::net::ModEvent& a_event);

	// The Interaction Gym's eyes: the "clock" object (what this game shows, and how it follows the party's).
	std::string Json();

	// Dev: "!clock" summary; "!clock desync weather" forces a different weather here (a gym fixture; the sync puts it back).
	// Logged as "console: clock: ...".
	bool Dev(const std::string& a_args);
}
