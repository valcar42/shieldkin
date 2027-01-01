#pragma once
#include <cstdint>

// (r1144, 12-29, [Experimental] InnWallsServer) Whether the inn's back walls in Helgen (000F8213, 000F8212) are on is the server's word alone,
// as every other enable. No headset is assumed: the rule reads no hands and no view. Engine-free: client/test/inn_wall_rules_test.cpp.
//
// Round m6y (f705290f8, Oct): each game kept the walls off by itself until its own player had "landed" (z 8350..8790), because the first
// player's crossing of box 000CD6AC put them up in front of the later jumpers. Since then the server's party gate holds that box until nobody
// is left to jump (server-rs/src/partygate.rs "Never fire with a member outside"), so the hold guards nothing; and it overruled the server
// (batch-1230-0012 on 811cfc09): Freya stood on the inn's ROOF, z 8850, which is no landing, so her game took the walls off 0.1 s after the
// server had put them on (wrong for 90 s), and put 000F8213 back ON at DragonAttack 200, the stage at which the server had just removed it.
namespace shieldkin::innwall
{
	enum class Act
	{
		kNone,  // the wall stays as the server's fact has it
		kOff,   // (the old hold) taken off here, whatever the server said
		kOn     // (the old hold) put back here, whatever the server said
	};

	inline Act Step(bool a_serverOnly, bool a_landed, int a_attackStage, bool a_wallOn, bool a_heldHere)
	{
		if (a_serverOnly) {
			return Act::kNone;
		}
		const bool hold = !a_landed && a_attackStage < 200;
		if (hold) {
			return a_wallOn ? Act::kOff : Act::kNone;
		}
		return a_heldHere ? Act::kOn : Act::kNone;
	}

	// (the old hold's landing: the inn's floors, as pilot.py's in_inn; the roof is above it)
	inline bool Landed(float a_x, float a_y, float a_z)
	{
		return 15303 < a_x && a_x < 17210 && -84494 < a_y && a_y < -82821 && 8350 < a_z && a_z < 8790;
	}
}
