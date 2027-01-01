#pragma once

// When a lease this game holds (a container's or a seat's: Arbitration.cpp) is over and released. Engine-free: client/test/lease_rules_test.cpp.
namespace shieldkin::lease
{
	inline constexpr double kSettleCont = 0.6;  // a container menu closed this long: done (the menus' fade)
	inline constexpr double kSettleFurn = 1.5;  // a seat left this long: done (the furniture's exit)
	inline constexpr double kNeverUsed = 6.0;   // granted and never used this long: the activation did nothing (a locked chest)

	struct Use
	{
		double since{};     // granted, or used again (s)
		double lastSeen{};  // last seen in use (s)
		bool   seen{};      // in use since `since`
	};

	inline void InUse(Use& a_u, double a_now)
	{
		a_u.seen = true;
		a_u.lastSeen = a_now;
	}

	// Done: it was used and is not now (a settling moment), or it was never used.
	inline bool Over(const Use& a_u, double a_now, bool a_furn)
	{
		return a_u.seen ? a_now - a_u.lastSeen > (a_furn ? kSettleFurn : kSettleCont) : a_now - a_u.since > kNeverUsed;
	}

	// Activated again while still held (its menu closed, the release not yet due): the lease covers this use too. It waits for the new menu
	// and its close; the take in it is in the release's delta. Before this, the release fell between the activation and the menu opening:
	// gym batch-1108-1403 chest-take, the host's third opening of the chest had no lease, its take of the gem was never told, and the other
	// games kept their copies (Freya took a second gem; Bjorn's chest still showed one).
	inline void Reused(Use& a_u, double a_now)
	{
		a_u.seen = false;
		a_u.since = a_now;
	}

	// Is this Activate held back for the server's grant? Never the one that gets a player up from the furniture they sit in: standing up is
	// no contest (the seat is theirs while they are in it), and in VR every frame the stick is held back activates the seat again. Held back,
	// a seated player whose lease lapsed or who was put there without one (the gym's anchor bench: three bots on one FarmTableBench01) was
	// refused "<name> is using that" frame after frame and could not get up until the holder stood (gym batch-1117-0225 read-book: the host
	// stood 5 s late, Bjorn 2.5 s; ~100 refusals each; sit-chair's Bjorn never sat afterwards).
	inline bool HoldBack(bool a_furn, bool a_inThisSeat)
	{
		return !(a_furn && a_inThisSeat);
	}
}
