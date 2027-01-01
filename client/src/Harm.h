#pragma once

#include "sk/net/Protocol.h"

namespace shieldkin::harm
{
	// No local harm to what the server decides ([Experimental] PuppetNoLocalHarm, default on; docs/design/coop-combat.md section 8).
	//
	// The engine's hit handler (+0x62F270, se37633: damage, block, stagger, the kill) is reached from each of its 8 direct callers (melee,
	// projectiles, explosions, a queued task). At each, client/src/PuppetRules.h `HitHarm` decides from the classes of the aggressor and
	// the target (published each frame from the game thread: hooks may run on other threads): a puppet (the server's NPC or another
	// game's owned one) and another player's body never lose health or die by this game's engine, except a puppet by our player's own
	// blow (HitSync reads it and tells the server; one that could kill it here lands without its damage, and HitSync is told the damage it
	// carried: TakeWithheld); a puppet's or a body's engine hit on a local actor does nothing; a story NPC never
	// dies by a local actor. A refused hit is skipped whole (no damage, no hit event, no reaction of the engine's).
	//
	// The server's health of its foes (`shieldkin.fight hp <npc> <fraction>`, a stream: latest wins; fights.rs after each blow) is shown
	// on the local copy, and a live server copy found at 0 health or below is put back to it each frame.
	void Install();                                      // with the game's data (game thread)
	void Update();                                       // per frame (game thread)
	void ShowHealthAgain(std::uint32_t a_wire);          // (r940) the server's last health of it is written on its copy again (any thread)
	void OnPreLoad();                                    // a save loads (game thread): forget the references on their way out (round 97)
	void OnModEvent(const sk::net::ModEvent& a_event);   // any thread
	// the damage of our player's blows on a puppet that landed without it (they could have killed it here) since the last call, by
	// the target's local form id: HitSync adds it to the health the blow took (any thread)
	float TakeWithheld(RE::FormID a_form);
	// (r1008, [Experimental] SummonIsAlly) the server's copy of a player's conjured creature: the party's ally, no foe (never under spawns' lock)
	bool PartySummon(RE::Actor* a_actor);
	// (r1012) a summon or thrall of our player's or of another player's body here (game thread)
	bool CommandedByPlayer(RE::Actor* a_actor);
}
