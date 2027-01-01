#pragma once

namespace shieldkin::pointer
{
	// Laser-pointer menus for every flat menu Skyrim VR draws on its floating UI quad (character
	// creation, inventory, journal, ...): the primary controller's ray is intersected with the quad
	// (PlayerCharacter VR node InWorldUIQuadGeo, local XZ plane, x in [-1,1], z in [-h,h]) and turned
	// into Scaleform mouse events, so hover/click work on any menu that supports a mouse on PC.
	// Trigger clicks; the stick keeps navigating; A accepts and B goes back (game defaults).

	// Per frame while a quad menu is open (driven from the menu's own AdvanceMovie, which keeps
	// running while menus pause the game). OnMenuOpened installs that per menu class.
	void Update();
	void OnMenuOpened(std::string_view a_name);

	// Input (game thread): returns true if the event was used as a pointer click.
	bool OnButton(const RE::ButtonEvent* a_event);

	// Dev: click at the current (or forced) pointer position.
	void Click();
	// Test players: point at the visible menu element that reads a_text (e.g. "NEW") and click it, as a person
	// would. False if no such element is showing.
	bool ClickText(std::string_view a_text);
	// Dev: log the top quad menu's display list with stage bounds (to aim at real elements).
	void DumpSwf(int a_depth);
}
