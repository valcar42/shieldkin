#pragma once

#include "sk/net/Protocol.h"

namespace shieldkin::vote
{
	// The party vote menu (PLAN M1 criterion 10): the game's own message box, so it works on the VR
	// UI quad (laser pointer) and with a mouse on SE/AE. Click the options in the order you prefer
	// them; "Lock in" makes it final, "Start over" clears it. The countdown and who has locked in show
	// in the box and as HUD notifications; when time runs out the server locks in what you ranked.

	void Update();  // per frame (game thread)

	// From the network (any thread).
	void OnOpen(sk::net::VoteOpen a_vote);
	void OnStatus(sk::net::VoteStatus a_status);
	void OnResult(sk::net::VoteResult a_result);

	// The vote pause (server-rs/src/pause.rs; the campaign's vote_pause all|nearby|none): `shieldkin.vote` pause "<id> <mode>" keeps this
	// game paused (the ballot, then a waiting box once locked in) until resume "<id> <secs>"; each applied once by its vote id. Logs
	// "vote <id>: paused (<mode>)" and "vote <id>: resumed after <s> s; NPCs moved <n> of <m> (max <d> units)" (the gym's checks).
	void OnModEvent(const sk::net::ModEvent& a_event);

	// The vote wants this game paused (a ballot or the vote pause is on): a message box made now keeps pausing the game with
	// [Experimental] UnpausedMenus (Menus.cpp; the vote's boxes are the engine's message box). Any thread, lock-free.
	bool WantsPause();

	// The slow vote hold (server-rs/src/pause.rs `slow`; VoteSlow productionized by r760; VoteHoldRules.h): `shieldkin.vote` slow "<id> <factor> <in>
	// <out> <tick>" slows this game's world and locomotion to the factor (the engine's global time multiplier, ramped), dims it slightly
	// ([Vote] HoldDim) and holds activate and attack, until resume "<id> ...". Logs "vote <id>: slowed (factor ...)", "vote <id>: slow hold
	// on here: time x<f> ...", "vote <id>: back to full speed after <s> s (time at its slowest x<f>, now x1.00); NPCs moved ...; our player
	// moved up to <d> units during it ..." (the gym's checks). Holding: the hold is on (from the message to the resume); any thread, lock-free. The activation
	// and attack hooks (Arbitration.cpp, Talk.cpp, Attack.cpp) swallow our player's action while it is, calling NotOffered (logged, a HUD line).
	bool Holding();
	void NotOffered(const char* a_what);
	// The world's own seconds at a_steadySecs (std::chrono::steady_clock seconds since its epoch): the wall clock warped by the vote
	// holds as the server warps its world (held under `all`, at the factor under `slow`; sk/net/WorldWarp.h). The server stamps its sim
	// NPCs' batches with that time, so their replicas render on this clock (Npcs.cpp): they stand still while the world is held and go
	// on from there after it. Any thread; non-decreasing.
	double WorldSeconds(double a_steadySecs);
	// The hold's vignette ([Vote] HoldVignette): the VR comfort pass drawn lightly at the edges while a slow hold is on. Once, after data load.
	void InstallVignette();

	// A party conversation's line (server-rs/src/talk.rs): the option labels are "dlg:<server topic> <editor id>", shown as the
	// topic's own words. `Proposed`: our click opened vote `a_id`, so our ranking starts with it (option 0), as the server has it.
	void Proposed(std::uint32_t a_id);

	// The gym's ballot (`!gym ballot <i,j,..> [lock]`): the same ranking and lock-in the box's buttons make (dev, game thread).
	bool        Cast(const std::vector<std::uint8_t>& a_ranking, bool a_lock);
	std::string Json();  // the open vote for the eyes: {"id","options","candidates","ranking","locked","left"} or null
}
