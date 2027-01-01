#pragma once

#include <string>

namespace shieldkin::combatfx
{
	// Dev-only combat parity fixture (docs/sim/COMBAT-PARITY.md, tools/linux/combat_fx.py): what the game does with VR
	// motion. Writes Data/SKSE/Plugins/ShieldKin-combatfx.jsonl, one JSON object per line:
	//   hit      every TESHitEvent (attacker, target, weapon/projectile, power/blocked/bash flags, target and player health)
	//   anim     the player's animation graph events (attackStart, weaponSwing, bowDrawn, arrowRelease, blockStart, ...)
	//   frame    while a trial is on: per game frame, the wands' and weapon node's world positions, the target's health,
	//            the player's health/stamina/magicka, attack state, blocking, weapon state
	//   mark     a label from the driver; spawn / info lines from the commands
	// Commands (the dev bridge, "!fx ..."):
	//   !fx on [name]        start the frame samples (and a mark); !fx off
	//   !fx mark <text>
	//   !fx spawn <baseFormID> <units ahead of the head> <passive|hostile> [tag] [real] [body] [keep]   a target (cleared by !fx clear); keep: its own gear, health and AI
	//   !fx clear
	//   !fx draw | sheathe   the player's weapons out or away
	//   !fx attack           the spawned target (hostile) starts combat with the player (toggles its AI: for the no-AI targets)
//   !fx hazards | clearhazards   log (and delete) the hazards near the player: the fire the bot's spells leave
//   !fx fight            the same without the toggle: a target spawned with "keep"
	//   !fx info             equipped weapon stats, player's skills, wand and head poses
	//   !fx heal             restore the player's health, stamina and magicka; the target's health
	void Install();
	// a line in the combat log (kind + JSON members without braces), for the attack driver (Attack.cpp)
	void Log(const char* a_kind, const std::string& a_body);
	void Update(float a_delta);
	bool Command(const std::string& a_cmd);
}
