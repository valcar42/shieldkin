#pragma once

#include "sk/net/Protocol.h"

namespace shieldkin::appearance
{
	// Players' characters (PLAN M1 criterion 4): each game sends how its player looks (after character
	// creation, and when it joins a game in progress); every other game gives that player's avatar its own
	// NPC base with the same race, body, head parts, face and skin, so you see who they actually are.

	sk::net::Appearance Capture();  // the local player, in the server's form numbering
	void                SendMine();  // game thread

	// From the network (any thread).
	void OnAppearance(sk::net::Appearance a_appearance);

	// Game thread: the base for a remote player's avatar (nullptr: none yet, use the stand-in), and whether
	// it changed since the avatar was made (the avatar is then remade).
	RE::TESNPC* BaseFor(std::uint16_t a_player);
	bool        TakeChanged(std::uint16_t a_player);
	// kPreLoadGame (game thread): the bases made for this game's runtime are let go; BaseFor makes them again after the load.
	void        OnPreLoad();

	// A new NPC base with this appearance (cloned from the avatar stand-in). Dev: "!mirror".
	RE::TESNPC* MakeBase(const sk::net::Appearance& a_appearance, std::string_view a_name);
}
