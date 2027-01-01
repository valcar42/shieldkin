#pragma once

#include "sk/net/Protocol.h"

namespace shieldkin::questcarry
{
	// The campaign's quest items (server-rs/src/questitems.rs; the shared rule sk/net/QuestCarry.h; docs/design/campaigns.md "Quest items
	// belong to the campaign"; gate [Experimental] QuestCarry, default on). A quest item is one copy owned by the campaign, carried by one
	// player; when the carrier is away the server hands it to someone here.
	// - This game reports every quest object its player holds (`shieldkin.qitem inv`): after a load ("load"), on connect, on a change, and
	//   every 10 s ("live"). Server form ids; each with the campaign it was carried in (kept in the co-save) and the aliases it fills.
	// - The server's `want <form> 0|1`: hold exactly that many. 1: the item is added with its quest aliases pointed at our copy (as a party
	//   give's delivery, Coop.cpp AddQuestObject); not if none of its quests is running here any more (then it is just an item: not added).
	//   0: every copy is removed (a stale copy from before a hand-over, another campaign's, or one carried into a realm). A fact: idempotent,
	//   resent by the server until our next report matches.
	void Update();                                   // main thread, every frame (rate-limited inside)
	void OnModEvent(const sk::net::ModEvent& a_e);   // net thread: `shieldkin.qitem camp | want`
	void OnGameLoaded();                             // a load or a new game: the next report is a "load"

	// The co-save record (the campaign tags of the quest items held), from Coop.cpp's serialization callbacks.
	constexpr std::uint32_t kRecordType = 'QITM';
	void Revert();
	void Save(SKSE::SerializationInterface* a_intfc);
	void Load(SKSE::SerializationInterface* a_intfc, std::uint32_t a_length);
}
