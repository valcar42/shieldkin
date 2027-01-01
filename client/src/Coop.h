#pragma once

#include "sk/net/Coop.h"
#include "sk/net/Protocol.h"

#include <string>

namespace shieldkin::coop
{
	// Co-op combat and world, the games' side (docs/design/coop-combat.md; the rules are the server's, server-rs/src/coop.rs):
	//
	//  - Downed: in a session our player is essential (Story.cpp), so at 0 HP they bleed out instead of dying. We tell the
	//    server; a mate who holds Activate within reach of us for ReviveSecs (the server counts it) raises us at ReviveHealth;
	//    a bleedout that runs out (BleedoutSecs) with a mate standing, or the whole party down, ends in a respawn at the
	//    party's last load door or its leader, or (RespawnAt=mate, the default) beside a standing mate at the server's checked spot.
	//  - Kill credit: a kill by our player (or their summon or follower) goes to the server once per victim; the server tells
	//    every game, which makes sure the foe is dead there by our player's hand (quest objectives, kill counts advance in
	//    each game) and pays the others XpShare of the skill experience the killer earned for it.
	//  - Give: "!give <player> <item> <n>" (a dev command for now; a menu can come): a client of the economy service
	//    (docs/design/economy.md, server-rs/src/econ.rs): the server holds the item in escrow, asks our game to take it from the
	//    giver and delivers it to the receiver until acknowledged; what each game applied is kept in its co-save.
	//  - Enemy scaling: hostile actors here get the party's health and damage multipliers (the server's formula,
	//    docs/design/coop-combat.md), applied once per actor and adjusted as the party grows or shrinks.
	//
	// ShieldKin.ini [Party] (the world host's settings are the party's; every game sends them, the server takes the host's):
	//   Downed=1  ReviveSecs=3  BleedoutSecs=45  RespawnSecs=4  ReviveHealth=40 (percent)  RespawnAt=mate|door|leader
	//   ScaleHealth=0.6  ScaleDamage=0.1  ScaleMax=4  XpShare=0.5  GoldShare=0.75  Give=1  KillCredit=1

	// After data load: the death sink (kill credit).
	void Install();

	// (mq-run round 301, [Experimental] PlayerGetUp) our player is down by the server's rule (bleeding out, waiting to get up)
	bool Downed();
	// (mq-run round 301) ask the server for its validated spot beside a standing mate (respawnspot.rs) for our player, who is not
	// downed (stood up from a stuck knock state): the answer `upspot` moves us there when it is in our space. Game thread.
	void AskUpSpot();

	// At plugin load: the co-save that keeps what this game has applied of the economy's gives with the inventory it describes
	// (docs/design/economy.md: loading an older save must not duplicate or lose an item in flight).
	void RegisterSave();

	// kPreLoadGame (game thread): references of ours waiting on a later frame are let go before the load reverts them.
	void OnPreLoad();
	// SKSE kSaveGame (game thread, before the engine writes): the party gate's beams end, none goes into the save (round 448).
	void OnSaveGame();
	// A new game or a load finished (SKSE kNewGame / kPostLoadGame): tell the server what this save has applied.
	void OnGameLoaded();

	// Per frame (game thread).
	void Update();

	// Network thread: a ModEvent came in (anything not shieldkin.coop is ignored).
	void OnModEvent(const sk::net::ModEvent& a_event);

	// Network thread: a new session with the server (a welcome that is not a resume: the server restarted, or we joined afresh). The claims
	// we kept are the old run's: its holder ids name other players now, so they are forgotten (the new run tells its own).
	void OnNewSession();

	// Input (game thread): Activate held down means reviving a downed mate within reach.
	void OnButton(const RE::ButtonEvent* a_event);

	// The party's rules downing us instead of Story.cpp's own 10 s self-revive (joined, [Party] Downed=1).
	bool Rules();

	// An NPC replica's death, as the authority reported it: a foe hostile to us dies by our player's hand (so quests and kill
	// counts here advance too); true when done that way, false to kill it plainly (not a foe).
	bool CreditedDeath(RE::Actor* a_actor);

	// After a kill this game was told to show (the server's death, a mate's kill): a flyer whose death the engine holds until it lands
	// (its flight's deferred kill: sk::net::coop::EndFlightDeferral) has the deferral ended, so it dies here now. True when it did.
	bool FinishFlightDeath(RE::Actor* a_actor, const char* a_why);

	// Dev commands ("!give <player> <item hex|name> <n>", "!claim <key>", "!release <key>", "!coop", "!revive <player> [secs]", "!downme"); true if it was one.
	bool Command(const std::string& a_cmd);

	// This game's player id (16 hex digits, kept in a file beside the plugin): how the server tells one player's game from another across reconnects.
	std::string Pid();

	// Does this reference fill an alias of a running quest that is a quest-object alias (the engine's "quest object": one party-owned copy)?
	// Read live from the reference's alias array. Used by Arbitration.cpp's personal-loot classes.
	bool IsQuestObjectRef(RE::TESObjectREFR* a_ref);

	// The quest-object aliases of running quests that hold an item of this (local) base right now, quest ids as the server numbers them:
	// what a party give carries with a quest object, and what QuestCarry.cpp reports.
	std::vector<sk::net::coop::AliasRef> QuestAliasesOf(std::uint32_t a_localForm);
	// A quest object handed to our player (questitems.rs): placed, those of its aliases that are quest-object aliases of a running quest here
	// pointed at our copy, picked up a moment later. False (nothing added) when none is running here: it is no longer a quest object.
	bool AddQuestObject(std::uint32_t a_localForm, const std::vector<sk::net::coop::AliasRef>& a_aliases);

	// The party gold share the server told us (`scale "<n> <hp> <dmg> <gold>"`): the part of its money income each player keeps. 1.0 alone, or from an older
	// server that sends no fourth field. Read by Loot.cpp.
	float GoldScale();
	// The party's size the server last told (1 until it has).
	int PartySize();

	// The state for the eyes file (bots): {"down":false,"mates":[{"id":2,"name":"Bjorn","down":38.1}],"scale":[2,1.6,1.1],"kills":3}
	std::string StateJson();
}
