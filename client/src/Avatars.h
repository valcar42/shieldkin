#pragma once

#include "sk/net/Interp.h"

namespace shieldkin::avatars
{
	// Game thread only. Spawns/moves/removes a stand-in body per remote player.
	void Update(const std::vector<sk::net::Sampled>& a_remote);

	// Test players (SHIELDKIN_FOLLOW=<name>): keep up with that player's avatar whenever the story leaves the
	// controls to the player (never during its own moves: the cart, the line-up).
	void FollowLeader();
	void RemoveAll();
	// Dev ("!bodies off|on"): off removes every remote body and places none until on. A test fixture saves the game this way:
	// a save holding our runtime bodies (FF forms) crashed the engine's head loader on load (SkyrimVR.exe+019C131, m7e).
	void Hold(bool a_on);
	// A save starts loading (kPreLoadGame, the game thread, before the load frees a form): every body is named in the log (form, deleted,
	// 3D), and with [Experimental] PreLoadRelease=1 (default) our hold on them is let go (the body table and the removals waiting for 3D
	// emptied; no engine call), so nothing of ours points into the world the load tears down. Bodies are placed again after the load.
	void OnPreLoad();
	// A save is about to be written (kSaveGame, the game thread): every body of ours on its owner's look (a duplicated base no save
	// holds) is saved on the vanilla stand-in base instead ([Experimental] SaveBodiesAsStandIn=1, default), its own look back on the
	// next frame. A body saved on a base the save lacks crashed every load of that save over another game (docs/re/crash-load-over-save.md).
	void OnSave();
	// After a load, once in the world: the bodies a save held (created actors on the stand-in base with our proxy flags, no player's
	// here) are taken away like a removed body ([Experimental] LoadSweepBodies=1, default). Called from Update.
	void SweepOrphans();
	// Menu events from the plugin's sink: bodies are only placed once the player has left the
	// main menu (in VR the menu, calibration and splash screens are a real 3D scene).
	void OnMenu(std::string_view a_menu, bool a_opening);
	// The assault gate (AssaultRules.h, at plugin load): the engine's victim's turn and assault alarm skip any pair with a player's body.
	void InstallAssaultGate();
	// Whether this reference is another player's body here.
	bool IsBody(const RE::TESObjectREFR* a_ref);
	// Which player's body this is (0: not a body), and a player's live body (nullptr: none placed here).
	std::uint16_t      PlayerOf(const RE::TESObjectREFR* a_ref);
	RE::TESObjectREFR* BodyOf(std::uint16_t a_id);
	// Players' seats (client/src/SeatRules.h): the `shieldkin.seat` facts (any thread). A body sits only where its owner sits.
	void OnModEvent(const sk::net::ModEvent& a_event);
	// (gym probe) every live body here, by its owner's name: its ref, the furniture it holds, its sit state and its owner's told seat
	std::string SeatsJson();
	// Dev: any live remote body (for "!face"), or nullptr.
	RE::TESObjectREFR* AnyBody();
}
