#pragma once

#include <cstdint>
#include <string>

// The Interaction Gym's eyes (docs/design/interaction-gym.md, tools/linux/gym.sh): what a scene's pass check reads from each game.
// Written into the eyes JSON ("gym" and "lockpick") a few times a second; the dev console bridge's "!gym" sets what to watch.
//
//   !gym watch <ref hex>...     references to report: locked/level, open state, enabled, position, items of the watched bases inside
//   !gym items <base hex>...    item bases to count (in the player's inventory and in each watched reference)
//   !gym quest <quest hex>...   quests whose current stage to report
//   !gym worn on|off            the player's worn armor (form ids)
//   !gym place <tag> <base hex> <forward> <right> <up>   place a base object that far from the player (his facing), reported as placed.<tag>
//   !gym select <n>             move the Dialogue Menu's highlight onto line n (writes the list clip's iSelectedIndex)
//   !gym item <menu> <base hex> move the InventoryMenu's highlight onto that item base's entry (skill_read.py: a book read from the inventory)
//   !gym open <menu>            show a menu as its button does (UIMessageQueue kShow: the InventoryMenu, the tween menu's Items)
//   !gym ballot <i,j,..> [lock] rank the open party vote's options (best first) and lock in: the vote box's buttons (gym "vote" in the eyes)
//   !gym move <ref> <x> <y> <z> FIXTURE: disable, move, enable that reference in one main-thread task (read-book's book)
//   !gym probe <ref hex>        log (ShieldKin.log "gym: probe") why the activate pick does or does not find that thing: its 3D, open state,
//                               activation flags, lock, load-door link; from the eye and the right hand's pick node toward its 3D's middle and
//                               its origin, every body a plain Havok ray meets (pick layer 44, line of sight) and what the engine's own pick
//                               (CrosshairPickData::Pick) stores. A dev diagnostic (the pilot sends it when its pick stays empty at a goal)
//   !gym clear                 forget the watch lists, the placed tags and the event log
//
// "events" is a log of what happened to the watched things in this game (activations, items moved, furniture entered/left, equips),
// each with a wall-clock ms ("t", the clock of the eyes' own "t"), so a scene can tell who won a race and when.
// "crime" is the player's bounty by hold (crime faction id -> gold), only the holds where it is above 0.
// "lockpick" is the Lockpicking Menu's own state while it is open (null otherwise): pick angle, lock angle, the sweet spot (a
// perception assist: a person cannot see it, only feel the lock give), the partial range, the picks broken, the lock's difficulty.
namespace shieldkin::gym
{
	void        Start();                       // event sinks (once)
	bool        Dev(const std::string& args);  // "!gym ..." (what follows the "!gym ")
	std::string Json();                        // the "gym" object
	std::string LockpickJson();                // the "lockpick" object or "null"
	void        OnSaveGame();                  // SKSE kSaveGame: logs the save that answers a `!gym quicksave` (round 519)
	// `!gym questitem <base hex>...` (FIXTURE, noted in summary.txt): a scene's stocked item stands in for a quest item. Arbitration treats an
	// entry of that base as a quest object (one party copy: a container holding it is the shared `cont` lease, and the take removes it from
	// the other games' copies), as a quest alias's item is. `!gym clear` forgets them. Any thread.
	bool QuestStandIn(std::uint32_t a_base);
}
