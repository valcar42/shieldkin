#pragma once

#include "sk/net/Protocol.h"

#include <string>

namespace shieldkin::deathrelay
{
	// Death relay (docs/design/coop-combat.md "Deaths nobody's blow caused"; gate [Experimental] DeathRelay=1).
	//
	// Until now a death reached the other games only two ways: a player's blow or kill (HitSync, the kill credit in Coop.cpp), and the
	// authority's `dead` flag in its 15 Hz NPC snapshots (Npcs.cpp), which a replica applies only while the actor is 3D-loaded in that game
	// and only while the authority still reports it. A foe killed by something else (an ally NPC's blow, a scripted Kill(), a scene, the
	// dragon's own death sequence) in a game where the receiver has the actor unloaded, or after the snapshot flag was lost, was dead
	// in one game and alive in the others until the server's divergence detector found it ~6 s later (qMQ205b: the Time-Wound dragon,
	// 1507.6 s dead on the host, Freya's game alive, reconciled 1513.6).
	//
	// The game that simulates an actor tells the others the moment it dies (a reliable ModEvent in `shieldkin.death`, broadcast, never
	// handled by the server: it relays what it does not own):
	//   dead "<wire id>"    the actor died here (any killer, or none)
	// A receiver that has the actor alive kills it (by our player's hand for a loaded foe of the party, so quests and counts follow; the
	// engine's own Kill for anything else, loaded or not). One that does not have the actor in memory yet holds the order (a bounded
	// sk::net::delivery::Holder: 30 min, 4096) and applies it when the actor appears; a server run with --delivery ledgers the death and
	// replays it to a game that joins or comes back (docs/design/delivery.md). A death a receiver
	// applied is never echoed. The divergence detector remains the backstop.
	void Install();
	void Update();                                        // per frame (game thread)
	void OnModEvent(const sk::net::ModEvent& a_event);    // any thread
	// (docs/design/delivery.md) The authority's NPC snapshot says this actor is dead: the same fact by the stream. Held like a told death
	// (the snapshot is unreliable, and a replica applies its dead flag only while loaded: this holds it until the actor is here). Any thread.
	void OnStreamDead(RE::FormID a_wire);
	// (the state pipeline, StatePipe.cpp) the ledger says this actor is dead: held like a told death until it is here, then killed. Game thread.
	void Want(RE::FormID a_wire);
	void ForgetOldRun();  // (game thread) a restarted server: the deaths held from its old run's ledger go (StatePipe ForgetOldEpoch)
	// (game thread; mq-run round 103, [Experimental] DeathLedgerOwns) the server's ledger says this actor is alive: a death held or watched
	// here for it goes (PuppetRules.h RememberedDeath)
	void Alive(RE::FormID a_wire);
	std::string Summary();
}
