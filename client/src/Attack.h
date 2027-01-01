#pragma once

#include <string>

namespace shieldkin::attack
{
	// The bots' PC-style attack driver (docs/sim/COMBAT-PARITY.md, "The attack driver"). Dev/bot only: the commands come
	// through the dev bridge (ShieldKin-cmd[-name].txt) and act on that game's own player; a human's VR controls are untouched
	// unless "!atk on" was sent in that game.
	//
	// Skyrim VR keeps the PC's attack path but leaves out the player's part of it:
	//   - melee: HitFrameHandler (SkyrimVR.exe+0x74BB50) skips the player when PlayerFlags byte 7 bit 4 is set (VR melee is
	//     the weapon-collision swing). With the driver on, the player's own HitFrame calls the routine NPCs use (SE ID 37650,
	//     +0x6307D0: stamina from the attack data, the melee target cast, HitData, damage, stagger, block, bash).
	//   - bow: the arrow leaves from the VR node ArrowFireNode along its y axis with power max(the VR string's draw, the PC
	//     draw-time curve): the arrowRelease hook places the node at the head aimed at the bot's target and sets the draw from
	//     the PC curve of the time held (+0x3CE8A0).
	//   - spells: the caster's charge / ready steps interrupt without a graph charge state (the VR hands have none): the
	//     driver keeps the charge time and casts through the caster's own cast step (+0x550B20), aimed like the bow.
	// Attacks, power attacks, bashes and the bow's draw and release are the engine's own BGSActions (TESActionData::Process),
	// as a PC's attack and block buttons send them.
	//
	// Commands ("!atk ..."):
	//   on | off                    the driver for this game's player (any command below turns it on)
	//   light [left]                ActionRightAttack (ActionLeftAttack)
	//   power [left]                ActionRightPowerAttack (ActionLeftPowerAttack)
	//   bash                        a bash (blockStart, then ActionRightAttack in the same frame); the block ends 1 s later
	//                               unless it was held
	//   block on|off|<secs>         hold the block (blockStart + wantBlocking, kept while held), or for secs. VR also blocks by
	//                               itself when the shield hand is turned toward the foe (the rig's left hand, yaw -90 deg)
	//   aim <target formid>|off     the bow's and spells' aim: that actor's chest, or (off) the head's forward
	//   draw [secs] [target]        bow: ActionRightAttack (the draw); with secs, looses after secs
	//   loose                       bow: ActionRightRelease
	//   equip <spell formid> right|left   ActorEquipManager::EquipSpell (the console's equipspell does nothing in VR)
	//   cast right|left [secs]      spell: start (the hand's spell selected; its charge time counted); with secs, released then
	//   release right|left          fire-and-forget: casts if the charge time has passed (magicka paid), else nothing;
	//                               concentration (started when charged, the engine drains magicka) stops
	//   act <name|formid>           any BGSAction (right, left, rpower, lpower, rrelease, lrelease, dual, dualpower,
	//                               dualrelease, rready, lready, rint, lint, draw, sheath, blockhit, anticipate)
	//   hit [left] | fire | spell right|left [target]   raw fallbacks: the melee hit now, TESObjectWEAP::Fire now (no draw
	//                               power: it falls short), MagicCaster::CastSpellImmediate now (magicka paid)
	//   info                        equipped items, casters, the VR nodes the aim uses
	//   loadout a|b <right id> <left id>   the two kits the brain's equip choice swaps between (0 = empty; spells, weapons, shields by form id)
	//   slot a|b                    equip that kit (the hands busy 0.9 s, as the sim's equip)
	//   quaff health|stamina|magicka   drink the first carried restore potion; potions <n>: the fixture adds n of each
	//   ready                       weapons out
	// Every command logs an "atk" line to the combat logger (CombatFx, ShieldKin-combatfx.jsonl).
	bool Command(const std::string& a_cmd);
	bool Active();  // "!atk on" was sent in this game (a bot's)
	// The driver holds the guard (`!atk block`): the bot's block button, held down. The engine's own want-block flag, set by the driver at the
	// end of a frame, can be dropped by VR's update before the sim reads it the next (Sim.cpp ServerMelee): this is the button itself.
	bool GuardHeld();
	// The driver's state for the combat senses (Fight.cpp): per hand the last command (kind, age, power, free, stop), the loadout in use, a
	// drink or equip under way, the block, the bow's draw time, the casters' hold times, potion counts. A JSON object.
	std::string StateJson();
	void Update(float a_delta);
}
