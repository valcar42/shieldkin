#pragma once

#include "sk/net/Protocol.h"

namespace shieldkin::gifts
{
	// Gifts to NPCs (server-rs/src/gifts.rs; gate [Experimental] ServerGifts, default on). The GiftMenu moves an item from our player
	// to an NPC in this game only; the NPC is shared, so every game must show it holding the item (the tenet).
	// - OURS: while the GiftMenu is open, a container change from the player (0x14) to an actor that is not a player's body is a gift.
	//   On the main thread it is told to the server: `shieldkin.gift gave <npc> <base> <n> <before> <pid>:<seq>` (server form ids;
	//   `before` is what the NPC held here before it). Resent every 5 s until the server's `held` covers it (the gid makes a resend
	//   the same gift), for at most 2 minutes.
	// - EVERY GAME: the server's fact `held <npc> <base> <v> <sseq>` (the NPC holds at least v): this game adds what its NPC lacks,
	//   never removes. Kept here and looked at again every 10 s (an NPC not loaded or not yet in this game gets it when it is), and
	//   replayed by the server on join. A fact is a fact (docs/design/delivery.md): idempotent, so a duplicate changes nothing.
	void Install();                                  // the container-change sink (game thread, after data load)
	void Update();                                   // main thread, every frame (rate-limited inside)
	void OnModEvent(const sk::net::ModEvent& a_e);   // net thread: `shieldkin.gift held`
}
