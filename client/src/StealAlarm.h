#pragma once

// (r890, [Experimental] BlockStealAlarm, default 1; docs/re/CRIME.md 2 and 4) The theft is the server's: in a session, this game's
// engine's Actor::StealAlarm (+0x5E5DC0, SE 36427: the owner's warning, the witnesses, the theft's bounty, the crime area's alarm)
// returns before it does anything. The server judges every granted take of an owned reference with its own detection
// (server-rs/src/theft.rs, SK_SERVER_THEFT) and the thief's bounty reaches its game as the server's fact. Outside a session (no server)
// the engine runs as always. 0 is the off-switch (the engine's alarm runs; the server then refuses its gold as evidence).
namespace shieldkin::stealalarm
{
	void Install();  // after data load (VR only: the entry is SkyrimVR 1.4.15's)
}
