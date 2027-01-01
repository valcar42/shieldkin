#pragma once

namespace shieldkin::roomattachguard
{
	// (r1142, [Experimental] RoomAttachQueued; EngineGuards.h QueueRoomMove) the engine's animated-refs job puts a reference's move to another
	// room on the engine's own queue, never changes the room's child list on its job thread: the crash at SkyrimVR.exe+0C9EBF9
	// (docs/re/crash-room-attach.md). Installs 13 call hooks, all or none, when the gate is on.
	void Install();
}
