#pragma once

// (r897, [Experimental] BlockTrespassAlarm, default 1; docs/re/CRIME.md 3b) Trespass is the server's: in a session, this game's engine's
// Actor::TrespassAlarm (+0x5E7C80, SE 36432: the trespass crime of type 2, the owner's gold, the area's alarm, the witnesses) returns
// before it does anything. The server runs the place test, the warner and the warning package and puts the trespass gold on the
// trespasser's own bounty (server-rs/src/trespass.rs, SK_SERVER_TRESPASS); it reaches this game as the server's fact. Callers covered:
// the warning package's update (0x140690220) and the lockpick / unlock paths (0x1406DE310, 0x1405EBDA0). Outside a session the engine
// runs as always; 0 is the off-switch (the engine's alarm runs; the server refuses its gold as evidence).
namespace shieldkin::trespassalarm
{
	void Install();  // after data load (VR only: the entry is SkyrimVR 1.4.15's)
}
