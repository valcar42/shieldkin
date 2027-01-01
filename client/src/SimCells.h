#pragma once

#include <functional>
#include <string>
#include <string_view>

namespace shieldkin::sim::cells
{
	// The plugin's half of the streamed world (docs/design/world-stream.md "The client side"). The server names the cells of a space it simulates on
	// (`cells <identity> <space> <cell>[=<digest>]...`); each cell's collision is built here, from this player's own game install (server-rs sk-sim bake,
	// sim/sk_bake.h), never shipped. The game predicts in a space only when every cell the server named is built here and has the server's digest
	// (`Ready(space)`); until then it follows the server.
	//
	// Sim.cpp only calls this file:
	//   Init()                       at plugin load (reads [Sim] BakeCells, default 1; starts nothing yet)
	//   OnEvent(name, payload)       for each shieldkin.sim event it gets; true when it was the `cells` message (consumed)
	//   Update(now, send)            every frame (game thread); `send(name, payload)` puts a shieldkin.sim event on the wire
	//   Ready(space)                 true: predict in this space; false: follow the server
	//   Reset()                      on a reconnect or a new connection id
	//
	// What it sends: `cell-ready <key> <digest>` when a cell is built (once), `cell-mismatch <key> <ours> <server's>` when its digest is not the server's
	// (the game then follows in that space), `cell-unbuildable <key>` when this install cannot give the cell (a missing DLC, a mod, nothing there).
	// Besides the named cells it asks for the 5 x 5 cells around the player, so the next cell is built before the server names it.
	//
	// Ini ([Sim] in Data/SKSE/Plugins/ShieldKin.ini): BakeCells=1 (0 turns this off: Ready is then false, prediction stays as before), BakeRing=2,
	// BakeData=<Skyrim Data folder> (default "Data"), BakeCache=<folder for the built cells> (default Data/SKSE/Plugins/ShieldKin/bake).

	using Sender = std::function<void(std::string_view name, const std::string& payload)>;

	void Init();
	bool Enabled();
	bool OnEvent(std::string_view name, const std::string& payload);
	void Update(double now, const Sender& send);
	bool Ready(std::string_view space);
	void Reset();
	std::string Status();  // one line: the spaces named, built / unbuildable / pending, for the log
}
