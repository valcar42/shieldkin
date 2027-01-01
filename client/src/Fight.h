#pragma once

#include <string>

// The bots' combat senses (docs/sim/ARENA.md, "What the game side needs"): what a fighter reads off itself and the hostiles near it, for
// tools/linux/combat_obs.py to build the arena's combat vector (arena.combat_vector) from. Written to
// Data/SKSE/Plugins/ShieldKin-fight[-<name>].json, 18 times a second while the attack driver is on ("!atk on") and twice a second otherwise
// (dev builds, and only for a named test player or [Test] Senses=1 / Eyes=1, as the senses frame). Facts only, in the game's own units; the
// sim's normalisation (shares, bands, one-hots) is the Python side's, one function for both worlds.
//   me      position, heading, health / stamina / magicka (now, max), armour rating, staggered, weapons drawn, attack state, blocking, arrows
//   hands   the equipped item in each hand (weapon: type, base damage, skill, speed, reach, stagger, two-handed; spell: cost, charge, magnitude,
//           concentration; shield: armour rating)
//   drv     the attack driver's state (Attack.cpp StateJson): the last command per hand and how long ago, the loadout slot, equip / drink under
//           way, the block, the bow's and the casters' hold times, potion counts
//   foes    up to 3 living hostiles within 3000 units, nearest first: position, heading, health, attack state and how long it has lasted,
//           power attack (the animation graph's attackPowerStart events), blocking, staggered, casting, bow drawn, shield, weapon type, height
namespace shieldkin::fight
{
	void Start();
	void Update(float a_delta);  // every frame (main thread); writes at its own rate
}
