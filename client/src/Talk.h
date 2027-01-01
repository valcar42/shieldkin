#pragma once

#include "sk/net/Protocol.h"

#include <string>

// Server-decided dialogue in the game (docs/re/AI.md 14.10; server-rs/src/talk.rs). On once the server says `ready`: a Talk waits
// for the server, which picks the greeting, the menu and every line and runs the lines' fragments; this game shows them in the
// vanilla dialogue UI and never chooses a line itself. Against a server without dialogue (--no-dialogue, an older build) nothing
// changes: the vanilla dialogue.
namespace shieldkin::talk
{
	void        Install();
	void        OnModEvent(const sk::net::ModEvent& a_event);  // net thread
	void        Update();                                      // main thread
	void        OnInput();  // (mq-run round 301) a button pressed (input thread): a menu closed right after it was the player's goodbye
	std::string Summary();
	bool        VoteLine(RE::FormID a_speaker, RE::FormID a_topic);  // a party conversation's line the party votes on (:v): for the eyes
	// A line the server says (its menus and lines, local id): the server ran its fragment, so no game runs it -- the talker's drops the
	// line's event (EventQueuedThunk), and every other game, whose NPC says it for the read-along (Papyrus Say), drops the fragment's
	// call (Quests.cpp's dispatch hook). Before 11-22 the read-along's Say ran the fragment in every other game: a carriage line ran
	// CarriageSystemScript.Travel there ("alias CurrentSeat ... Cannot force the alias's reference to a None reference", batch-1122-1324).
	bool        ServerRanLine(RE::FormID a_info);  // any thread
	// (r598, GreetTakesPlayer) the server form id of the NPC whose forced greet the server started with our player and has not ended (0:
	// none): for the eyes ("greeted"), so the pilot stops and answers it
	std::uint32_t GreetedBy();  // any thread
	// (r899) The server's bark (ShieldKin.Show kind 6, server-rs/src/barks.rs): `a_npc` says `a_info` of `a_topic` (local ids) here, as a
	// read-along line (the Papyrus Say with the server's info forced). False: not said (not loaded, the topic unknown, a flat game).
	bool SayLine(RE::FormID a_npc, RE::FormID a_topic, RE::FormID a_info);  // main thread
}
