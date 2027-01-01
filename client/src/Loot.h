#pragma once

#include <string>

namespace shieldkin::loot
{
	// The loot economy's client half (docs/design/loot.md, docs/design/economy.md): the party gold share and the "Unique-ish" class.
	// Both exist only under [Experimental] PersonalLoot=1; off, or alone in the party, nothing here changes anything.
	//
	// PARTY GOLD SHARE. With two or more players each player keeps `gold` (the server's number, 0.75 by default, from `scale "<n> <hp> <dmg> <gold>"`)
	// of the money they earn, so the party earns about n x 0.75 x solo. The factor in force at the time of the income applies. What the player
	// receives is scaled, never what merchants charge. A gain is "docked" after the engine has paid it: the share that is not kept is removed
	// from the player's gold, rounded with a carried fraction (so small amounts are fair over time), never more than the gain, never below zero.
	// The income that is docked:
	//   loot   gold that arrives while a loot take runs (a pile or purse picked up, a container or corpse's menu: from the grant to its release)
	//   sale   every increase of the player's gold while the BarterMenu is open (a sale's price); purchases are untouched
	//   quest  a story gold reward (Grants.cpp): applied from a grant, or captured on the story authority
	// Never docked: a party give or trade (econ deliveries), escrow returns, our own console and fixtures, anything outside those windows.
	// A gain is docked once: `Quest` is called where a grant is applied or captured for the first time here, a replay is never docked.
	//
	// UNIQUE-ISH. A weapon, armour or misc item with the Daedric artifact keyword (VendorItemDaedricArtifact, found by editor id), or listed in
	// Data/SKSE/Plugins/ShieldKin-uniqueish.txt (tools/re/uniqueish.py). Every player gets their own copy (they are personal loot like any other).

	void Update();  // per frame (game thread): the gold watch

	// A loot take starts (a lease granted: container, corpse) and ends (released). Close keeps the window open a moment for the last transfer.
	void OpenTake();
	void CloseTake();
	// A loose pickup was run (a pile, a purse): its gold arrives within a moment.
	void NotePickup();

	// A story gold reward. a_arrived: the gold is already in the player's pack (the story authority's own capture); otherwise it is on its way
	// (a grant applied through Papyrus). Docked once.
	void Quest(int a_gain, bool a_arrived);

	// Gold that reached the player by a route that is not income (a party give's delivery, an escrow return): not docked, not mistaken for income.
	void NoteOther(int a_gold);

	// Unique-ish?  a_form is the item's base form id.
	bool IsUniqueish(std::uint32_t a_form);

	// The player took a_form (base id): if it is Unique-ish and the party has more than one player, say so (HUD and log).
	void NoteTaken(std::uint32_t a_form);

	// "!loot": counters and the factor in force.
	std::string Summary();
}
