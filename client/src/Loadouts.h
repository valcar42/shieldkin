#pragma once

#include "sk/net/Protocol.h"

#include <string>

namespace shieldkin::loadouts
{
	// Fast loadout swapping (docs/design/loadouts.md). Gated: [Experimental] Loadouts=0 (off: nothing here runs and the game behaves exactly as before).
	//
	// A loadout is a named set of what you wield and wear: weapons or spells in both hands, ammo, shout, armour pieces, and optionally
	// a potion set. Up to [Loadouts] Slots (4, at most 8) per character, kept in the SKSE co-save (record 'LOAD') so they survive saves
	// and reconnects, and told to the server (loadout.rs), which checks them (shape, ownership, locks) and referees the swap.
	//
	// Swapping: the WRIST WHEEL (LoadoutWheel.h): glance at the off-hand wrist (watch-style, palm to your face, open hand: not VRIK's
	// palm-up compass, not a fist or a holster grip), point at a segment with the other hand's fingertip or its stick, pull a trigger.
	// Weapons change at once. Armour changes at once out of combat; in combat the server times a re-kit (the armour comes off, the new
	// set goes on after rekit seconds, a hit interrupts it and the old set goes back on): the options are in the design doc, section 4.
	// Bots drive the same action: "!loadout swap <n>" runs exactly what a confirmed wheel segment runs, and "!loadout wheel <n>" feeds
	// the wheel itself a glance, a fingertip over segment n and a trigger pull.
	//
	// Suggestions (never automatic): when a loadout's weapons change, the armour that suits them from what you own (LoadoutRules.h);
	// when a grudge squad engages, a counter hint ("they have a mage-hunter: swap to steel") naming the saved loadout that fits.
	//
	// Others see it: the server relays the gear (gear events) and each game dresses that player's avatar (armour, hands, ammo).
	//
	//   [Experimental] Loadouts=0      the gate
	//   [Loadouts] Slots=4             loadouts per character (1..8)
	//              WheelHand=left      the wrist the wheel opens at (the other hand points)
	//              WheelStick=1        the pointing hand's stick selects as well
	//              Face=wheel          wheel: the radial ring is drawn in code on the HUD movie (LoadoutWheelView.h; no image assets), over the wrist,
	//                                  each segment with the loadout's name and main weapon, the highlighted one bright, a centre label; hud: the
	//                                  highlighted segment and the list as HUD text; box: a message box listing them (pointer laser). A wheel that
	//                                  cannot be drawn (no HUD movie) falls back to hud text and says so in the eyes.
	//              StickConsume=1      the selecting stick is zeroed before the game hears it while the wheel is open (it no longer walks or turns you)
	//              Suggest=1           offer the best-for-weapon armour when a loadout's weapons change
	//              Rekit=3.0           only for a game without a server: the in-combat armour swap time (otherwise the server's)

	constexpr std::uint32_t kRecordType = 'LOAD';

	bool Enabled();

	void Install();                                      // event sinks (game thread, once)
	void Update(float a_delta);                          // per frame (game thread)
	void OnModEvent(const sk::net::ModEvent& a_event);   // network thread: anything not in shieldkin.loadout is ignored
	void OnButton(const RE::ButtonEvent* a_event);       // trigger and grip, both hands
	void OnStick(RE::ThumbstickEvent* a_event);          // the pointing hand's stick; read, and zeroed while the wheel is open (StickConsume)
	void OnMenu(std::string_view a_menu, bool a_opening);  // probes whether the Favorites menu pauses the game on this rig
	void OnGameLoaded();

	// The SKSE co-save (record 'LOAD'), called from the co-save callbacks in Coop.cpp.
	void Revert();
	void Save(SKSE::SerializationInterface* a_intfc);
	void Load(SKSE::SerializationInterface* a_intfc, std::uint32_t a_length);

	// Dev and bots ("!loadout ..."): save <n> [name] [stealth] [quiet] | define <n> <name> <right> <left> <ammo> <armour,csv> | drop <n> | list | swap <n> | wheel <n> | suggest <n> | hint <tags> | combat on|off|auto | avatars | pause
	bool Dev(const std::string& a_args);

	// The eyes' "loadout" object (written into the eyes JSON): the slots, the swaps with their timings, what each avatar actually wears.
	std::string Json();
}
