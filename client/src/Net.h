#pragma once

#include "sk/net/Interp.h"

#include <string>

namespace shieldkin::net
{
	// Starts the network client if enabled in Data/SKSE/Plugins/ShieldKin.ini ([Net] Enabled=1).
	void Start();

	// Process exit: tell the server we're leaving so it re-elects the world host at once instead
	// of waiting for a timeout. Called from DLL teardown, when the net thread is already gone.
	void Shutdown();

	// Whether this game plays multiplayer ([Net] Enabled=1), joined yet or not.
	bool Enabled();

	// (r847) The player leaves co-op on purpose: the main menu opened with [Net] Enabled=0 in ShieldKin.ini now (read again there). The net
	// thread says goodbye, stops for good and never reconnects; a lost connection never comes here (it retries for ever). Joining again
	// takes a restart of the game.
	void LeaveIfTurnedOff();
	// Whether it did: the connection is closed and nothing more arrives.
	bool Left();

	// Our player id on the server (0 = not joined).
	std::uint16_t MyId();
	// Welcomes received so far: changes on every (re)connection, also when the server hands back the same id (a restarted server).
	std::uint32_t Joins();
	// Welcomes that did not resume our session (a restarted server, whose event ids count from the start again, or a new session): the
	// session events are keyed by (OnceById.h).
	std::uint32_t Sessions();

	// The name we join as (the lobby name: [Net] Name, or SHIELDKIN_NAME for a test player).
	std::string MyName();

	// Where the headset looks, as a compass heading in radians (0 = +Y north, clockwise), from the latest sample.
	float MyHeading();

	// Players in the session, us included (0: not joined).
	std::size_t PlayerCount();

	// A player's name by id ("": not here).
	std::string NameOf(std::uint16_t a_id);

	// A player's id by name (0: nobody by that name here).
	std::uint16_t IdOf(std::string_view a_name);

	// Whether we're the world host (story authority for party/world quests).
	bool IsWorldHost();

	// (round 447) The server's one clock (server-rs tickclock.rs, 54 Hz) as this game estimates it from the kTimeSync answers'
	// ticks (sk/net/ServerTick.h): false (and 0) until the first answer with a tick, with the [Experimental] ServerTick gate off, or
	// with an old server. Seconds of server ticks; monotonic within a server's life.
	bool ServerTickSeconds(double* a_secs);

	// (r645) The server's time scale (a gym FAST RUN, `shieldkin.speed scale`): its clock runs N seconds a real second, so the estimate
	// above follows it at N (ServerTick.h TickClock::SetScale; a new scale starts it afresh). 1 by default.
	void SetServerTimeScale(double a_scale);
	double ServerTimeScale();

	// The world host's player id (0: none yet).
	std::uint16_t HostId();

	// Game thread -> network: queue a reliable message (sent by the net thread).
	void SendReliable(std::vector<std::uint8_t> a_bytes);

	// Where each other player was last seen (their newest pose, in its space) and how many seconds ago. One who went
	// through a load door into another space stops being sent here: their last pose is by that door.
	struct Seen
	{
		std::uint16_t id;
		std::uint32_t space;
		sk::net::Vec3 pos;
		double        age;
	};
	std::vector<Seen> LastSeen();

	// Each remote player's interpolated replica state for this instant (render-delayed, smooth).
	std::vector<sk::net::Sampled> RemoteReplicas();
}
